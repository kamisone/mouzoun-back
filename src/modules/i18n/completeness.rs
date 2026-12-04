//! Is a piece of content complete in a language? The single rule behind per-locale publication
//! (back/docs/i18n/README.md): the editors' tab markers, the publish actions, the save guard, the
//! Traductions screen and the language launch checklist all call [`completeness`].
//!
//! A field is required in a locale when it is always required (name, slug, short description,
//! title…) or when the default locale fills it (a description, a non-empty list, a step's text):
//! a translated page never shows a block in another language, so every block shown in French
//! must exist in the translation. Owned children shown on the public page count too: itinerary
//! steps, the product's published FAQs, alt texts of the cover and gallery, the shop texts and
//! the product's own options, the page builder's sections and items (unless hidden in that
//! locale). Shared data (rate plans, policies, guest categories, amenities…) is checked once per
//! locale by the launch checklist, not per entity.
//!
//! SEO title and description are warnings only: the page falls back to the name and short
//! description of the same locale.

use axum::http::StatusCode;
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{
    error::{AppError, AppResult},
    modules::pages::{model::Snapshot, registry::SectionRegistry, service, validate},
};

/// Content types with per-locale publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityType {
    /// Stays, activities, packages, extras and shop products (`products`).
    Product,
    /// Builder pages (`pages`).
    Page,
    /// Product and shop categories (`categories`).
    Category,
}

