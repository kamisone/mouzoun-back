//! Typed `reviews.*` settings, with the defaults of 0046 when a row is missing or malformed.

use std::collections::HashMap;

use chrono::NaiveTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgExecutor;

/// Which subjects a criterion applies to (`reviews.criteria[].applies_to`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriterionScope {
    Camp,
    Accommodation,
    Activity,
    Package,
    ShopProduct,
}

impl CriterionScope {
    /// Scope of a product kind (`products.kind`); `None` for kinds without a review form.
    pub fn of_product_kind(kind: &str) -> Option<Self> {
        Some(match kind {
            "accommodation" => Self::Accommodation,
            "activity" => Self::Activity,
            "package" => Self::Package,
            "shop_product" => Self::ShopProduct,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub code: String,
    pub applies_to: CriterionScope,
    #[serde(default)]
    pub sort_order: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GoogleSettings {
    pub place_id: Option<String>,
    pub profile_url: Option<String>,
    /// The short "ask for reviews" link pasted from Google (g.page/r/...).
    pub review_url: Option<String>,
    pub show_link: bool,
    /// Google's own rating, typed by the owner: shown apart, labelled as Google's, never merged
    /// with ours and never in JSON-LD.
    pub rating: Option<f64>,
    pub count: Option<i64>,
    pub updated_on: Option<chrono::NaiveDate>,
}

impl GoogleSettings {
    /// Where a guest writes a Google review: the pasted short link wins, else the Place ID link.
    pub fn write_review_url(&self) -> Option<String> {
        self.review_url.clone().or_else(|| {
            self.place_id
                .as_ref()
                .map(|id| format!("https://search.google.com/local/writereview?placeid={id}"))
        })
    }

    /// The Google card after a review (thank-you screen, `review_published`): shown to every
    /// reviewer alike, whatever their rating (no review gating).
    pub fn share_url(&self) -> Option<String> {
        self.show_link.then(|| self.write_review_url()).flatten()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewSettings {
    pub request_enabled: bool,
    pub delay_hours: i64,
    pub window: (NaiveTime, NaiveTime),
    pub reminder_enabled: bool,
    pub reminder_days: i64,
    pub ttl_days: i64,
    pub cooldown_days: i64,
    pub shop_orders: bool,
    pub edit_hours: i64,
    pub photos_enabled: bool,
    pub photos_max: i64,
    pub min_count_to_display: i64,
    pub min_count_for_criteria: i64,
    pub retention_years: i64,
    pub reply_email_enabled: bool,
    pub criteria: Vec<Criterion>,
    pub google: GoogleSettings,
    /// `privacy.data_retention.reviews_technical_days`: IP hashes and request emails.
    pub technical_retention_days: i64,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self::from_map(&HashMap::new())
    }
}

fn time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s, "%H:%M").ok()
}

impl ReviewSettings {
    pub async fn load(db: impl PgExecutor<'_>) -> sqlx::Result<Self> {
        let rows = sqlx::query!(
            "SELECT key, value FROM settings WHERE key LIKE 'reviews.%' OR key = 'privacy.data_retention'"
        )
        .fetch_all(db)
        .await?;
        Ok(Self::from_map(
            &rows.into_iter().map(|r| (r.key, r.value)).collect(),
        ))
    }

    pub fn from_map(m: &HashMap<String, Value>) -> Self {
        let num = |k: &str, d: i64, min: i64, max: i64| {
            m.get(k)
                .and_then(Value::as_i64)
                .unwrap_or(d)
                .clamp(min, max)
        };
        let flag = |k: &str, d: bool| m.get(k).and_then(Value::as_bool).unwrap_or(d);
        let text = |k: &str| {
            m.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let window = m
            .get("reviews.request.send_window")
            .and_then(|w| {
                Some((
                    time(w.get("start")?.as_str()?)?,
                    time(w.get("end")?.as_str()?)?,
                ))
            })
            .filter(|(s, e)| s < e)
            .unwrap_or((
                NaiveTime::from_hms_opt(9, 0, 0).expect("valid"),
                NaiveTime::from_hms_opt(20, 0, 0).expect("valid"),
            ));
        let criteria = m
            .get("reviews.criteria")
            .and_then(|v| serde_json::from_value::<Vec<Criterion>>(v.clone()).ok())
            .unwrap_or_else(default_criteria);
        Self {
            // Off unless turned on (0047): the owner enables requests at go-live.
            request_enabled: flag("reviews.request.enabled", false),
            delay_hours: num("reviews.request.delay_hours", 20, 0, 24 * 30),
            window,
            reminder_enabled: flag("reviews.request.reminder_enabled", true),
            reminder_days: num("reviews.request.reminder_days", 5, 1, 60),
            ttl_days: num("reviews.request.ttl_days", 60, 1, 365),
            cooldown_days: num("reviews.request.cooldown_days", 180, 0, 3650),
            shop_orders: flag("reviews.request.shop_orders", false),
            edit_hours: num("reviews.edit_hours", 48, 0, 24 * 60),
            photos_enabled: flag("reviews.photos.enabled", true),
            photos_max: num("reviews.photos.max", 6, 0, 20),
            min_count_to_display: num("reviews.min_count_to_display", 3, 1, 1000),
            min_count_for_criteria: num("reviews.min_count_for_criteria", 3, 1, 1000),
            retention_years: num("reviews.retention_years", 5, 1, 50),
            reply_email_enabled: flag("reviews.reply_email_enabled", true),
            criteria,
            google: GoogleSettings {
                place_id: text("reviews.google.place_id"),
                profile_url: text("reviews.google.profile_url"),
                review_url: text("reviews.google.review_url"),
                show_link: flag("reviews.google.show_link", true),
                rating: m
                    .get("reviews.google.rating")
                    .and_then(Value::as_f64)
                    .filter(|r| (1.0..=5.0).contains(r)),
                count: m
                    .get("reviews.google.count")
                    .and_then(Value::as_i64)
                    .filter(|c| *c >= 0),
                updated_on: text("reviews.google.updated_on").and_then(|d| d.parse().ok()),
            },
            technical_retention_days: m
                .get("privacy.data_retention")
                .and_then(|v| v.get("reviews_technical_days"))
                .and_then(Value::as_i64)
                .unwrap_or(365)
                .clamp(30, 3650),
        }
    }

    /// Criteria of one subject, in display order.
    pub fn criteria_for(&self, scope: CriterionScope) -> Vec<&str> {
        let mut c: Vec<&Criterion> = self
            .criteria
            .iter()
            .filter(|c| c.applies_to == scope)
            .collect();
        c.sort_by_key(|c| c.sort_order);
        c.into_iter().map(|c| c.code.as_str()).collect()
    }
}

pub fn default_criteria() -> Vec<Criterion> {
    use CriterionScope::*;
    let list: &[(&str, CriterionScope)] = &[
        ("cleanliness", Camp),
        ("welcome", Camp),
        ("location", Camp),
        ("comfort", Camp),
        ("food", Camp),
        ("value", Camp),
        ("comfort", Accommodation),
        ("cleanliness", Accommodation),
        ("value", Accommodation),
        ("guide", Activity),
        ("organisation", Activity),
        ("value", Activity),
        ("organisation", Package),
        ("value", Package),
        ("quality", ShopProduct),
        ("value", ShopProduct),
    ];
    list.iter()
        .enumerate()
        .map(|(i, (code, scope))| Criterion {
            code: (*code).into(),
            applies_to: *scope,
            sort_order: (i as i32 + 1) * 10,
        })
        .collect()
}

/// Checks `sub_ratings` against the criteria of the subject: known keys, integer values 1..=5.
/// Returns the offending key on failure.
pub fn validate_sub_ratings(
    settings: &ReviewSettings,
    scope: CriterionScope,
    sub_ratings: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    let allowed = settings.criteria_for(scope);
    for (k, v) in sub_ratings {
        if !allowed.contains(&k.as_str()) {
            return Err(k.clone());
        }
        match v.as_i64() {
            Some(1..=5) => {}
            _ => return Err(k.clone()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_match_the_migration() {
        let s = ReviewSettings::default();
        assert_eq!(s.delay_hours, 20);
        assert_eq!(s.window.0.to_string(), "09:00:00");
        assert_eq!(s.window.1.to_string(), "20:00:00");
        assert_eq!(
            s.criteria_for(CriterionScope::Camp),
            [
                "cleanliness",
                "welcome",
                "location",
                "comfort",
                "food",
                "value"
            ]
        );
        assert_eq!(
            s.criteria_for(CriterionScope::Activity),
            ["guide", "organisation", "value"]
        );
        assert_eq!(s.google.share_url(), None);
    }

    #[test]
    fn the_pasted_google_link_wins_over_the_place_id() {
        let mut m = HashMap::new();
        m.insert("reviews.google.place_id".into(), json!("ChIJ123"));
        let s = ReviewSettings::from_map(&m);
        assert_eq!(
            s.google.share_url().as_deref(),
            Some("https://search.google.com/local/writereview?placeid=ChIJ123")
        );
        m.insert(
            "reviews.google.review_url".into(),
            json!("https://g.page/r/abc/review"),
        );
        let s = ReviewSettings::from_map(&m);
        assert_eq!(
            s.google.share_url().as_deref(),
            Some("https://g.page/r/abc/review")
        );
        m.insert("reviews.google.show_link".into(), json!(false));
        assert_eq!(ReviewSettings::from_map(&m).google.share_url(), None);
    }

    #[test]
    fn sub_ratings_are_checked_against_the_subject_criteria() {
        let s = ReviewSettings::default();
        let ok = json!({"guide": 5, "value": 3});
        assert!(
            validate_sub_ratings(&s, CriterionScope::Activity, ok.as_object().unwrap()).is_ok()
        );
        let unknown = json!({"food": 5});
        assert_eq!(
            validate_sub_ratings(&s, CriterionScope::Activity, unknown.as_object().unwrap()),
            Err("food".into())
        );
        let out_of_range = json!({"guide": 6});
        assert!(
            validate_sub_ratings(
                &s,
                CriterionScope::Activity,
                out_of_range.as_object().unwrap()
            )
            .is_err()
        );
        let not_int = json!({"guide": 4.5});
        assert!(
            validate_sub_ratings(&s, CriterionScope::Activity, not_int.as_object().unwrap())
                .is_err()
        );
    }

    #[test]
    fn a_broken_window_falls_back_to_the_default() {
        let mut m = HashMap::new();
        m.insert(
            "reviews.request.send_window".into(),
            json!({"start": "21:00", "end": "08:00"}),
        );
        assert_eq!(
            ReviewSettings::from_map(&m).window.0.to_string(),
            "09:00:00"
        );
    }
}
