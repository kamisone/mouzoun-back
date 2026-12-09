//! Admin › Statistiques (`/v1/admin/analytics/...`): read-only reports (`analytics.read`), CSV
//! export (`analytics.export`, audit-logged) and the settings (`analytics.manage`,
//! audit-logged). Reports are cached in Redis for 5 minutes (60 s when the range includes
//! today), keyed by the normalised query.

use std::{collections::BTreeMap, time::Duration};

use axum::{
    Json,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    services::{
        analytics::{
            channel::Rule,
            collector, ingest, keys,
            maintenance::{AGGREGATE_MAX_MONTHS, RAW_MAX_MONTHS},
            realtime,
            report::{self, Params},
            rollup,
        },
        audit,
        outbox::{self, Event},
        reviews::form,
        shop::legal_pages,
    },
    state::AppState,
};

const TTL: Duration = Duration::from_secs(300);
const TTL_TODAY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Report {
    Overview,
    Funnel,
    Dropoff,
    Demand,
    Products,
    Traffic,
}

impl Report {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "overview" => Self::Overview,
            "funnel" => Self::Funnel,
            "dropoff" => Self::Dropoff,
            "demand" => Self::Demand,
            "products" => Self::Products,
            "traffic" => Self::Traffic,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Funnel => "funnel",
            Self::Dropoff => "dropoff",
            Self::Demand => "demand",
            Self::Products => "products",
            Self::Traffic => "traffic",
        }
    }
    /// The rows a CSV export carries.
    fn rows(self) -> &'static str {
        match self {
            Self::Overview => "series",
            Self::Funnel => "groups",
            Self::Dropoff => "reasons",
            Self::Demand => "table",
            Self::Products | Self::Traffic => "rows",
        }
    }
}

/// Builds (or reads from the cache) one report.
async fn build(state: &AppState, report: Report, raw: Params) -> AppResult<Value> {
    let today = crate::camp_time::today(state.clock.now());
    let searched = raw
        .from
        .zip(raw.to)
        .or_else(|| raw.from.map(|f| (f, today)));
    let p = raw.normalise(today)?;
    // `get_json`/`set_json` add the cache prefix themselves.
    let key = {
        let normalised = serde_json::to_string(&(report.name(), &p, searched)).unwrap_or_default();
        format!(
            "analytics:report:{}",
            keys::hex(&Sha256::digest(normalised.as_bytes()))
        )
    };
    if let Some(v) = state.cache.get_json::<Value>(&key).await {
        return Ok(v);
    }
    let db = &state.db;
    let mut value = match report {
        Report::Overview => report::overview(db, &p).await?,
        Report::Funnel => report::funnel(db, &p).await?,
        Report::Dropoff => report::dropoff(db, &p).await?,
        Report::Demand => report::demand(db, &p, today, searched).await?,
        Report::Products => report::products(db, &p).await?,
        Report::Traffic => report::traffic(db, &p).await?,
    };
    if report == Report::Overview {
        value["notes"]["last_rollup"] = json!(rollup::last_done(&state.cache).await);
    }
    let ttl = if p.to >= Some(today) || report == Report::Demand {
        TTL_TODAY
    } else {
        TTL
    };
    state.cache.set_json(&key, &value, ttl).await;
    Ok(value)
}

macro_rules! report_handler {
    ($name:ident, $report:expr) => {
        pub async fn $name(
            State(state): State<AppState>,
            staff: Staff,
            Query(p): Query<Params>,
        ) -> AppResult<Json<Value>> {
            staff.require("analytics.read")?;
            Ok(Json(build(&state, $report, p).await?))
        }
    };
}

report_handler!(overview, Report::Overview);
report_handler!(funnel, Report::Funnel);
report_handler!(dropoff, Report::Dropoff);
report_handler!(demand, Report::Demand);
report_handler!(products, Report::Products);
report_handler!(traffic, Report::Traffic);

pub async fn realtime(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("analytics.read")?;
    let live = realtime::read(&state.cache, chrono::Utc::now()).await?;
    Ok(Json(json!(live)))
}

/// The three tiles of the admin home (bookings paid this week, conversion vs last week, top
/// drop-off reason).
pub async fn home(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("analytics.read")?;
    let today = crate::camp_time::today(state.clock.now());
    let key = format!("analytics:report:home:{today}");
    if let Some(v) = state.cache.get_json::<Value>(&key).await {
        return Ok(Json(v));
    }
    let v = report::home(&state.db, today).await?;
    state.cache.set_json(&key, &v, TTL_TODAY).await;
    Ok(Json(v))
}

