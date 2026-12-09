//! The visitor's choice, as the browser keeps it in the strictly necessary `mz_consent` cookie
//! (written by the banner next to its `mz-consent` local-storage keys), and the measurement level
//! it allows. The server re-checks every batch against it: a browser cannot claim Level B.
//!
//! Cookie value: `1.<consent id>.<analytics><marketing><anonymous>.<unix seconds>`, e.g.
//! `1.5b3e…-…c1.101.1765190400` (analytics on, marketing off, anonymous measurement on). The
//! consent id is random and is never linked to the analytics visitor id.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

pub const COOKIE: &str = "mz_consent";
/// A choice lasts 6 months (CNIL), then the banner asks again.
pub const VALIDITY_DAYS: i64 = 182;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub consent_id: Uuid,
    pub analytics: bool,
    pub marketing: bool,
    /// Anonymous audience measurement (Level A) not refused.
    pub anonymous: bool,
    pub at: DateTime<Utc>,
}

pub fn parse(value: &str, now: DateTime<Utc>) -> Option<Choice> {
    let mut parts = value.split('.');
    if parts.next()? != "1" {
        return None;
    }
    let consent_id = Uuid::parse_str(parts.next()?).ok()?;
    let flags = parts.next()?.as_bytes();
    let at = DateTime::from_timestamp(parts.next()?.parse().ok()?, 0)?;
    if parts.next().is_some() || flags.len() != 3 || !flags.iter().all(|f| matches!(f, b'0' | b'1'))
    {
        return None;
    }
    let valid = at <= now + Duration::minutes(1) && now - at <= Duration::days(VALIDITY_DAYS);
    valid.then_some(Choice {
        consent_id,
        analytics: flags[0] == b'1',
        marketing: flags[1] == b'1',
        anonymous: flags[2] == b'1',
        at,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Nothing is recorded.
    None,
    /// Anonymous: no identifier on the device.
    A,
    /// Analytics accepted.
    B,
}

/// The level a batch is stored at. `asked_b`: the browser sent Level B with its ids;
/// `opt_out_signal`: Global Privacy Control or Do Not Track.
pub fn level(
    asked_b: bool,
    choice: Option<&Choice>,
    opt_out_signal: bool,
    exempt_mode: bool,
) -> Level {
    if choice.is_some_and(|c| !c.anonymous) {
        return Level::None; // the anonymous measurement itself was refused: nothing at all
    }
    if asked_b && !opt_out_signal && choice.is_some_and(|c| c.analytics) {
        return Level::B;
    }
    if exempt_mode { Level::A } else { Level::None }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Choices {
    pub analytics: bool,
    pub marketing: bool,
    pub exempt_measurement: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Banner,
    Preferences,
    Gpc,
    Withdrawal,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Banner => "banner",
            Self::Preferences => "preferences",
            Self::Gpc => "gpc",
            Self::Withdrawal => "withdrawal",
        }
    }
}

/// Proof of a choice (no IP, no user agent).
pub async fn record(
    db: &PgPool,
    consent_id: Uuid,
    policy_version: &str,
    choices: Choices,
    source: Source,
    locale: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO consent_records (id, consent_id, policy_version, choices, source, locale)
         VALUES ($1, $2, $3, $4, $5, (SELECT code FROM locales WHERE code = $6))",
    )
    .bind(Uuid::now_v7())
    .bind(consent_id)
    .bind(policy_version)
    .bind(sqlx::types::Json(choices))
    .bind(source.as_str())
    .bind(locale)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_and_level() {
        let now = DateTime::from_timestamp(1_765_190_400, 0).unwrap();
        let id = Uuid::new_v4();
        let v = format!("1.{id}.101.{}", now.timestamp() - 3600);
        let c = parse(&v, now).unwrap();
        assert!(c.analytics && !c.marketing && c.anonymous);
        assert_eq!(c.consent_id, id);
        // Expired after 6 months; garbage refused.
        assert!(
            parse(
                &format!("1.{id}.101.{}", now.timestamp() - 183 * 86_400),
                now
            )
            .is_none()
        );
        assert!(parse("1.x.101.1", now).is_none());
        assert!(parse(&format!("1.{id}.12.{}", now.timestamp()), now).is_none());

        assert_eq!(level(true, Some(&c), false, true), Level::B);
        assert_eq!(level(true, Some(&c), true, true), Level::A); // GPC
        assert_eq!(level(true, None, false, true), Level::A); // no choice: no Level B
        assert_eq!(level(false, None, false, false), Level::None); // exemption off
        let refused = parse(&format!("1.{id}.000.{}", now.timestamp()), now).unwrap();
        assert_eq!(level(false, Some(&refused), false, true), Level::None);
        let no_analytics = parse(&format!("1.{id}.001.{}", now.timestamp()), now).unwrap();
        assert_eq!(level(true, Some(&no_analytics), false, true), Level::A);
    }
}
