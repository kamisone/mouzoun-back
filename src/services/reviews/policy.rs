//! The reviews policy page "Comment nous recueillons les avis" (ground rule 3, L111-7-2 and
//! D111-16 to D111-19 of the French Code de la consommation): a CMS page of type `legal`, one
//! translation per active language, installed from `legal/pages/reviews.{locale}.html` by
//! `mouzoun-cli reviews policy-page install` (and by `seed_dev`). Its numbers (delay, edit window,
//! retention...) are `{{reviews.*}}` tokens filled from the settings when the page is served, so
//! the page never disagrees with how the site works. `reviews.policy_page_id` points at it; the
//! summaries, the form and the emails link to it.

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::texts;
use crate::{
    auth::Staff,
    db::reviews::RejectionReason,
    modules::pages::{
        model::{PageText, SaveTree},
        registry::SectionRegistry,
        service::{self, PublishRequest},
    },
    services::{audit::Actor, shop::launch},
};

/// (locale, title, slug) for each language a template exists in.
pub const TEXTS: [(&str, &str, &str); 5] = [
    (
        "fr",
        "Comment nous recueillons les avis",
        "comment-nous-recueillons-les-avis",
    ),
    ("en", "How we collect reviews", "how-we-collect-reviews"),
    ("ar", "كيف نجمع الآراء", "kayfa-najmaou-alaraa"),
    (
        "es",
        "Cómo recogemos las opiniones",
        "como-recogemos-las-opiniones",
    ),
    (
        "de",
        "Wie wir Bewertungen sammeln",
        "wie-wir-bewertungen-sammeln",
    ),
];

pub fn template(locale: &str) -> Option<&'static str> {
    Some(match locale {
        "fr" => include_str!("../../../legal/pages/reviews.fr.html"),
        "en" => include_str!("../../../legal/pages/reviews.en.html"),
        "ar" => include_str!("../../../legal/pages/reviews.ar.html"),
        "es" => include_str!("../../../legal/pages/reviews.es.html"),
        "de" => include_str!("../../../legal/pages/reviews.de.html"),
        _ => return None,
    })
}

/// `{{reviews.*}}` tokens for a locale (numbers as text, the rejection reasons as a list).
pub async fn token_values(
    conn: &mut PgConnection,
    locale: &str,
) -> sqlx::Result<HashMap<String, String>> {
    let rows = sqlx::query!(
        "SELECT key, value FROM settings WHERE key = ANY($1)",
        &[
            "reviews.request.delay_hours",
            "reviews.request.reminder_days",
            "reviews.request.ttl_days",
            "reviews.edit_hours",
            "reviews.photos.max",
            "reviews.retention_years",
            "privacy.data_retention",
        ]
        .map(String::from)[..]
    )
    .fetch_all(conn)
    .await?;
    let get = |k: &str| rows.iter().find(|r| r.key == k).map(|r| r.value.clone());
    let num = |k: &str, default: i64| get(k).and_then(|v| v.as_i64()).unwrap_or(default);
    let technical = get("privacy.data_retention")
        .and_then(|v| v["reviews_technical_days"].as_i64())
        .unwrap_or(365);
    let mut out = HashMap::new();
    for (token, value) in [
        (
            "reviews.delay_hours",
            num("reviews.request.delay_hours", 20),
        ),
        (
            "reviews.reminder_days",
            num("reviews.request.reminder_days", 5),
        ),
        ("reviews.link_days", num("reviews.request.ttl_days", 60)),
        ("reviews.edit_hours", num("reviews.edit_hours", 48)),
        ("reviews.photos_max", num("reviews.photos.max", 6)),
        ("reviews.retention_years", num("reviews.retention_years", 5)),
        ("reviews.technical_days", technical),
    ] {
        out.insert(token.to_string(), value.to_string());
    }
    let items: String = RejectionReason::ALL
        .iter()
        .map(|r| {
            let label = texts::reason_label(*r, locale);
            let mut chars = label.chars();
            let label = chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default();
            format!(
                "<li>{}</li>",
                label.replace('&', "&amp;").replace('<', "&lt;")
            )
        })
        .collect();
    out.insert("reviews.reasons".into(), format!("<ul>{items}</ul>"));
    Ok(out)
}

