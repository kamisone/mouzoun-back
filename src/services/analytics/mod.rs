//! First-party, consent-aware audience measurement of the booking and shop funnels
//! (docs/analytics/README.md).
//!
//! - `schema`: the event list (`analytics/events.json`), validation, generated types;
//! - `collector`: `POST /v1/collect` → Redis stream; `ingest`: stream → Postgres;
//! - `consent`: the `mz_consent` cookie, the measurement level, consent proof;
//! - `clean`, `channel`, `ua`, `geo`, `keys`: what is derived from a request, and how it is
//!   reduced so that nothing identifying is kept;
//! - `conversions`: purchases and orders recorded by the server (no booking or order id);
//! - `rollup`: events → sessions and daily tables; `realtime`: the last 5 minutes;
//! - `maintenance`: partitions, salt rotation, country database, retention, the 03:00 pass.

pub mod channel;
pub mod clean;
pub mod collector;
pub mod consent;
pub mod conversions;
#[rustfmt::skip]
pub mod events_gen;
pub mod geo;
pub mod ingest;
pub mod keys;
pub mod maintenance;
pub mod realtime;
pub mod report;
pub mod rollup;
pub mod schema;
pub mod ua;

use std::{
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use sqlx::PgPool;

use crate::config::Config;

/// The analytics settings the collector needs on every batch (cached 30 s).
#[derive(Debug, Clone)]
pub struct Settings {
    pub enabled: bool,
    pub exempt_mode: bool,
    pub exclude_admins: bool,
    pub session_timeout_minutes: i64,
    pub rules: Vec<channel::Rule>,
    /// Optional Google Analytics 4 (`G-…`), loaded by the browser only after consent.
    pub ga4_measurement_id: String,
    /// Optional Google Ads conversion (`AW-…/label`), sent only with marketing consent.
    pub google_ads_conversion: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            exempt_mode: true,
            exclude_admins: true,
            session_timeout_minutes: 30,
            rules: channel::default_rules(),
            ga4_measurement_id: String::new(),
            google_ads_conversion: String::new(),
        }
    }
}

const SETTINGS_TTL: Duration = Duration::from_secs(30);

type CachedSettings = Arc<RwLock<Option<(Instant, Arc<Settings>)>>>;

/// Shared by the HTTP handlers and the jobs (part of `AppState`).
#[derive(Clone)]
pub struct Analytics {
    pub geo: geo::Geo,
    pub pepper: keys::Key,
    /// The site's own host names: a referrer from them is not a source.
    pub own_hosts: Vec<String>,
    settings: CachedSettings,
}

fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .host_str()
        .map(|h| h.to_ascii_lowercase())
}

impl Analytics {
    pub fn new(config: &Config) -> Self {
        let mut own_hosts: Vec<String> = std::iter::once(config.email.public_site_url.as_str())
            .chain(config.cors_origins.iter().map(String::as_str))
            .filter_map(host_of)
            .collect();
        own_hosts.dedup();
        Self {
            geo: geo::Geo::new(config.analytics.geoip_dir.clone()),
            pepper: keys::pepper(config.analytics.pepper.as_deref(), &config.jwt_secret),
            own_hosts,
            settings: Arc::default(),
        }
    }

    /// The site name mixed into the Level A hash.
    pub fn site(&self) -> &str {
        self.own_hosts.first().map_or("mouzoun", String::as_str)
    }

    pub async fn settings(&self, db: &PgPool) -> Arc<Settings> {
        if let Ok(guard) = self.settings.read()
            && let Some((at, s)) = guard.as_ref()
            && at.elapsed() < SETTINGS_TTL
        {
            return s.clone();
        }
        let fresh = Arc::new(load_settings(db).await);
        if let Ok(mut guard) = self.settings.write() {
            *guard = Some((Instant::now(), fresh.clone()));
        }
        fresh
    }

    /// After the settings changed (admin).
    pub fn forget_settings(&self) {
        if let Ok(mut guard) = self.settings.write() {
            *guard = None;
        }
    }
}

async fn load_settings(db: &PgPool) -> Settings {
    let rows: Vec<(String, serde_json::Value)> =
        sqlx::query_as("SELECT key, value FROM settings WHERE key LIKE 'analytics.%'")
            .fetch_all(db)
            .await
            .unwrap_or_default();
    let mut s = Settings::default();
    for (key, value) in rows {
        match key.as_str() {
            "analytics.enabled" => s.enabled = value.as_bool().unwrap_or(true),
            "analytics.exempt_mode" => s.exempt_mode = value.as_bool().unwrap_or(true),
            "analytics.exclude_admins" => s.exclude_admins = value.as_bool().unwrap_or(true),
            "analytics.session_timeout_minutes" => {
                s.session_timeout_minutes = value.as_i64().filter(|m| *m > 0).unwrap_or(30);
            }
            "analytics.ga4_measurement_id" => {
                s.ga4_measurement_id = value.as_str().unwrap_or_default().to_string();
            }
            "analytics.google_ads_conversion" => {
                s.google_ads_conversion = value.as_str().unwrap_or_default().to_string();
            }
            "analytics.channel_rules" => {
                if let Ok(rules) = serde_json::from_value(value) {
                    s.rules = rules;
                }
            }
            _ => {}
        }
    }
    s
}
