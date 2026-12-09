//! What a collected event may say about the page: the path without personal data, the referrer's
//! domain only, the allow-listed query parameters (UTM, `ref`). Anything that looks like an email,
//! a phone number, a booking or order reference or a token is masked or dropped.

use std::sync::LazyLock;

use regex::Regex;

static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[^\s@/?&=]+@[^\s@/?&=]+\.[a-z]{2,}").unwrap());
/// 9 digits or more, possibly separated (a date has 8).
static PHONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\+?\d(?:[\s().\-]*\d){8,}").unwrap());
/// Booking `MZ-26-000123`, order `MZS-26-000123`.
static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bMZ[A-Z]?-?\d{2}-?\d{6}\b").unwrap());

/// Personal-looking text: an email, a phone number, a booking or order reference, a token.
pub fn looks_personal(s: &str) -> bool {
    let decoded = percent_encoding::percent_decode_str(s).decode_utf8_lossy();
    EMAIL.is_match(&decoded)
        || PHONE.is_match(&decoded)
        || REFERENCE.is_match(&decoded)
        || decoded.split(['/', '?', '&', '=', ' ']).any(is_token)
}

/// A secret-looking segment: 20+ URL-safe characters mixing digits with capitals or `_`
/// (base64url tokens), or 24+ hexadecimal characters. Slugs (lower case, digits, `-`) and UUIDs
/// are not tokens.
pub fn is_token(seg: &str) -> bool {
    if seg.len() == 36 && uuid::Uuid::parse_str(seg).is_ok() {
        return false;
    }
    let urlsafe = seg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !urlsafe || seg.len() < 20 {
        return false;
    }
    let digit = seg.bytes().any(|b| b.is_ascii_digit());
    let upper_or_underscore = seg.bytes().any(|b| b.is_ascii_uppercase() || b == b'_');
    let hex = seg.len() >= 24 && seg.bytes().all(|b| b.is_ascii_hexdigit());
    (digit && upper_or_underscore) || hex
}

/// UTM parameters of the landing URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Utm {
    pub source: Option<String>,
    pub medium: Option<String>,
    pub campaign: Option<String>,
    pub content: Option<String>,
    pub term: Option<String>,
}

impl Utm {
    pub fn is_empty(&self) -> bool {
        self.source.is_none() && self.medium.is_none() && self.campaign.is_none()
    }
}

/// Ad click identifiers seen in the URL. Only their presence is used (channel grouping); the
/// values are kept nowhere (Google Ads, with marketing consent, is handled in the browser).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClickIds {
    pub google: bool,
    pub meta: bool,
    pub microsoft: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanPath {
    /// Path and allow-listed query parameters, personal segments masked.
    pub path: String,
    pub utm: Utm,
    pub clicks: ClickIds,
}

const MAX_PATH: usize = 300;
const QUERY_ALLOW: &[&str] = &[
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_content",
    "utm_term",
    "ref",
];

/// A query value worth keeping: short, printable, not personal.
fn value(v: &str) -> Option<String> {
    let v = percent_encoding::percent_decode_str(v)
        .decode_utf8_lossy()
        .replace('+', " ");
    let v = v.trim().to_lowercase();
    let ok = !v.is_empty()
        && v.chars().count() <= 100
        && v.chars().all(|c| !c.is_control())
        && !looks_personal(&v);
    ok.then_some(v)
}

