//! Channel grouping, computed when an event is collected: UTM parameters and ad click ids first,
//! then the referrer against the editable rules (`analytics.channel_rules`, first match wins).

use serde::{Deserialize, Serialize};

use super::clean::{ClickIds, Referrer, Utm};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Direct,
    OrganicSearch,
    PaidSearch,
    Social,
    PaidSocial,
    Email,
    Referral,
    Ota,
    Maps,
    Qr,
    Other,
}

impl Channel {
    pub const ALL: &'static [Channel] = &[
        Self::Direct,
        Self::OrganicSearch,
        Self::PaidSearch,
        Self::Social,
        Self::PaidSocial,
        Self::Email,
        Self::Referral,
        Self::Ota,
        Self::Maps,
        Self::Qr,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::OrganicSearch => "organic_search",
            Self::PaidSearch => "paid_search",
            Self::Social => "social",
            Self::PaidSocial => "paid_social",
            Self::Email => "email",
            Self::Referral => "referral",
            Self::Ota => "ota",
            Self::Maps => "maps",
            Self::Qr => "qr",
            Self::Other => "other",
        }
    }
}

/// `{"match": "google.*", "path": "/maps", "channel": "maps"}`: the referrer's host is the
/// domain or one of its sub-domains (`*` = any extension: `google.fr`, `google.co.ma`), and its
/// path starts with `path` when given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(rename = "match")]
    pub pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub channel: Channel,
}

/// The rules shipped with the site (the setting's seed; used when the setting is unreadable).
pub const DEFAULT_RULES_JSON: &str = include_str!("../../../analytics/channel_rules.json");

pub fn default_rules() -> Vec<Rule> {
    serde_json::from_str(DEFAULT_RULES_JSON).expect("analytics/channel_rules.json is valid")
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let under = |h: &str, base: &str| h == base || h.ends_with(&format!(".{base}"));
    match pattern.strip_suffix(".*") {
        None => under(host, pattern),
        Some(base) => {
            // Strip a one- or two-label extension (`fr`, `com`, `co.ma`, `com.au`).
            let labels: Vec<&str> = host.split('.').collect();
            (1..=2).any(|n| {
                labels.len() > n
                    && (n == 1 || labels[labels.len() - 2].len() <= 3)
                    && under(&labels[..labels.len() - n].join("."), base)
            })
        }
    }
}

fn medium_is(utm: &Utm, list: &[&str]) -> bool {
    utm.medium.as_deref().is_some_and(|m| list.contains(&m))
}

const SOCIAL_SOURCES: &[&str] = &[
    "facebook",
    "fb",
    "instagram",
    "ig",
    "tiktok",
    "youtube",
    "pinterest",
    "twitter",
    "x",
    "linkedin",
    "snapchat",
    "meta",
    "whatsapp",
];
const SEARCH_SOURCES: &[&str] = &[
    "google",
    "bing",
    "duckduckgo",
    "yandex",
    "ecosia",
    "qwant",
    "yahoo",
    "baidu",
];