impl EntityType {
    pub fn parse(s: &str) -> AppResult<Self> {
        match s {
            "product" | "products" => Ok(Self::Product),
            "page" | "pages" => Ok(Self::Page),
            "category" | "categories" => Ok(Self::Category),
            _ => Err(AppError::NotFound),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Product => "product",
            Self::Page => "page",
            Self::Category => "category",
        }
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct MissingField {
    /// `translations.de.short_description`, `itinerary[2].de.title`, `/blocks/3/content/de/title`.
    pub path: String,
    /// What the admin shows (French).
    pub label: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Completeness {
    pub complete: bool,
    pub missing: Vec<MissingField>,
    /// Not blocking (SEO title and description).
    pub warnings: Vec<MissingField>,
    /// Required fields whose value is the default locale's, word for word (copied, not yet
    /// translated): complete, but listed by the Traductions screen.
    pub identical: Vec<MissingField>,
}

/// One translatable text: the rule, the default locale's value and the locale's value.
struct Field<'a> {
    path: String,
    label: String,
    always: bool,
    default: Option<&'a str>,
    value: Option<&'a str>,
}

fn filled(s: Option<&str>) -> bool {
    s.is_some_and(|x| !x.trim().is_empty())
}

#[derive(Default)]
struct Acc {
    out: Completeness,
}

impl Acc {
    fn field(&mut self, f: Field<'_>) {
        let required = f.always || filled(f.default);
        if !required {
            return;
        }
        let identical =
            f.default.map(str::trim) == f.value.map(str::trim) && !f.always_identical_ok();
        let m = MissingField {
            path: f.path,
            label: f.label,
        };
        if !filled(f.value) {
            self.out.missing.push(m);
        } else if identical {
            self.out.identical.push(m);
        }
    }

    fn list(&mut self, path: String, label: String, default: &[String], value: &[String]) {
        let def: Vec<_> = default.iter().filter(|s| !s.trim().is_empty()).collect();
        if def.is_empty() {
            return;
        }
        let val: Vec<_> = value.iter().filter(|s| !s.trim().is_empty()).collect();
        let m = MissingField { path, label };
        if val.is_empty() {
            self.out.missing.push(m);
        } else if def == val {
            self.out.identical.push(m);
        }
    }

    fn warn(&mut self, path: String, label: String, value: Option<&str>) {
        if !filled(value) {
            self.out.warnings.push(MissingField { path, label });
        }
    }

    fn missing(&mut self, path: String, label: String) {
        self.out.missing.push(MissingField { path, label });
    }

    fn done(mut self) -> Completeness {
        self.out.complete = self.out.missing.is_empty();
        self.out
    }
}

impl Field<'_> {
    /// Slugs and proper names may legitimately equal the default locale's.
    fn always_identical_ok(&self) -> bool {
        self.path.ends_with(".slug") || self.path.ends_with(".producer_name")
    }
}

/// Completeness of one entity in one locale. The default locale is checked like the others
/// (callers only ask for strict locales).
pub async fn completeness(
    conn: &mut PgConnection,
    reg: &SectionRegistry,
    entity: EntityType,
    id: Uuid,
    locale: &str,
    default_locale: &str,
) -> AppResult<Completeness> {
    match entity {
        EntityType::Product => product(conn, id, locale, default_locale).await,
        EntityType::Page => {
            page(conn, reg, id, locale, default_locale, PageSource::Published).await
        }
        EntityType::Category => category(conn, id, locale, default_locale).await,
    }
}

async fn product(
    conn: &mut PgConnection,
    id: Uuid,
    loc: &str,
    def: &str,
) -> AppResult<Completeness> {
    let r = sqlx::query!(
        r#"SELECT p.cover_media_id, p.gallery_id,
                  d.name AS "d_name?", d.subtitle AS d_subtitle, d.short_description AS d_short, d.description AS d_description,
                  d.highlights AS "d_highlights?", d.included AS "d_included?", d.not_included AS "d_not_included?",
                  d.what_to_bring AS "d_bring?", d.requirements AS d_requirements, d.important_info AS d_important,
                  t.name AS "t_name?", t.slug AS "t_slug?", t.subtitle AS t_subtitle, t.short_description AS t_short,
                  t.description AS t_description, t.highlights AS "t_highlights?", t.included AS "t_included?",
                  t.not_included AS "t_not_included?", t.what_to_bring AS "t_bring?", t.requirements AS t_requirements,
                  t.important_info AS t_important, t.seo_title AS t_seo_title, t.seo_description AS t_seo_description
           FROM products p
           LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = $3
           LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $2
           WHERE p.id = $1 AND p.deleted_at IS NULL"#,
        id,
        loc,
        def
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let mut acc = Acc::default();
    let tr = |f: &str| format!("translations.{loc}.{f}");
    let text = [
        (
            "name",
            "Nom",
            true,
            r.d_name.as_deref(),
            r.t_name.as_deref(),
        ),
        ("slug", "Adresse (slug)", true, None, r.t_slug.as_deref()),
        (
            "short_description",
            "Description courte",
            true,
            r.d_short.as_deref(),
            r.t_short.as_deref(),
        ),
        (
            "subtitle",
            "Sous-titre",
            false,
            r.d_subtitle.as_deref(),
            r.t_subtitle.as_deref(),
        ),
        (
            "description",
            "Description",
            false,
            r.d_description.as_deref(),
            r.t_description.as_deref(),
        ),
        (
            "requirements",
            "Conditions de participation",
            false,
            r.d_requirements.as_deref(),
            r.t_requirements.as_deref(),
        ),
        (
            "important_info",
            "Informations importantes",
            false,
            r.d_important.as_deref(),
            r.t_important.as_deref(),
        ),
    ];
    for (f, label, always, d, v) in text {
        acc.field(Field {
            path: tr(f),
            label: label.into(),
            always,
            default: d,
            value: v,
        });
    }
    let none = Vec::new();
    let lists = [
        (
            "highlights",
            "Points forts",
            &r.d_highlights,
            &r.t_highlights,
        ),
        ("included", "Inclus", &r.d_included, &r.t_included),
        (
            "not_included",
            "Non inclus",
            &r.d_not_included,
            &r.t_not_included,
        ),
        ("what_to_bring", "À apporter", &r.d_bring, &r.t_bring),
    ];
    for (f, label, d, v) in lists {
        acc.list(
            tr(f),
            label.into(),
            d.as_ref().unwrap_or(&none),
            v.as_ref().unwrap_or(&none),
        );
    }
    acc.warn(
        tr("seo_title"),
        "Titre SEO".into(),
        r.t_seo_title.as_deref(),
    );
    acc.warn(
        tr("seo_description"),
        "Description SEO".into(),
        r.t_seo_description.as_deref(),
    );

    // Itinerary steps (packages, multi-day activities).
    let steps = sqlx::query!(
        r#"SELECT d.title AS "d_title?", d.description AS d_description, t.title AS "t_title?", t.description AS t_description
           FROM itinerary_steps s
           LEFT JOIN itinerary_step_translations d ON d.itinerary_step_id = s.id AND d.locale = $3
           LEFT JOIN itinerary_step_translations t ON t.itinerary_step_id = s.id AND t.locale = $2
           WHERE s.product_id = $1 ORDER BY s.day_number, s.sort_order, s.id"#,
        id,
        loc,
        def
    )
    .fetch_all(&mut *conn)
    .await?;
    for (i, s) in steps.iter().enumerate() {
        acc.field(Field {
            path: format!("itinerary[{i}].{loc}.title"),
            label: format!("Étape {} : titre", i + 1),
            always: true,
            default: s.d_title.as_deref(),
            value: s.t_title.as_deref(),
        });
        acc.field(Field {
            path: format!("itinerary[{i}].{loc}.description"),
            label: format!("Étape {} : description", i + 1),
            always: false,
            default: s.d_description.as_deref(),
            value: s.t_description.as_deref(),
        });
    }

    // Published FAQs attached to the product (shown on its page).
    let faqs = sqlx::query!(
        r#"SELECT d.question AS "d_q?", t.question AS "t_q?", t.answer AS "t_a?"
           FROM faqs f
           LEFT JOIN faq_translations d ON d.faq_id = f.id AND d.locale = $3
           LEFT JOIN faq_translations t ON t.faq_id = f.id AND t.locale = $2
           WHERE f.product_id = $1 AND f.is_published ORDER BY f.sort_order, f.id"#,
        id,
        loc,
        def
    )
    .fetch_all(&mut *conn)
    .await?;
    for (i, f) in faqs.iter().enumerate() {
        if !filled(f.t_q.as_deref()) || !filled(f.t_a.as_deref()) {
            acc.missing(
                format!("faqs[{i}].{loc}"),
                format!("FAQ « {} »", f.d_q.as_deref().unwrap_or("?")),
            );
        }
    }

    media_alts(conn, &mut acc, r.cover_media_id, r.gallery_id, loc).await?;

    // Shop products: consumer texts and the product's own options (library options are shared
    // data, checked by the launch checklist).
    let shop = sqlx::query!(
        r#"SELECT d.ingredients AS d_ingredients, d.storage_instructions AS d_storage, d.usage_tips AS d_tips,
                  d.origin_story AS d_origin, d.producer_name AS d_producer, d.legal_notice AS d_legal,
                  t.ingredients AS t_ingredients, t.storage_instructions AS t_storage, t.usage_tips AS t_tips,
                  t.origin_story AS t_origin, t.producer_name AS t_producer, t.legal_notice AS t_legal
           FROM shop_products sp
           LEFT JOIN shop_product_translations d ON d.product_id = sp.product_id AND d.locale = $3
           LEFT JOIN shop_product_translations t ON t.product_id = sp.product_id AND t.locale = $2
           WHERE sp.product_id = $1"#,
        id,
        loc,
        def
    )
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(s) = shop {
        let fields = [
            (
                "ingredients",
                "Ingrédients",
                s.d_ingredients.as_deref(),
                s.t_ingredients.as_deref(),
            ),
            (
                "storage_instructions",
                "Conservation",
                s.d_storage.as_deref(),
                s.t_storage.as_deref(),
            ),
            (
                "usage_tips",
                "Conseils d'utilisation",
                s.d_tips.as_deref(),
                s.t_tips.as_deref(),
            ),
            (
                "origin_story",
                "Histoire et origine",
                s.d_origin.as_deref(),
                s.t_origin.as_deref(),
            ),
            (
                "producer_name",
                "Producteur",
                s.d_producer.as_deref(),
                s.t_producer.as_deref(),
            ),
            (
                "legal_notice",
                "Mentions légales du produit",
                s.d_legal.as_deref(),
                s.t_legal.as_deref(),
            ),
        ];
        for (f, label, d, v) in fields {
            acc.field(Field {
                path: format!("shop.{loc}.{f}"),
                label: label.into(),
                always: false,
                default: d,
                value: v,
            });
        }
        let options = sqlx::query!(
            r#"SELECT o.id, ot.name AS "name?",
                      (SELECT count(*) FROM product_option_values v WHERE v.option_id = o.id
                         AND NOT EXISTS (SELECT 1 FROM product_option_value_translations vt
                                         WHERE vt.option_value_id = v.id AND vt.locale = $2 AND btrim(vt.label) <> '')) AS "values_missing!"
               FROM product_options o
               LEFT JOIN product_option_translations ot ON ot.option_id = o.id AND ot.locale = $2
               WHERE o.product_id = $1 AND o.attribute_id IS NULL ORDER BY o.sort_order, o.code"#,
            id,
            loc
        )
        .fetch_all(&mut *conn)
        .await?;
        for (i, o) in options.iter().enumerate() {
            if !filled(o.name.as_deref()) {
                acc.missing(
                    format!("options[{i}].{loc}.name"),
                    format!("Option {} : nom", i + 1),
                );
            }
            if o.values_missing > 0 {
                acc.missing(
                    format!("options[{i}].values.{loc}"),
                    format!(
                        "Option {} : {} valeur(s) à traduire",
                        i + 1,
                        o.values_missing
                    ),
                );
            }
        }
    }
    Ok(acc.done())
}

/// Alt text of the cover and of every gallery image in `loc` (content images, never decorative).
async fn media_alts(
    conn: &mut PgConnection,
    acc: &mut Acc,
    cover: Option<Uuid>,
    gallery: Option<Uuid>,
    loc: &str,
) -> AppResult<()> {
    let rows = sqlx::query!(
        r#"SELECT m.id AS "id!", m.original_filename AS "name?", (m.id = $1) AS "is_cover!"
           FROM media_assets m
           WHERE (m.id = $1 OR m.id IN (SELECT gi.media_id FROM gallery_items gi WHERE gi.gallery_id = $2))
             AND NOT EXISTS (SELECT 1 FROM media_asset_translations mt WHERE mt.media_asset_id = m.id
                             AND mt.locale = $3 AND btrim(COALESCE(mt.alt_text, '')) <> '')
           ORDER BY (m.id = $1) DESC, m.id"#,
        cover,
        gallery,
        loc
    )
    .fetch_all(&mut *conn)
    .await?;
    for m in rows {
        acc.missing(
            format!("media.{}.{loc}.alt_text", m.id),
            if m.is_cover {
                "Texte alternatif de l'image de couverture".into()
            } else {
                format!(
                    "Texte alternatif de la photo « {} »",
                    m.name.as_deref().unwrap_or("?")
                )
            },
        );
    }
    Ok(())
}

/// Which version of a page to judge: the draft (what a publish would put live) or the published
/// revision (publishing one more language without publishing the draft).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSource {
    Draft,
    Published,
}

pub async fn page(
    conn: &mut PgConnection,
    reg: &SectionRegistry,
    id: Uuid,
    loc: &str,
    def: &str,
    source: PageSource,
) -> AppResult<Completeness> {
    let snapshot = match source {
        PageSource::Draft => {
            let row = service::read_page(conn, id).await?;
            service::draft_snapshot(conn, reg, &row).await?.0
        }
        PageSource::Published => {
            let v = sqlx::query_scalar!(
                "SELECT snapshot FROM page_revisions WHERE page_id = $1 AND status = 'published'",
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| {
                AppError::domain(
                    StatusCode::CONFLICT,
                    "not_published",
                    "the page is not published",
                )
            })?;
            serde_json::from_value::<Snapshot>(v).map_err(anyhow::Error::from)?
        }
    };
    snapshot_completeness(conn, reg, &snapshot, loc, def).await
}

/// Completeness of a page snapshot in `loc`: title and slug, then each shown section and item.
pub async fn snapshot_completeness(
    conn: &mut PgConnection,
    reg: &SectionRegistry,
    snapshot: &Snapshot,
    loc: &str,
    def: &str,
) -> AppResult<Completeness> {
    let t = snapshot.page.translations.get(loc);
    let d = snapshot.page.translations.get(def);
    let mut acc = Acc::default();
    acc.field(Field {
        path: format!("translations.{loc}.title"),
        label: "Titre".into(),
        always: true,
        default: d.map(|x| x.title.as_str()),
        value: t.map(|x| x.title.as_str()),
    });
    acc.field(Field {
        path: format!("translations.{loc}.slug"),
        label: "Adresse (slug)".into(),
        always: true,
        default: None,
        value: t.map(|x| x.slug.as_str()),
    });
    acc.warn(
        format!("translations.{loc}.seo_title"),
        "Titre SEO".into(),
        t.and_then(|x| x.seo_title.as_deref()),
    );
    acc.warn(
        format!("translations.{loc}.seo_description"),
        "Description SEO".into(),
        t.and_then(|x| x.seo_description.as_deref()),
    );
    let blocks = &snapshot.blocks;
    for e in validate::locale_completeness(reg, blocks, loc, def) {
        let label = section_label(blocks, &e.path);
        acc.missing(e.path, label);
    }
    // Photos of gallery sections: their alt text in that locale.
    let hidden = |path: &str| {
        let i = path
            .trim_start_matches("/blocks/")
            .split('/')
            .next()
            .and_then(|i| i.parse::<usize>().ok());
        i.and_then(|i| blocks.get(i))
            .is_some_and(|b| !b.is_visible || b.hidden_locales.iter().any(|l| l == loc))
    };
    let check =
        crate::modules::pages::gallery::check_blocks(conn, blocks, def, &[loc.to_string()]).await?;
    for w in check
        .warnings
        .into_iter()
        .filter(|w| w.path.ends_with(&format!("/alt/{loc}")) && !hidden(&w.path))
    {
        acc.missing(w.path, "Texte alternatif d'une photo de galerie".into());
    }
    if let Some(cover) = snapshot.page.cover_media_id {
        media_alts(conn, &mut acc, Some(cover), None, loc).await?;
    }
    Ok(acc.done())
}

/// "Section 4 (Texte) : title" from `/blocks/3/content/de/title`.
fn section_label(blocks: &[crate::modules::pages::model::BlockDraft], path: &str) -> String {
    let mut parts = path.trim_start_matches('/').split('/');
    let (Some("blocks"), Some(i)) = (parts.next(), parts.next()) else {
        return path.into();
    };
    let Ok(i) = i.parse::<usize>() else {
        return path.into();
    };
    let kind = blocks
        .get(i)
        .and_then(|b| b.name.clone())
        .or_else(|| blocks.get(i).map(|b| b.block_type.clone()))
        .unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    let field = rest.last().copied().unwrap_or_default();
    match rest.iter().position(|p| *p == "items") {
        Some(k) => format!(
            "Section {} ({kind}), élément {} : {field}",
            i + 1,
            rest.get(k + 1)
                .and_then(|j| j.parse::<usize>().ok())
                .map_or(0, |j| j + 1)
        ),
        None => format!("Section {} ({kind}) : {field}", i + 1),
    }
}

async fn category(
    conn: &mut PgConnection,
    id: Uuid,
    loc: &str,
    def: &str,
) -> AppResult<Completeness> {
    let r = sqlx::query!(
        r#"SELECT c.cover_media_id, d.name AS "d_name?", d.description AS d_description,
                  t.name AS "name?", t.slug AS "slug?", t.description, t.seo_title, t.seo_description
           FROM categories c
           LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = $3
           LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $2
           WHERE c.id = $1"#,
        id,
        loc,
        def
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let mut acc = Acc::default();
    let tr = |f: &str| format!("translations.{loc}.{f}");
    acc.field(Field {
        path: tr("name"),
        label: "Nom".into(),
        always: true,
        default: r.d_name.as_deref(),
        value: r.name.as_deref(),
    });
    acc.field(Field {
        path: tr("slug"),
        label: "Adresse (slug)".into(),
        always: true,
        default: None,
        value: r.slug.as_deref(),
    });
    acc.field(Field {
        path: tr("description"),
        label: "Description".into(),
        always: false,
        default: r.d_description.as_deref(),
        value: r.description.as_deref(),
    });
    acc.warn(tr("seo_title"), "Titre SEO".into(), r.seo_title.as_deref());
    acc.warn(
        tr("seo_description"),
        "Description SEO".into(),
        r.seo_description.as_deref(),
    );
    media_alts(conn, &mut acc, r.cover_media_id, None, loc).await?;
    Ok(acc.done())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_filled_in_the_default_locale_is_required() {
        let mut acc = Acc::default();
        acc.field(Field {
            path: "translations.de.description".into(),
            label: "Description".into(),
            always: false,
            default: Some("Une tente"),
            value: Some("  "),
        });
        acc.field(Field {
            path: "translations.de.subtitle".into(),
            label: "Sous-titre".into(),
            always: false,
            default: None,
            value: None,
        });
        let c = acc.done();
        assert!(!c.complete);
        assert_eq!(c.missing.len(), 1);
        assert_eq!(c.missing[0].path, "translations.de.description");
    }

    #[test]
    fn copied_text_is_complete_but_flagged_identical() {
        let mut acc = Acc::default();
        acc.field(Field {
            path: "translations.es.name".into(),
            label: "Nom".into(),
            always: true,
            default: Some("Tente nomade"),
            value: Some("Tente nomade"),
        });
        acc.field(Field {
            path: "translations.es.slug".into(),
            label: "Slug".into(),
            always: true,
            default: Some("tente"),
            value: Some("tente"),
        });
        acc.list(
            "translations.es.included".into(),
            "Inclus".into(),
            &["Thé".into()],
            &[],
        );
        let c = acc.done();
        assert_eq!(c.identical.len(), 1, "the slug may equal the default one");
        assert_eq!(c.missing[0].path, "translations.es.included");
    }
}