/// `/fr/stays/tente?utm_source=ig&email=a@b.c#x` → `/fr/stays/tente?utm_source=ig`.
/// A full URL is accepted too (only its path and query are kept).
pub fn path(raw: &str) -> Option<CleanPath> {
    let raw = raw.trim();
    let raw = match raw.find("://") {
        Some(i) => raw[i + 3..].find('/').map_or("/", |j| &raw[i + 3 + j..]),
        None => raw,
    };
    if !raw.starts_with('/') {
        return None;
    }
    let raw = raw.split('#').next().unwrap_or_default();
    let (p, q) = raw.split_once('?').unwrap_or((raw, ""));
    let segments: Vec<String> = p
        .split('/')
        .map(|seg| {
            let decoded = percent_encoding::percent_decode_str(seg).decode_utf8_lossy();
            if REFERENCE.is_match(&decoded) {
                "{ref}".to_string()
            } else if EMAIL.is_match(&decoded) || PHONE.is_match(&decoded) {
                "{redacted}".to_string()
            } else if is_token(seg) {
                "{token}".to_string()
            } else {
                seg.to_string()
            }
        })
        .collect();
    let mut out = CleanPath {
        path: segments.join("/"),
        ..Default::default()
    };
    let mut kept: Vec<(String, String)> = Vec::new();
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = k.to_ascii_lowercase();
        match k.as_str() {
            "gclid" | "gbraid" | "wbraid" => out.clicks.google = true,
            "fbclid" => out.clicks.meta = true,
            "msclkid" => out.clicks.microsoft = true,
            _ if QUERY_ALLOW.contains(&k.as_str()) => {
                if let Some(v) = value(v) {
                    match k.as_str() {
                        "utm_source" => out.utm.source = Some(v.clone()),
                        "utm_medium" => out.utm.medium = Some(v.clone()),
                        "utm_campaign" => out.utm.campaign = Some(v.clone()),
                        "utm_content" => out.utm.content = Some(v.clone()),
                        "utm_term" => out.utm.term = Some(v.clone()),
                        _ => {}
                    }
                    if !kept.iter().any(|(kk, _)| *kk == k) {
                        kept.push((k, v));
                    }
                }
            }
            _ => {}
        }
    }
    kept.sort();
    if !kept.is_empty() {
        let enc: Vec<String> = kept
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
                )
            })
            .collect();
        out.path = format!("{}?{}", out.path, enc.join("&"));
    }
    if out.path.len() > MAX_PATH {
        let mut end = MAX_PATH;
        while !out.path.is_char_boundary(end) {
            end -= 1;
        }
        out.path.truncate(end);
    }
    Some(out)
}

/// Where a visit came from: the referrer's host (lower case, without `www.`) and the first
/// segment of its path (some channels depend on it: `google.com/maps`). Nothing else of the
/// referrer is kept. `None` for the site itself or an unreadable referrer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrer {
    pub host: String,
    pub first_segment: String,
}

/// Android apps send `android-app://<package>`: the main ones are mapped to their site.
const ANDROID_APPS: &[(&str, &str)] = &[
    ("com.google.android.gm", "mail.google.com"),
    ("com.google.android.googlequicksearchbox", "google.com"),
    ("com.google.android.apps.maps", "maps.google.com"),
    ("com.instagram.android", "instagram.com"),
    ("com.facebook.katana", "facebook.com"),
    ("com.facebook.orca", "facebook.com"),
    ("com.whatsapp", "whatsapp.com"),
    ("com.zhiliaoapp.musically", "tiktok.com"),
    ("com.linkedin.android", "linkedin.com"),
    ("com.twitter.android", "x.com"),
    ("com.pinterest", "pinterest.com"),
    ("com.tripadvisor.tripadvisor", "tripadvisor.com"),
];

pub fn referrer(raw: &str, own_hosts: &[String]) -> Option<Referrer> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    let mut host = url.host_str()?.to_ascii_lowercase();
    if url.scheme() == "android-app" {
        host = ANDROID_APPS
            .iter()
            .find(|(pkg, _)| *pkg == host)
            .map_or(host, |(_, site)| (*site).to_string());
    } else if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if own_hosts
        .iter()
        .any(|h| h.strip_prefix("www.").unwrap_or(h) == host)
    {
        return None;
    }
    let first_segment = url
        .path_segments()
        .and_then(|mut s| s.next())
        .filter(|s| s.len() <= 40 && !looks_personal(s))
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(Referrer {
        host,
        first_segment,
    })
}

/// A short label (section `analytics_label`, list name, placement): letters, digits, spaces,
/// `-` and `_`, 64 characters at most, nothing personal.
pub fn label(s: &str) -> Option<String> {
    let s = s.trim();
    let ok = (1..=64).contains(&s.chars().count())
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_')
        && !looks_personal(s);
    ok.then(|| s.to_string())
}

