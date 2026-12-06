//! Variables of the review emails, built the same way for real sends and admin previews.

use chrono::NaiveDate;
use serde_json::{Value, json};

use super::{links, texts};

/// What a request or reminder email needs.
pub struct RequestFacts<'a> {
    pub site_url: &'a str,
    pub api_public_url: &'a str,
    pub locale: &'a str,
    pub default_locale: &'a str,
    pub token: &'a str,
    pub first_name: &'a str,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    /// "Comment nous recueillons les avis" (CMS page, else the public reviews page).
    pub policy_url: &'a str,
}

/// `{guest, review}` of `review_request` / `review_reminder`, and the one-click unsubscribe URL
/// for the `List-Unsubscribe` header.
pub fn request(f: &RequestFacts<'_>) -> (Value, String) {
    let t = texts::email_texts(f.locale);
    let stars: Vec<Value> = (1..=5u8)
        .map(|n| {
            json!({
                "rating": n,
                "url": links::form_with_rating(f.site_url, f.locale, f.default_locale, f.token, n),
                "label": texts::star_label(n, f.locale),
            })
        })
        .collect();
    let vars = json!({
        "guest": { "first_name": f.first_name },
        "review": {
            "form_url": links::form(f.site_url, f.locale, f.default_locale, f.token),
            "stars": stars,
            "stars_hint": t.stars_hint,
            "experience_label": texts::experience_label(f.from, f.to, f.locale),
            "unsubscribe_url": links::unsubscribe_page(f.site_url, f.locale, f.default_locale, f.token),
            "policy_url": f.policy_url,
            "footer_note": t.footer_note,
            "policy_label": t.policy_label,
            "unsubscribe_label": t.unsubscribe_label,
        },
    });
    (vars, links::unsubscribe_api(f.api_public_url, f.token))
}

/// The Google card fields (`review_google.html`): identical for every reviewer.
pub fn google_card(google_url: Option<&str>, locale: &str) -> Value {
    let t = texts::email_texts(locale);
    json!({
        "google_url": google_url,
        "google_title": t.google_title,
        "google_text": t.google_text,
        "google_button": t.google_button,
    })
}

/// Sample variables of the review templates (admin preview, test sends).
pub fn sample(code: &str, locale: &str, site_url: &str) -> Option<Value> {
    let policy = links::reviews_page(site_url, locale, "fr");
    let first_name = "Camille";
    let from = NaiveDate::from_ymd_opt(2027, 3, 12);
    let to = NaiveDate::from_ymd_opt(2027, 3, 14);
    let review_url = format!("{policy}#review-sample");
    let google = google_card(
        Some("https://search.google.com/local/writereview?placeid=SAMPLE"),
        locale,
    );
    let mut review = match code {
        "review_request" | "review_reminder" => {
            let (vars, _) = request(&RequestFacts {
                site_url,
                api_public_url: site_url,
                locale,
                default_locale: "fr",
                token: "sample-token",
                first_name,
                from,
                to,
                policy_url: &policy,
            });
            return Some(vars);
        }
        "review_published" => json!({ "url": review_url }),
        "review_rejected" => json!({
            "reason_label": texts::reason_label(crate::db::reviews::RejectionReason::PersonalData, locale),
            "note": match locale {
                "fr" => "Votre avis mentionne le numéro de téléphone de notre guide. Pouvez-vous le retirer ? Le lien ci-dessous permet de modifier votre avis.",
                _ => "Your review mentions our guide's phone number. Could you remove it? The link below lets you edit your review.",
            },
            "edit_url": links::form(site_url, locale, "fr", "sample-token"),
            "policy_url": policy,
        }),
        "review_reply" => json!({
            "url": review_url,
            "reply": match locale {
                "fr" => "Merci Camille pour ce bel avis ! Nous transmettons vos compliments à Brahim pour la balade en quad.",
                _ => "Thank you Camille for this lovely review! We will pass your compliments on to Brahim for the quad ride.",
            },
        }),
        "review_new_staff" => {
            return Some(json!({
                "reviews": {
                    "count": 2,
                    "items": [
                        { "rating": 5, "subject": "Camp", "display_name": "Camille D.", "excerpt": "Nuit inoubliable sous les étoiles, accueil chaleureux…" },
                        { "rating": 2, "subject": "Balade en quad", "display_name": "Exemple B.", "excerpt": "Le départ a eu une heure de retard…" },
                    ],
                },
                "admin_url": format!("{site_url}/admin/reviews"),
            }));
        }
        _ => return None,
    };
    if let (Some(r), Some(g)) = (review.as_object_mut(), google.as_object()) {
        r.extend(g.clone());
    }
    Some(json!({ "guest": { "first_name": first_name }, "review": review }))
}
