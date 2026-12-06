//! URLs of the review flow. The token is the only credential of the form: it appears in these
//! links (emails) and nowhere else (the database keeps its SHA-256).

use crate::modules::seo::routes::segment;

/// `""` for the default language, `/en`, `/ar`... otherwise (Nuxt `prefix_except_default`).
pub fn prefix(locale: &str, default_locale: &str) -> String {
    if locale == default_locale {
        String::new()
    } else {
        format!("/{locale}")
    }
}

fn base(site: &str) -> &str {
    site.trim_end_matches('/')
}

/// Percent-encodes a path segment (the Arabic `تقييم`): some email clients break raw non-ASCII
/// links.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The public reviews page (`/avis`, `/en/reviews`...).
pub fn reviews_page(site: &str, locale: &str, default_locale: &str) -> String {
    format!(
        "{}{}/{}",
        base(site),
        prefix(locale, default_locale),
        encode(segment("reviews", locale))
    )
}

/// The review form of a request.
pub fn form(site: &str, locale: &str, default_locale: &str, token: &str) -> String {
    format!("{}/{token}", reviews_page(site, locale, default_locale))
}

/// The review form with `rating` (1..=5) already selected (the stars of the email).
pub fn form_with_rating(
    site: &str,
    locale: &str,
    default_locale: &str,
    token: &str,
    rating: u8,
) -> String {
    format!(
        "{}?rating={rating}",
        form(site, locale, default_locale, token)
    )
}

/// The unsubscribe page of the site (shown in the email footer): confirms before acting.
pub fn unsubscribe_page(site: &str, locale: &str, default_locale: &str, token: &str) -> String {
    format!("{}/unsubscribe", form(site, locale, default_locale, token))
}

/// RFC 8058 one-click target (`List-Unsubscribe`, POST by the mailbox provider).
pub fn unsubscribe_api(api_public_url: &str, token: &str) -> String {
    format!(
        "{}/v1/public/reviews/unsubscribe/{token}",
        base(api_public_url)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_follow_the_locale_strategy() {
        assert_eq!(
            form("https://m.ma/", "fr", "fr", "t0k"),
            "https://m.ma/avis/t0k"
        );
        assert_eq!(
            form("https://m.ma", "en", "fr", "t0k"),
            "https://m.ma/en/reviews/t0k"
        );
        assert_eq!(
            form_with_rating("https://m.ma", "de", "fr", "t", 4),
            "https://m.ma/de/bewertungen/t?rating=4"
        );
        assert_eq!(
            form("https://m.ma", "ar", "fr", "t"),
            "https://m.ma/ar/%D8%AA%D9%82%D9%8A%D9%8A%D9%85/t"
        );
        assert_eq!(
            unsubscribe_api("https://m.ma/api/", "t"),
            "https://m.ma/api/v1/public/reviews/unsubscribe/t"
        );
    }
}
