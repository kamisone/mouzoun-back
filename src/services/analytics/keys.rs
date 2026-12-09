//! Session and visitor keys. Nothing here can be turned back into an IP address or a cookie value.
//!
//! - Level A (no consent): `SHA-256(daily salt ‖ site ‖ truncated IP ‖ user agent)`. The salt is
//!   random, kept in Redis only for the current Casablanca day (it expires at midnight and the
//!   rotation job deletes any other day's salt), so the same visitor is a new session the next
//!   day and yesterday's keys can never be recomputed.
//! - Level B (analytics accepted): `SHA-256(pepper ‖ kind ‖ random id)` of the first-party
//!   `mz_vid` cookie and the `mz_sid` session id; the raw ids are never stored.

use std::net::IpAddr;

use chrono::{DateTime, Days, NaiveDate, Utc};
use rand::RngCore;
use redis::AsyncCommands;
use sha2::{Digest, Sha256};

use crate::{camp_time, infra::cache::Cache};

pub type Key = [u8; 32];

const SALT_PREFIX: &str = "analytics:salt:";
const ROTATED_AT: &str = "analytics:salt-rotated-at";

fn salt_key(cache: &Cache, day: NaiveDate) -> String {
    cache.key(&format!("{SALT_PREFIX}{}", day.format("%Y%m%d")))
}

/// Next Casablanca midnight, as a Unix timestamp.
fn next_midnight(now: DateTime<Utc>) -> i64 {
    let tomorrow = camp_time::today(now) + Days::new(1);
    camp_time::to_utc(tomorrow.and_hms_opt(0, 0, 0).expect("midnight")).timestamp()
}

/// Today's salt, created on first use. `None` when Redis is unreachable (no event is stored then).
pub async fn daily_salt(cache: &Cache, now: DateTime<Utc>) -> Option<Key> {
    let key = salt_key(cache, camp_time::today(now));
    let mut conn = cache.connection();
    let mut fresh = [0u8; 32];
    rand::rng().fill_bytes(&mut fresh);
    let opts = redis::SetOptions::default()
        .conditional_set(redis::ExistenceCheck::NX)
        .with_expiration(redis::SetExpiry::EXAT(
            next_midnight(now).max(now.timestamp() + 1) as u64,
        ));
    let _: Option<String> = conn
        .set_options(&key, hex(&fresh), opts)
        .await
        .map_err(|e| tracing::warn!(error = %e, "analytics: salt unavailable"))
        .ok()?;
    let stored: Option<String> = conn.get(&key).await.ok()?;
    unhex(&stored?)
}

/// Deletes every salt but today's (the midnight rotation; expiry already does it, this makes it
/// certain). Returns how many were deleted.
pub async fn rotate(cache: &Cache, now: DateTime<Utc>) -> redis::RedisResult<usize> {
    let today = salt_key(cache, camp_time::today(now));
    let mut conn = cache.connection();
    let pattern = cache.key(&format!("{SALT_PREFIX}*"));
    let mut keys: Vec<String> = Vec::new();
    let mut cursor: u64 = 0;
    loop {
        let (next, batch): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(&pattern)
            .arg("COUNT")
            .arg(200)
            .query_async(&mut conn)
            .await?;
        keys.extend(batch);
        if next == 0 {
            break;
        }
        cursor = next;
    }
    let old: Vec<String> = keys.into_iter().filter(|k| *k != today).collect();
    if !old.is_empty() {
        let _: () = conn.del(&old).await?;
    }
    let _: () = conn.set(cache.key(ROTATED_AT), now.timestamp()).await?;
    Ok(old.len())
}

/// When the salts were last checked by the rotation job (settings › "Vérifier la configuration").
pub async fn last_rotation(cache: &Cache) -> Option<DateTime<Utc>> {
    let mut conn = cache.connection();
    let ts: Option<i64> = conn.get(cache.key(ROTATED_AT)).await.ok()?;
    DateTime::from_timestamp(ts?, 0)
}

/// IPv4 /24, IPv6 /48: enough to tell visitors apart for a day, not to locate a household.
pub fn truncate_ip(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.{}.0", o[0], o[1], o[2])
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::", s[0], s[1], s[2])
        }
    }
}

pub fn level_a(salt: &Key, site: &str, ip: Option<IpAddr>, ua: &str) -> Key {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(b"\0");
    h.update(site.as_bytes());
    h.update(b"\0");
    h.update(ip.map(truncate_ip).unwrap_or_default().as_bytes());
    h.update(b"\0");
    h.update(ua.as_bytes());
    h.finalize().into()
}

/// The pepper of the Level B hashes: `ANALYTICS_PEPPER`, or derived from the JWT secret.
pub fn pepper(configured: Option<&str>, jwt_secret: &str) -> Key {
    let mut h = Sha256::new();
    match configured {
        Some(p) => h.update(p.as_bytes()),
        None => {
            h.update(b"mouzoun-analytics-pepper\0");
            h.update(jwt_secret.as_bytes());
        }
    }
    h.finalize().into()
}

/// `kind`: `b"v"` (visitor, `mz_vid`) or `b"s"` (session, `mz_sid`).
pub fn level_b(pepper: &Key, kind: &[u8], id: &str) -> Key {
    let mut h = Sha256::new();
    h.update(pepper);
    h.update(kind);
    h.update(b"\0");
    h.update(id.as_bytes());
    h.finalize().into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Key> {
    let mut out = [0u8; 32];
    if s.len() != 64 {
        return None;
    }
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ips_are_truncated() {
        assert_eq!(
            truncate_ip("196.200.131.77".parse().unwrap()),
            "196.200.131.0"
        );
        assert_eq!(
            truncate_ip("2a01:cb00:1234:5678::1".parse().unwrap()),
            "2a01:cb00:1234::"
        );
    }

    #[test]
    fn keys_depend_on_the_salt_and_the_pepper() {
        let ip = Some("196.200.131.77".parse().unwrap());
        let a = level_a(&[1; 32], "mouzoun.ma", ip, "UA");
        assert_eq!(
            a,
            level_a(
                &[1; 32],
                "mouzoun.ma",
                Some("196.200.131.9".parse().unwrap()),
                "UA"
            )
        );
        assert_ne!(a, level_a(&[2; 32], "mouzoun.ma", ip, "UA"));
        let p = pepper(None, "secret");
        assert_ne!(p, pepper(Some("other"), "secret"));
        assert_ne!(level_b(&p, b"v", "id"), level_b(&p, b"s", "id"));
        assert_eq!(unhex(&hex(&a)), Some(a));
    }
}