/// Visitor-typed text (search): lower case, spaces collapsed, 64 characters at most; dropped when
/// it looks personal.
pub fn text(s: &str) -> Option<String> {
    let norm = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let norm: String = norm.chars().take(64).collect();
    let ok = !norm.is_empty() && norm.chars().all(|c| !c.is_control()) && !looks_personal(&norm);
    ok.then_some(norm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_data_is_recognised() {
        for s in [
            "ahmed.benali@gmail.com",
            "contact%40mouzoun.ma",
            "+212 6 12 34 56 78",
            "0612345678",
            "06.12.34.56.78",
            "MZ-26-000123",
            "mzs-26-000123",
            "Ayv2PJ9CK8QcJzBxB1KkZ_un3jgLVi2-iycpB4p7DqM",
            "9f86d081884c7d659a2feaa0c55ad015",
        ] {
            assert!(looks_personal(s), "{s}");
        }
        for s in [
            "tente-nomade",
            "2026-12-08",
            "bivouac des dunes",
            "0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
            "nuit-sous-les-etoiles-et-diner-berbere-traditionnel",
            "instagram",
            "summer_2027",
        ] {
            assert!(!looks_personal(s), "{s}");
        }
    }

    #[test]
    fn paths_keep_only_the_allow_list() {
        let p = path("/fr/stays/tente-nomade?utm_source=Instagram&utm_medium=social&email=a%40b.co&gclid=xyz&fbclid=1&utm_campaign=ete%202027&q=secret#top").unwrap();
        assert_eq!(
            p.path,
            "/fr/stays/tente-nomade?utm_campaign=ete%202027&utm_medium=social&utm_source=instagram"
        );
        assert_eq!(p.utm.source.as_deref(), Some("instagram"));
        assert_eq!(p.utm.campaign.as_deref(), Some("ete 2027"));
        assert!(p.clicks.google && p.clicks.meta && !p.clicks.microsoft);
        // Personal segments are masked.
        assert_eq!(
            path("/booking/MZ-26-000001?token=abc").unwrap().path,
            "/booking/{ref}"
        );
        assert_eq!(
            path("/reviews/Ayv2PJ9CK8QcJzBxB1KkZ_un3jgLVi2-iycpB4p7DqM")
                .unwrap()
                .path,
            "/reviews/{token}"
        );
        assert_eq!(
            path("/account/ahmed@gmail.com").unwrap().path,
            "/account/{redacted}"
        );
        // A personal value in an allowed parameter is dropped.
        assert_eq!(
            path("/?utm_source=ahmed@gmail.com&ref=partner")
                .unwrap()
                .path,
            "/?ref=partner"
        );
        // A full URL keeps its path; garbage is refused.
        assert_eq!(
            path("https://mouzoun.ma/en/shop?x=1").unwrap().path,
            "/en/shop"
        );
        assert!(path("javascript:alert(1)").is_none());
        assert!(path(&format!("/{}", "a".repeat(400))).unwrap().path.len() <= 300);
    }

    #[test]
    fn referrers_keep_the_domain_only() {
        let own = vec!["mouzoun.ma".to_string()];
        let r = referrer("https://www.google.fr/search?q=bivouac+merzouga", &own).unwrap();
        assert_eq!(r.host, "google.fr");
        assert_eq!(r.first_segment, "search");
        assert!(referrer("https://www.mouzoun.ma/fr", &own).is_none());
        assert!(referrer("not a url", &own).is_none());
        assert_eq!(
            referrer("android-app://com.google.android.gm/", &own)
                .unwrap()
                .host,
            "mail.google.com"
        );
        let r = referrer(
            "https://l.facebook.com/l.php?u=https%3A%2F%2Fmouzoun.ma",
            &own,
        )
        .unwrap();
        assert_eq!(r.host, "l.facebook.com");
    }

    #[test]
    fn labels_and_texts() {
        assert_eq!(label("Hero dunes").as_deref(), Some("Hero dunes"));
        assert_eq!(label("خيمة").as_deref(), Some("خيمة"));
        assert!(label("<script>").is_none());
        assert!(label(&"x".repeat(65)).is_none());
        assert_eq!(text("  Quad   SUNSET ").as_deref(), Some("quad sunset"));
        assert!(text("call me 0612345678").is_none());
    }
}