pub fn classify(
    rules: &[Rule],
    referrer: Option<&Referrer>,
    utm: &Utm,
    clicks: ClickIds,
) -> Channel {
    let source = utm.source.as_deref().unwrap_or_default();
    let social_source = SOCIAL_SOURCES.contains(&source);
    let paid = medium_is(
        utm,
        &[
            "cpc",
            "ppc",
            "paid",
            "paidsearch",
            "paid_search",
            "cpm",
            "ads",
        ],
    );
    if medium_is(utm, &["qr", "qrcode", "qr_code", "flyer"]) {
        return Channel::Qr;
    }
    if medium_is(
        utm,
        &["paid_social", "paidsocial", "social_paid", "social-paid"],
    ) || (paid && social_source)
        || (clicks.meta && paid)
    {
        return Channel::PaidSocial;
    }
    if paid || clicks.google || clicks.microsoft {
        return Channel::PaidSearch;
    }
    if medium_is(utm, &["email", "e-mail", "e_mail", "newsletter", "mail"]) {
        return Channel::Email;
    }
    if medium_is(
        utm,
        &[
            "social",
            "social-network",
            "social_network",
            "sm",
            "social-media",
        ],
    ) {
        return Channel::Social;
    }
    if medium_is(utm, &["organic"]) {
        return Channel::OrganicSearch;
    }
    if let Some(r) = referrer {
        let path = format!("/{}", r.first_segment);
        if let Some(rule) = rules.iter().find(|rule| {
            host_matches(&r.host, &rule.pattern)
                && rule.path.as_deref().is_none_or(|p| path.starts_with(p))
        }) {
            return rule.channel;
        }
    }
    if !utm.is_empty() {
        if social_source {
            return Channel::Social;
        }
        if SEARCH_SOURCES.contains(&source) {
            return Channel::OrganicSearch;
        }
        if medium_is(utm, &["referral", "partner", "affiliate"]) {
            return Channel::Referral;
        }
        return Channel::Other;
    }
    if referrer.is_some() {
        return Channel::Referral;
    }
    Channel::Direct
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utm(source: &str, medium: &str) -> Utm {
        let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
        Utm {
            source: some(source),
            medium: some(medium),
            campaign: None,
            content: None,
            term: None,
        }
    }

    #[test]
    fn channels() {
        let rules = default_rules();
        let own = vec!["mouzoun.ma".to_string()];
        let none = ClickIds::default();
        let gclid = ClickIds {
            google: true,
            ..Default::default()
        };
        let fbclid = ClickIds {
            meta: true,
            ..Default::default()
        };
        // (referrer, utm_source, utm_medium, click ids, expected)
        let cases: Vec<(&str, &str, &str, ClickIds, Channel)> = vec![
            ("", "", "", none, Channel::Direct),
            ("https://www.mouzoun.ma/fr", "", "", none, Channel::Direct),
            (
                "https://www.google.com/",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            (
                "https://www.google.fr/search?q=x",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            (
                "https://www.google.co.ma/",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            (
                "https://www.bing.com/search",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            (
                "https://duckduckgo.com/",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            ("https://yandex.ru/", "", "", none, Channel::OrganicSearch),
            (
                "https://www.ecosia.org/",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            (
                "https://www.qwant.com/",
                "",
                "",
                none,
                Channel::OrganicSearch,
            ),
            (
                "https://www.google.com/maps/place/x",
                "",
                "",
                none,
                Channel::Maps,
            ),
            ("https://maps.google.com/", "", "", none, Channel::Maps),
            ("https://maps.app.goo.gl/abc", "", "", none, Channel::Maps),
            ("https://maps.apple.com/?q=x", "", "", none, Channel::Maps),
            (
                "android-app://com.google.android.apps.maps",
                "",
                "",
                none,
                Channel::Maps,
            ),
            (
                "https://www.google.com/travel/hotels",
                "",
                "",
                none,
                Channel::Ota,
            ),
            (
                "https://www.tripadvisor.fr/Hotel_Review",
                "",
                "",
                none,
                Channel::Ota,
            ),
            ("https://www.tripadvisor.co.uk/", "", "", none, Channel::Ota),
            (
                "https://www.getyourguide.com/merzouga",
                "",
                "",
                none,
                Channel::Ota,
            ),
            (
                "https://www.booking.com/hotel/ma/x",
                "",
                "",
                none,
                Channel::Ota,
            ),
            ("https://www.airbnb.fr/rooms/1", "", "", none, Channel::Ota),
            ("https://www.viator.com/", "", "", none, Channel::Ota),
            ("https://www.routard.com/guide", "", "", none, Channel::Ota),
            (
                "https://l.facebook.com/l.php",
                "",
                "",
                none,
                Channel::Social,
            ),
            ("https://l.instagram.com/", "", "", none, Channel::Social),
            (
                "android-app://com.instagram.android",
                "",
                "",
                none,
                Channel::Social,
            ),
            ("https://www.tiktok.com/", "", "", none, Channel::Social),
            ("https://t.co/abc", "", "", none, Channel::Social),
            (
                "https://www.youtube.com/watch",
                "",
                "",
                none,
                Channel::Social,
            ),
            (
                "https://mail.google.com/mail/u/0",
                "",
                "",
                none,
                Channel::Email,
            ),
            (
                "android-app://com.google.android.gm",
                "",
                "",
                none,
                Channel::Email,
            ),
            (
                "https://outlook.live.com/mail",
                "",
                "",
                none,
                Channel::Email,
            ),
            (
                "https://some-blog.example/article",
                "",
                "",
                none,
                Channel::Referral,
            ),
            ("", "flyer", "qr", none, Channel::Qr),
            ("", "flyer", "qrcode", none, Channel::Qr),
            ("", "newsletter", "email", none, Channel::Email),
            ("", "instagram", "social", none, Channel::Social),
            ("", "instagram", "", none, Channel::Social),
            ("", "google", "cpc", none, Channel::PaidSearch),
            (
                "https://www.google.com/",
                "",
                "",
                gclid,
                Channel::PaidSearch,
            ),
            ("", "facebook", "cpc", none, Channel::PaidSocial),
            ("", "meta", "paid_social", none, Channel::PaidSocial),
            ("https://l.facebook.com/", "", "", fbclid, Channel::Social),
            ("", "partner-riad", "referral", none, Channel::Referral),
            ("", "salon-2027", "print", none, Channel::Other),
            ("", "google", "organic", none, Channel::OrganicSearch),
        ];
        assert!(cases.len() >= 30);
        for (r, source, medium, clicks, want) in cases {
            let referrer = super::super::clean::referrer(r, &own);
            let got = classify(&rules, referrer.as_ref(), &utm(source, medium), clicks);
            assert_eq!(got, want, "referrer {r:?}, utm {source}/{medium}");
        }
    }

    #[test]
    fn host_patterns() {
        assert!(host_matches("google.fr", "google.*"));
        assert!(host_matches("news.google.co.ma", "google.*"));
        assert!(!host_matches("google.fr", "google.com"));
        assert!(!host_matches("notgoogle.fr", "google.*"));
        assert!(host_matches("l.facebook.com", "facebook.com"));
        assert!(!host_matches("facebook.com.evil.io", "facebook.com"));
    }
}