#[derive(Debug, serde::Deserialize)]
pub struct ExportQuery {
    report: String,
    #[serde(flatten)]
    rest: BTreeMap<String, String>,
}

/// `GET /export.csv?report=…&<the report's parameters>` (audit-logged).
pub async fn export(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    staff.require("analytics.export")?;
    let report =
        Report::parse(&q.report).ok_or_else(|| AppError::BadRequest("unknown report".into()))?;
    // The parameters as strings → typed (same rules as the JSON reports).
    let params: Params = serde_json::from_value(Value::Object(
        q.rest
            .iter()
            .map(|(k, v)| {
                let v = if k == "step" {
                    v.parse::<i64>().map_or(json!(v), |n| json!(n))
                } else {
                    json!(v)
                };
                (k.clone(), v)
            })
            .collect::<Map<_, _>>(),
    ))
    .map_err(|_| AppError::BadRequest("invalid parameter".into()))?;
    let value = build(&state, report, params).await?;
    let rows = value[report.rows()].as_array().cloned().unwrap_or_default();
    let mut conn = state.db.acquire().await?;
    audit::record(
        &mut conn,
        &staff.actor(),
        "analytics.exported",
        "analytics_report",
        report.name(),
        json!({ "query": q.rest, "rows": rows.len() }),
    )
    .await?;
    let filename = format!(
        "attachment; filename=\"statistiques-{}-{}.csv\"",
        report.name(),
        crate::camp_time::today(state.clock.now())
    );
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, filename),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        report::csv(&rows),
    )
        .into_response())
}

// ---- Settings -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Kind {
    Bool,
    Range(i64, i64),
    Ga4,
    AdsConversion,
    Rules,
}

const KEYS: &[(&str, Kind)] = &[
    ("analytics.enabled", Kind::Bool),
    ("analytics.exempt_mode", Kind::Bool),
    (
        "analytics.raw_retention_months",
        Kind::Range(1, RAW_MAX_MONTHS),
    ),
    (
        "analytics.aggregate_retention_months",
        Kind::Range(1, AGGREGATE_MAX_MONTHS),
    ),
    ("analytics.session_timeout_minutes", Kind::Range(5, 240)),
    ("analytics.exclude_admins", Kind::Bool),
    ("analytics.ga4_measurement_id", Kind::Ga4),
    ("analytics.google_ads_conversion", Kind::AdsConversion),
    ("analytics.channel_rules", Kind::Rules),
];

pub fn valid_ga4(id: &str) -> bool {
    id.strip_prefix("G-").is_some_and(|r| {
        (4..=20).contains(&r.len())
            && r.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    })
}

/// `AW-123456789/AbC-dEf_123`.
pub fn valid_ads_conversion(v: &str) -> bool {
    let Some((id, label)) = v.strip_prefix("AW-").and_then(|r| r.split_once('/')) else {
        return false;
    };
    (6..=15).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_digit())
        && (4..=40).contains(&label.len())
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_pattern(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 100
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*'))
        && !p.starts_with('.')
}

fn check(kind: Kind, value: &Value) -> Result<Value, &'static str> {
    let text = |v: &Value| v.as_str().map(|s| s.trim().to_string());
    match kind {
        Kind::Bool => value.as_bool().map(Value::Bool).ok_or("invalid"),
        Kind::Range(min, max) => match value.as_i64() {
            Some(n) if (min..=max).contains(&n) => Ok(json!(n)),
            _ => Err("out_of_range"),
        },
        Kind::Ga4 => match text(value) {
            Some(s) if s.is_empty() || valid_ga4(&s) => Ok(json!(s)),
            _ => Err("invalid_ga4_id"),
        },
        Kind::AdsConversion => match text(value) {
            Some(s) if s.is_empty() || valid_ads_conversion(&s) => Ok(json!(s)),
            _ => Err("invalid_ads_conversion"),
        },
        Kind::Rules => {
            let rules: Vec<Rule> =
                serde_json::from_value(value.clone()).map_err(|_| "invalid_rules")?;
            if rules.len() > 300 {
                return Err("too_many");
            }
            if rules.iter().any(|r| {
                !valid_pattern(&r.pattern)
                    || r.path
                        .as_deref()
                        .is_some_and(|p| !p.starts_with('/') || p.len() > 100)
            }) {
                return Err("invalid_rules");
            }
            Ok(serde_json::to_value(rules).map_err(|_| "invalid_rules")?)
        }
    }
}

