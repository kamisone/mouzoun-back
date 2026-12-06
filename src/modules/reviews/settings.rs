//! Admin › Paramètres › Avis (`/v1/admin/settings/reviews`): the Google Business Profile (Place
//! ID, profile link, short review link, "Voir nos avis sur Google", the rating typed by hand),
//! the reply templates and the display options. Read with `reviews.moderate` or
//! `settings.write`, written with `settings.write`. Nothing here calls Google.

use std::collections::BTreeMap;

use axum::{Json, extract::State};
use chrono::{Duration, NaiveDate};
use serde_json::{Map, Value, json};

use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    services::{
        audit,
        outbox::{self, Event},
        reviews::{form, settings::ReviewSettings},
    },
    state::AppState,
};

/// The keys this screen edits, with their kind.
const KEYS: &[(&str, Kind)] = &[
    ("reviews.google.place_id", Kind::PlaceId),
    ("reviews.google.profile_url", Kind::ProfileUrl),
    ("reviews.google.review_url", Kind::ReviewUrl),
    ("reviews.google.show_link", Kind::Bool),
    ("reviews.google.rating", Kind::Rating),
    ("reviews.google.count", Kind::Count),
    ("reviews.google.updated_on", Kind::Date),
    ("reviews.reply_templates", Kind::Templates),
    ("reviews.reply_email_enabled", Kind::Bool),
    ("reviews.request.enabled", Kind::Bool),
    ("reviews.photos.enabled", Kind::Bool),
    ("reviews.photos.max", Kind::Range(1, 12)),
    ("reviews.min_count_to_display", Kind::Range(1, 50)),
    ("reviews.edit_hours", Kind::Range(0, 720)),
];

#[derive(Debug, Clone, Copy)]
enum Kind {
    PlaceId,
    ProfileUrl,
    ReviewUrl,
    Bool,
    Rating,
    Count,
    Date,
    Templates,
    Range(i64, i64),
}

/// Google's rating typed by hand is flagged as stale after this many days.
pub const GOOGLE_STALE_DAYS: i64 = 90;

fn https_host(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    (!host.is_empty() && !url.contains(char::is_whitespace))
        .then(|| (host.to_ascii_lowercase(), path.to_string()))
}

/// A Google Maps or Business Profile link.
pub fn valid_profile_url(url: &str) -> bool {
    https_host(url).is_some_and(|(host, _)| {
        host == "maps.app.goo.gl"
            || host == "g.page"
            || host == "goo.gl"
            || host == "g.co"
            || host == "www.google.com"
            || host == "google.com"
            || host == "maps.google.com"
            || (host.starts_with("www.google.") || host.starts_with("maps.google."))
    })
}

/// The "Demander des avis" short link, or Google's write-review page.
pub fn valid_review_url(url: &str) -> bool {
    https_host(url).is_some_and(|(host, path)| {
        (host == "g.page" && path.starts_with("r/"))
            || (host == "search.google.com" && path.starts_with("local/writereview"))
    })
}

/// A Place ID (`ChIJ...`): letters, digits, `-` and `_`.
pub fn valid_place_id(id: &str) -> bool {
    (10..=300).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

async fn current(state: &AppState) -> AppResult<Value> {
    let keys: Vec<String> = KEYS.iter().map(|(k, _)| k.to_string()).collect();
    let rows = sqlx::query!("SELECT key, value FROM settings WHERE key = ANY($1)", &keys)
        .fetch_all(&state.db)
        .await?;
    let mut values = Map::new();
    for r in rows {
        values.insert(r.key, r.value);
    }
    let settings = ReviewSettings::load(&state.db).await?;
    let today = crate::camp_time::today(state.clock.now());
    let stale = settings
        .google
        .updated_on
        .is_some_and(|d| d < today - Duration::days(GOOGLE_STALE_DAYS));
    Ok(json!({
        "values": values,
        // What guests get: the short link wins over the Place ID link.
        "write_review_url": settings.google.write_review_url(),
        "google_stale": stale,
        "stale_days": GOOGLE_STALE_DAYS,
    }))
}

pub async fn get(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    if !staff.can("settings.write") {
        staff.require("reviews.moderate")?;
    }
    Ok(Json(current(&state).await?))
}

fn check(
    kind: Kind,
    value: &Value,
    active: &[String],
    today: NaiveDate,
) -> Result<Value, &'static str> {
    let text = |v: &Value| v.as_str().map(str::trim).map(str::to_string);
    match kind {
        Kind::Bool => value.as_bool().map(Value::Bool).ok_or("invalid"),
        Kind::Range(min, max) => match value.as_i64() {
            Some(n) if (min..=max).contains(&n) => Ok(json!(n)),
            _ => Err("out_of_range"),
        },
        Kind::PlaceId => match text(value) {
            Some(s) if s.is_empty() || valid_place_id(&s) => Ok(json!(s)),
            _ => Err("invalid_place_id"),
        },
        Kind::ProfileUrl => match text(value) {
            Some(s) if s.is_empty() || valid_profile_url(&s) => Ok(json!(s)),
            _ => Err("invalid_url"),
        },
        Kind::ReviewUrl => match text(value) {
            Some(s) if s.is_empty() || valid_review_url(&s) => Ok(json!(s)),
            _ => Err("invalid_url"),
        },
        Kind::Rating => match value {
            Value::Null => Ok(Value::Null),
            v => match v.as_f64() {
                Some(r) if (1.0..=5.0).contains(&r) => Ok(json!((r * 10.0).round() / 10.0)),
                _ => Err("out_of_range"),
            },
        },
        Kind::Count => match value {
            Value::Null => Ok(Value::Null),
            v => match v.as_i64() {
                Some(n) if n >= 0 => Ok(json!(n)),
                _ => Err("out_of_range"),
            },
        },
        Kind::Date => match value {
            Value::Null => Ok(Value::Null),
            v => match v.as_str().and_then(|s| s.parse::<NaiveDate>().ok()) {
                Some(d) if d <= today => Ok(json!(d.to_string())),
                Some(_) => Err("in_the_future"),
                None => Err("invalid"),
            },
        },
        Kind::Templates => {
            let items = value.as_array().ok_or("invalid")?;
            if items.len() > 20 {
                return Err("too_many");
            }
            let mut out = vec![];
            for t in items {
                let label = t.get("label").and_then(text).unwrap_or_default();
                let body = t.get("body").and_then(text).unwrap_or_default();
                let locale = t.get("locale").and_then(text).unwrap_or_default();
                if label.is_empty()
                    || label.chars().count() > 60
                    || body.is_empty()
                    || body.chars().count() > 2000
                    || !active.contains(&locale)
                {
                    return Err("invalid_template");
                }
                out.push(json!({ "label": label, "locale": locale, "body": body }));
            }
            Ok(Value::Array(out))
        }
    }
}

