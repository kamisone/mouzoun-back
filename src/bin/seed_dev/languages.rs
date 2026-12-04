//! Spanish and German demo state (back/docs/i18n/README.md, `seed_dev languages`):
//!
//! - es: public; the home page, two activities, one stay and the site texts complete and
//!   published; one activity complete but not published; one package incomplete (itinerary step
//!   title and short description missing); the "À propos" page published, its French changed
//!   afterwards ("fr modifié");
//! - de: active, not public; one activity complete and published in German (visible through a
//!   preview link only), one active preview link (printed once);
//! - emails: every customer email in Spanish (seed text, the booking confirmation with a Spanish
//!   subject); none in German, so its launch checklist lists them.
//!
//! Demo text only: every value is marked `[seed]` and is a generic placeholder in the language
//! (never the French text), so the strict rules see it as complete. Never for production.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, bail};
use chrono::Utc;
use mouzoun_api::{
    auth::Staff,
    modules::{
        i18n::preview,
        pages::{
            model::PageText,
            registry::SectionRegistry,
            service::{self, PublishRequest},
        },
    },
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Placeholder words per language.
struct Words {
    text: &'static str,
    item: &'static str,
    photo: &'static str,
}

fn words(locale: &str) -> Words {
    match locale {
        "de" => Words {
            text: "[seed] Beispieltext auf Deutsch.",
            item: "[seed] Eintrag",
            photo: "[seed] Foto von Mouzoun",
        },
        _ => Words {
            text: "[seed] Texto de ejemplo en español.",
            item: "[seed] Elemento",
            photo: "[seed] Foto de Mouzoun",
        },
    }
}

/// The same structure as `fr` with every non-empty text replaced by a placeholder of `locale`
/// (HTML kept as HTML, lists with as many entries).
fn placeholder(fr: &Value, locale: &str) -> Value {
    let w = words(locale);
    match fr {
        Value::String(s) if s.trim().is_empty() => json!(""),
        Value::String(s) if s.trim_start().starts_with('<') => json!(format!("<p>{}</p>", w.text)),
        Value::String(_) => json!(w.text),
        Value::Array(a) => Value::Array(
            a.iter()
                .enumerate()
                .map(|(i, v)| match v {
                    Value::String(_) => json!(format!("{} {}", w.item, i + 1)),
                    other => placeholder(other, locale),
                })
                .collect(),
        ),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), placeholder(v, locale)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn opt_text(fr: Option<&str>, locale: &str, html: bool) -> Option<String> {
    let w = words(locale);
    fr.filter(|s| !s.trim().is_empty()).map(|_| {
        if html {
            format!("<p>{}</p>", w.text)
        } else {
            w.text.to_string()
        }
    })
}

fn list(fr: &[String], locale: &str) -> Vec<String> {
    let w = words(locale);
    (1..=fr.iter().filter(|s| !s.trim().is_empty()).count())
        .map(|i| format!("{} {i}", w.item))
        .collect()
}

/// A product's translation in `locale` filled like the French one (`complete`), or only its
/// name and slug (`complete = false`: short description and itinerary left out).
async fn translate_product(
    pool: &PgPool,
    sku: &str,
    locale: &str,
    name: &str,
    slug: &str,
    complete: bool,
) -> anyhow::Result<Uuid> {
    let fr = sqlx::query!(
        r#"SELECT p.id, t.subtitle, t.description, t.highlights, t.included, t.not_included, t.what_to_bring,
                  t.requirements, t.important_info
           FROM products p JOIN product_translations t ON t.product_id = p.id AND t.locale = 'fr'
           WHERE p.sku = $1"#,
        sku
    )
    .fetch_one(pool)
    .await
    .with_context(|| format!("product {sku}"))?;
    let w = words(locale);
    let short = complete.then(|| format!("[seed] {name}: {}", w.text));
    sqlx::query!(
        "INSERT INTO product_translations (product_id, locale, name, slug, subtitle, short_description, description,
                                           highlights, included, not_included, what_to_bring, requirements, important_info,
                                           seo_title, seo_description)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (product_id, locale) DO NOTHING",
        fr.id,
        locale,
        format!("{name} [seed]"),
        slug,
        if complete { opt_text(fr.subtitle.as_deref(), locale, false) } else { None },
        short,
        if complete { opt_text(fr.description.as_deref(), locale, true) } else { None },
        &if complete { list(&fr.highlights, locale) } else { vec![] },
        &if complete { list(&fr.included, locale) } else { vec![] },
        &if complete { list(&fr.not_included, locale) } else { vec![] },
        &if complete { list(&fr.what_to_bring, locale) } else { vec![] },
        if complete { opt_text(fr.requirements.as_deref(), locale, false) } else { None },
        if complete { opt_text(fr.important_info.as_deref(), locale, false) } else { None },
        complete.then(|| format!("{name} · Mouzoun")),
        short.clone(),
    )
    .execute(pool)
    .await?;
    if complete {
        // Itinerary steps and published FAQs shown on the product page.
        sqlx::query!(
            "INSERT INTO itinerary_step_translations (itinerary_step_id, locale, title, description)
             SELECT s.id, $2, $3, CASE WHEN btrim(COALESCE(t.description, '')) <> '' THEN $4 END
             FROM itinerary_steps s JOIN itinerary_step_translations t ON t.itinerary_step_id = s.id AND t.locale = 'fr'
             WHERE s.product_id = $1 ON CONFLICT DO NOTHING",
            fr.id,
            locale,
            w.item,
            w.text
        )
        .execute(pool)
        .await?;
        sqlx::query!(
            "INSERT INTO faq_translations (faq_id, locale, question, answer)
             SELECT f.id, $2, $3 || ' ?', $4 FROM faqs f WHERE f.product_id = $1 AND f.is_published ON CONFLICT DO NOTHING",
            fr.id,
            locale,
            w.item,
            w.text
        )
        .execute(pool)
        .await?;
    }
    Ok(fr.id)
}

async fn publish_product(pool: &PgPool, id: Uuid, locale: &str) -> anyhow::Result<()> {
    sqlx::query!(
        "UPDATE product_translations SET published_at = now(), reviewed_at = now() WHERE product_id = $1 AND locale = $2",
        id,
        locale
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Page-builder content (every section, shared ones included, and their items) and media alt
/// texts in `locale`, from the French structure.
async fn translate_blocks_and_media(pool: &PgPool, locale: &str) -> anyhow::Result<()> {
    for r in sqlx::query!(
        "SELECT content_block_id, content FROM content_block_translations WHERE locale = 'fr'"
    )
    .fetch_all(pool)
    .await?
    {
        sqlx::query!(
            "INSERT INTO content_block_translations (content_block_id, locale, content) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            r.content_block_id,
            locale,
            placeholder(&r.content, locale)
        )
        .execute(pool)
        .await?;
    }
    for r in sqlx::query!(
        "SELECT item_id, content FROM content_block_item_translations WHERE locale = 'fr'"
    )
    .fetch_all(pool)
    .await?
    {
        sqlx::query!(
            "INSERT INTO content_block_item_translations (item_id, locale, content) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            r.item_id,
            locale,
            placeholder(&r.content, locale)
        )
        .execute(pool)
        .await?;
    }
    sqlx::query!(
        "INSERT INTO media_asset_translations (media_asset_id, locale, alt_text)
         SELECT media_asset_id, $1, $2 FROM media_asset_translations
         WHERE locale = 'fr' AND btrim(COALESCE(alt_text, '')) <> '' ON CONFLICT DO NOTHING",
        locale,
        words(locale).photo
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Shared data shown to guests (rates, policies, seasons, taxes, amenities, tags, categories).
async fn translate_shared(pool: &PgPool, locale: &str) -> anyhow::Result<()> {
    for (table, fk) in [
        ("rate_plan_translations", "rate_plan_id"),
        ("cancellation_policy_translations", "cancellation_policy_id"),
        ("season_translations", "season_id"),
        ("tax_translations", "tax_id"),
        ("amenity_translations", "amenity_id"),
    ] {
        sqlx::query(&format!(
            "INSERT INTO {table} ({fk}, locale, name) SELECT {fk}, $1, '[seed] ' || name FROM {table} WHERE locale = 'fr'
             ON CONFLICT DO NOTHING"
        ))
        .bind(locale)
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "INSERT INTO tag_translations (tag_id, locale, name, slug) SELECT tag_id, $1, '[seed] ' || name, slug FROM tag_translations
         WHERE locale = 'fr' ON CONFLICT DO NOTHING",
    )
    .bind(locale)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO category_translations (category_id, locale, name, slug, description, published_at, reviewed_at)
         SELECT t.category_id, $1, '[seed] ' || t.name, t.slug || '-' || $1,
                CASE WHEN btrim(COALESCE(t.description, '')) <> '' THEN '<p>' || $2 || '</p>' END, now(), now()
         FROM category_translations t JOIN categories c ON c.id = t.category_id
         WHERE t.locale = 'fr' AND c.scope = 'product' ON CONFLICT DO NOTHING",
    )
    .bind(locale)
    .bind(words(locale).text)
    .execute(pool)
    .await?;
    // Texts of the site (settings).
    sqlx::query(
        "UPDATE settings SET value = value || jsonb_build_object($1::text, $2::text)
         WHERE value_type = 'localized_text' AND btrim(COALESCE(value->>'fr', '')) <> '' AND btrim(COALESCE(value->>$1, '')) = ''",
    )
    .bind(locale)
    .bind(words(locale).text)
    .execute(pool)
    .await?;
    Ok(())
}

async fn publish_page(
    pool: &PgPool,
    reg: &SectionRegistry,
    staff: &Staff,
    page: Uuid,
    title: &str,
    slug: &str,
    locale: &str,
) -> anyhow::Result<()> {
    let mut conn = pool.acquire().await?;
    let tree = service::builder_tree(&mut conn, page).await?;
    drop(conn);
    let translations: BTreeMap<String, PageText> = BTreeMap::from([(
        locale.to_string(),
        PageText {
            title: title.into(),
            slug: slug.into(),
            excerpt: None,
            seo_title: Some(format!("{title} · Mouzoun")),
            seo_description: Some(words(locale).text.into()),
            og_media_id: None,
            noindex: false,
        },
    )]);
    service::save_tree(
        pool,
        reg,
        staff,
        &staff.actor(),
        page,
        tree.draft_version,
        mouzoun_api::modules::pages::model::SaveTree {
            blocks: tree.blocks,
            translations: Some(translations),
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("page {page}: {e:?}"))?;
    service::publish(
        pool,
        reg,
        &staff.actor(),
        Some(staff.id),
        page,
        Utc::now(),
        PublishRequest {
            publish_at: None,
            note: Some("[seed] es".into()),
            locales: Some(vec![locale.into()]),
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("publish {page} in {locale}: {e:?}"))?;
    Ok(())
}

/// Seeds the es/de demo state; returns the German preview link's token (shown once).
pub async fn seed(pool: &PgPool, admin_email: &str) -> anyhow::Result<String> {
    let launched: bool = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM locales WHERE code = 'es' AND launched_at IS NOT NULL) AS "x!""#)
        .fetch_one(pool)
        .await?;
    if launched {
        bail!("Spanish was already launched: languages demo already present");
    }
    let reg = SectionRegistry::load();
    let admin = sqlx::query_scalar!("SELECT id FROM users WHERE email = $1", admin_email)
        .fetch_one(pool)
        .await?;
    let permissions: HashSet<String> = sqlx::query_scalar!("SELECT code FROM permissions")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let staff = Staff {
        id: admin,
        permissions,
    };

    sqlx::query!("UPDATE locales SET is_active = true WHERE code IN ('es', 'de')")
        .execute(pool)
        .await?;

    // ---- es ---------------------------------------------------------------------------------------
    translate_shared(pool, "es").await?;
    translate_blocks_and_media(pool, "es").await?;
    for (sku, name, slug) in [
        (
            "CAMEL-SUNSET",
            "Paseo en dromedario al atardecer",
            "paseo-dromedario-atardecer",
        ),
        ("QUAD-1H", "Quad 1 h", "quad-1h-es"),
        ("NOMAD-TENT", "Jaima nómada", "jaima-nomada"),
    ] {
        let id = translate_product(pool, sku, "es", name, slug, true).await?;
        publish_product(pool, id, "es").await?;
    }
    // Complete, waiting for its publication; incomplete.
    translate_product(
        pool,
        "VILLAGE-VISIT",
        "es",
        "Visita al pueblo de M'ssici",
        "visita-pueblo-mssici",
        true,
    )
    .await?;
    translate_product(
        pool,
        "DESERT-WEEKEND",
        "es",
        "Fin de semana en el desierto",
        "fin-de-semana-desierto",
        false,
    )
    .await?;
    // Extras offered in the funnel: complete and published.
    for r in sqlx::query!(
        r#"SELECT p.sku AS "sku!", t.name FROM products p JOIN product_translations t ON t.product_id = p.id AND t.locale = 'fr'
           WHERE p.kind = 'extra' AND p.status = 'published' AND p.sku IS NOT NULL"#
    )
    .fetch_all(pool)
    .await?
    {
        let slug = format!("extra-{}", r.sku.to_lowercase());
        let id = translate_product(pool, &r.sku, "es", &format!("Extra: {}", r.sku), &slug, true).await?;
        publish_product(pool, id, "es").await?;
    }
    let home = sqlx::query_scalar!(
        "SELECT id FROM pages WHERE page_type = 'home' AND deleted_at IS NULL LIMIT 1"
    )
    .fetch_one(pool)
    .await?;
    publish_page(pool, &reg, &staff, home, "Inicio", "inicio", "es").await?;
    let about = sqlx::query_scalar!(
        "SELECT p.id FROM pages p JOIN page_translations t ON t.page_id = p.id AND t.locale = 'fr'
         WHERE p.page_type = 'page' AND p.deleted_at IS NULL ORDER BY p.created_at LIMIT 1"
    )
    .fetch_optional(pool)
    .await?;
    if let Some(about) = about {
        publish_page(
            pool,
            &reg,
            &staff,
            about,
            "Sobre nosotros",
            "sobre-nosotros",
            "es",
        )
        .await?;
        // The French text changes after the Spanish publication: "fr modifié depuis la publication".
        sqlx::query!(
            "UPDATE page_translations SET reviewed_at = now() - interval '1 day' WHERE page_id = $1 AND locale = 'es'",
            about
        )
        .execute(pool)
        .await?;
        sqlx::query!(
            "UPDATE page_translations SET excerpt = COALESCE(excerpt, '') || ' [seed: modifié après la publication en espagnol]'
             WHERE page_id = $1 AND locale = 'fr'",
            about
        )
        .execute(pool)
        .await?;
    }
    // Customer emails in Spanish: seed text around the French layout's variables, so the Spanish
    // launch checklist passes (the owner rewrites them in Admin › E-mails). None in German.
    sqlx::query!(
        "INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
         SELECT t.email_template_id, 'es',
                CASE e.code WHEN 'booking_confirmation' THEN '[seed] Tu estancia está confirmada' ELSE '[seed] ' || t.subject END,
                '<p>[seed] Plantilla de ejemplo, por traducir por el propietario.</p>' || t.body_html, ''
         FROM email_template_translations t JOIN email_templates e ON e.id = t.email_template_id
         WHERE t.locale = 'fr' AND e.code NOT LIKE 'staff\\_%'
         ON CONFLICT DO NOTHING"
    )
    .execute(pool)
    .await?;
    sqlx::query!("UPDATE locales SET is_public = true, launched_at = now(), launched_by = $1 WHERE code = 'es'", admin)
        .execute(pool)
        .await?;

    // ---- de: one activity published in German, seen through a preview link only --------------
    let farm = translate_product(
        pool,
        "FARM-VISIT",
        "de",
        "Besuch auf dem Bauernhof",
        "besuch-bauernhof",
        true,
    )
    .await?;
    sqlx::query!(
        "INSERT INTO media_asset_translations (media_asset_id, locale, alt_text)
         SELECT media_asset_id, 'de', $1 FROM media_asset_translations
         WHERE locale = 'fr' AND btrim(COALESCE(alt_text, '')) <> '' ON CONFLICT DO NOTHING",
        words("de").photo
    )
    .execute(pool)
    .await?;
    publish_product(pool, farm, "de").await?;
    let (_, token, _) = preview::create(
        pool,
        "de",
        Some("[seed] Relecture de l'allemand"),
        Some(14),
        admin,
    )
    .await
    .map_err(|e| anyhow::anyhow!("preview link: {e:?}"))?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_keep_the_structure_never_the_french() {
        let fr = json!({ "title": "Le désert", "body": "<p>Texte</p>", "items": ["un", "deux"], "empty": "", "n": 3 });
        let es = placeholder(&fr, "es");
        assert_eq!(es["title"], "[seed] Texto de ejemplo en español.");
        assert_eq!(es["body"], "<p>[seed] Texto de ejemplo en español.</p>");
        assert_eq!(
            es["items"],
            json!(["[seed] Elemento 1", "[seed] Elemento 2"])
        );
        assert_eq!(es["empty"], "");
        assert_eq!(es["n"], 3);
    }
}