async fn current(state: &AppState) -> AppResult<Value> {
    let keys: Vec<String> = KEYS.iter().map(|(k, _)| k.to_string()).collect();
    let rows: Vec<(String, Value)> =
        sqlx::query_as("SELECT key, value FROM settings WHERE key = ANY($1)")
            .bind(&keys)
            .fetch_all(&state.db)
            .await?;
    let values: Map<String, Value> = rows.into_iter().collect();
    let now = chrono::Utc::now();
    let salt = keys::last_rotation(&state.cache).await;
    let declared = |name: &str| legal_pages::COOKIES.iter().any(|c| c.name == name);
    Ok(json!({
        "values": values,
        "maxima": { "raw_retention_months": RAW_MAX_MONTHS, "aggregate_retention_months": AGGREGATE_MAX_MONTHS },
        // "Vérifier la configuration".
        "checks": {
            "banner_has_analytics": true,
            "cookie_policy_lists_cookies": declared("mz_vid") && declared("mz_sid") && declared("mz_noanalytics"),
            "salt_rotated_at": salt,
            "salt_fresh": salt.is_some_and(|t| now - t < chrono::Duration::hours(25)),
            "last_rollup": rollup::last_done(&state.cache).await,
            "stream_lag": ingest::lag(&state.cache).await,
            "today": collector::metrics(&state.cache, now).await,
            "country_database": state.analytics.geo.is_loaded(),
        },
    }))
}

pub async fn get_settings(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("analytics.manage")?;
    Ok(Json(current(&state).await?))
}

pub async fn update_settings(
    State(state): State<AppState>,
    staff: Staff,
    Json(body): Json<Map<String, Value>>,
) -> AppResult<Json<Value>> {
    staff.require("analytics.manage")?;
    let mut errors: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut checked = vec![];
    for (key, value) in &body {
        match KEYS.iter().find(|(k, _)| k == key) {
            None => {
                errors.insert(key.clone(), "unknown");
            }
            Some((_, kind)) => match check(*kind, value) {
                Ok(v) => checked.push((key.clone(), v)),
                Err(code) => {
                    errors.insert(key.clone(), code);
                }
            },
        }
    }
    if !errors.is_empty() {
        return Err(form::invalid_fields(errors));
    }
    let mut tx = state.db.begin().await?;
    for (key, value) in &checked {
        let before: Option<Value> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = $1 FOR UPDATE")
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        let before = before.ok_or(AppError::NotFound)?;
        if before == *value {
            continue;
        }
        sqlx::query(
            "UPDATE settings SET value = $2, updated_by = $3, updated_at = now() WHERE key = $1",
        )
        .bind(key)
        .bind(value)
        .bind(staff.id)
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
    state.analytics.forget_settings();
    Ok(Json(current(&state).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_values_are_checked() {
        assert_eq!(check(Kind::Range(1, 13), &json!(13)), Ok(json!(13)));
        assert_eq!(check(Kind::Range(1, 13), &json!(14)), Err("out_of_range"));
        assert_eq!(check(Kind::Range(1, 25), &json!(26)), Err("out_of_range"));
        assert!(valid_ga4("G-ABC123XYZ"));
        assert!(!valid_ga4("UA-1234-1") && !valid_ga4("G-abc"));
        assert!(valid_ads_conversion("AW-123456789/AbC-dEf_123"));
        assert!(!valid_ads_conversion("AW-123/x") && !valid_ads_conversion("AW-123456789"));
        assert_eq!(check(Kind::Ga4, &json!("")), Ok(json!("")));
        assert!(
            check(
                Kind::Rules,
                &json!([{"match": "tripadvisor.*", "channel": "ota"}])
            )
            .is_ok()
        );
        assert!(
            check(
                Kind::Rules,
                &json!([{"match": "trip advisor", "channel": "ota"}])
            )
            .is_err()
        );
        assert!(check(Kind::Rules, &json!([{"match": "x.com", "channel": "nope"}])).is_err());
        assert!(
            check(
                Kind::Rules,
                &json!([{"match": "google.*", "path": "maps", "channel": "maps"}])
            )
            .is_err()
        );
    }
}