/// What the installer did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    Created,
    Replaced,
    AlreadyInstalled,
}

/// Creates (or, with `force`, rewrites) the policy page in every active language that has a
/// template, publishes it and points `reviews.policy_page_id` at it. Idempotent.
pub async fn install(
    pool: &PgPool,
    reg: &SectionRegistry,
    staff: &Staff,
    force: bool,
) -> anyhow::Result<(Uuid, Installed)> {
    let actor = Actor::system();
    let current: Option<Uuid> = sqlx::query_scalar!(
        r#"SELECT p.id FROM settings s JOIN pages p ON p.id::text = s.value #>> '{}'
           WHERE s.key = 'reviews.policy_page_id' AND p.deleted_at IS NULL"#
    )
    .fetch_optional(pool)
    .await?;
    if let (Some(id), false) = (current, force) {
        return Ok((id, Installed::AlreadyInstalled));
    }
    let active: Vec<String> =
        sqlx::query_scalar!("SELECT code FROM locales WHERE is_active ORDER BY sort_order")
            .fetch_all(pool)
            .await?;
    let texts: Vec<&(&str, &str, &str)> = TEXTS
        .iter()
        .filter(|(l, _, _)| active.iter().any(|a| a == l))
        .collect();
    let bodies: BTreeMap<String, Value> = texts
        .iter()
        .map(|(l, _, _)| {
            (
                l.to_string(),
                json!({ "body": template(l).unwrap_or_default() }),
            )
        })
        .collect();
    let (page, outcome) = match current {
        Some(id) => (id, Installed::Replaced),
        None => {
            let existing: Option<Uuid> = sqlx::query_scalar!(
                "SELECT p.id FROM pages p JOIN page_translations t ON t.page_id = p.id
                 WHERE p.deleted_at IS NULL AND t.locale = 'fr' AND t.slug = $1",
                TEXTS[0].2
            )
            .fetch_optional(pool)
            .await?;
            match existing {
                Some(id) => (id, Installed::Replaced),
                None => {
                    let translations = texts
                        .iter()
                        .map(|(l, title, slug)| {
                            (
                                l.to_string(),
                                PageText {
                                    title: (*title).into(),
                                    slug: (*slug).into(),
                                    excerpt: None,
                                    seo_title: None,
                                    seo_description: None,
                                    og_media_id: None,
                                    noindex: false,
                                },
                            )
                        })
                        .collect();
                    let id = service::create_page(
                        pool,
                        staff,
                        &actor,
                        service::NewPage {
                            page_type: "legal".into(),
                            translations,
                        },
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("create the reviews policy page: {e:?}"))?;
                    (id, Installed::Created)
                }
            }
        }
    };
    let mut conn = pool.acquire().await?;
    let version = service::builder_tree(&mut conn, page)
        .await
        .map_err(|e| anyhow::anyhow!("reviews policy page: {e:?}"))?
        .draft_version;
    drop(conn);
    service::save_tree(
        pool,
        reg,
        staff,
        &actor,
        page,
        version,
        SaveTree {
            blocks: vec![launch::rich_text(bodies)],
            translations: None,
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("save the reviews policy page: {e:?}"))?;
    service::publish(
        pool,
        reg,
        &actor,
        Some(staff.id),
        page,
        Utc::now(),
        PublishRequest {
            publish_at: None,
            note: Some("Mouzoun reviews policy template".into()),
            locales: None,
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("publish the reviews policy page: {e:?}"))?;
    sqlx::query!(
        "UPDATE settings SET value = to_jsonb($1::text), updated_at = now() WHERE key = 'reviews.policy_page_id'",
        page.to_string()
    )
    .execute(pool)
    .await?;
    Ok((page, outcome))
}