pub async fn update(
    State(state): State<AppState>,
    staff: Staff,
    Json(body): Json<Map<String, Value>>,
) -> AppResult<Json<Value>> {
    staff.require("settings.write")?;
    let active: Vec<String> =
        sqlx::query_scalar!("SELECT code FROM locales WHERE is_active ORDER BY sort_order")
            .fetch_all(&state.db)
            .await?;
    let today = crate::camp_time::today(state.clock.now());
    let mut errors: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut checked = vec![];
    for (key, value) in &body {
        match KEYS.iter().find(|(k, _)| k == key) {
            None => {
                errors.insert(key.clone(), "unknown");
            }
            Some((_, kind)) => match check(*kind, value, &active, today) {
                Ok(v) => checked.push((key.clone(), v)),
                Err(code) => {
                    errors.insert(key.clone(), code);
                }
            },
        }
    }
    // Google's numbers come together: a rating needs its count and its date.
    let after = |k: &str| {
        checked
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| !v.is_null())
    };
    if after("reviews.google.rating") == Some(true)
        && (after("reviews.google.count") != Some(true)
            || after("reviews.google.updated_on") != Some(true))
    {
        errors.insert("reviews.google.updated_on".into(), "required");
    }
    if !errors.is_empty() {
        return Err(form::invalid_fields(errors));
    }
    // Requests go out only once the templates and the policy page were checked (go-live list).
    let currently_on =
        sqlx::query_scalar!("SELECT value FROM settings WHERE key = 'reviews.request.enabled'")
            .fetch_optional(&state.db)
            .await?
            .is_some_and(|v| v == Value::Bool(true));
    if !currently_on
        && checked
            .iter()
            .any(|(k, v)| k == "reviews.request.enabled" && v == &Value::Bool(true))
    {
        let launch =
            sqlx::query_scalar!("SELECT value FROM settings WHERE key = 'reviews.launch_checks'")
                .fetch_optional(&state.db)
                .await?
                .unwrap_or(Value::Null);
        let missing: Vec<&str> = ["templates", "policy"]
            .into_iter()
            .filter(|i| !crate::services::booking::go_live::confirmed(&launch, i))
            .collect();
        if !missing.is_empty() {
            return Err(AppError::domain(
                axum::http::StatusCode::CONFLICT,
                "review_launch_checks",
                "check the review email templates and the policy page first (go-live checklist)",
            )
            .with_details(json!({ "missing": missing })));
        }
    }
    let mut tx = state.db.begin().await?;
    for (key, value) in &checked {
        let before =
            sqlx::query_scalar!("SELECT value FROM settings WHERE key = $1 FOR UPDATE", key)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(AppError::NotFound)?;
        if before == *value {
            continue;
        }
        sqlx::query!(
            "UPDATE settings SET value = $2, updated_by = $3, updated_at = now() WHERE key = $1",
            key,
            value,
            staff.id
        )
        .execute(&mut *tx)
        .await?;
        audit::record(
            &mut tx,
            &staff.actor(),
            "setting.updated",
            "setting",
            key,
            json!({ "before": before, "after": value }),
        )
        .await?;
        outbox::enqueue(&mut tx, &Event::SettingsUpdated { key: key.clone() }).await?;
    }
    tx.commit().await?;
    Ok(Json(current(&state).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_links_and_ids_are_checked() {
        assert!(valid_place_id("ChIJN1t_tDeuEmsRUsoyG83frY4"));
        assert!(!valid_place_id("ChIJ N1t"));
        assert!(valid_profile_url("https://maps.app.goo.gl/AbCdEf"));
        assert!(valid_profile_url(
            "https://www.google.com/maps/place/Mouzoun"
        ));
        assert!(!valid_profile_url("http://maps.app.goo.gl/AbCdEf"));
        assert!(!valid_profile_url("https://example.com/maps"));
        assert!(valid_review_url("https://g.page/r/CbXyZ/review"));
        assert!(valid_review_url(
            "https://search.google.com/local/writereview?placeid=ChIJN1t_tDeuEmsRUsoyG83frY4"
        ));
        assert!(!valid_review_url("https://g.page/mouzoun"));
    }
}
