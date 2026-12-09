//! Public rendering of a page: published snapshot (or the draft behind a preview token) →
//! sections for one locale, with live data (products, reviews, FAQs...), media and links
//! resolved. Responses are cached in Redis under `pages:{page_id}:{revision}:{locale}` until the
//! next schedule boundary of the page (at most one hour); previews are never cached.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    gallery,
    model::{BlockDraft, ItemDraft, RefType, Snapshot},
    registry::SectionRegistry,
    validate,
};
use crate::{
    db::{catalog::ProductKind, types::TsRange},
    error::AppResult,
    modules::booking::catalog::{ProductCard, cards},
    modules::seo::routes,
    state::AppState,
};

pub const MAX_TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedPage {
    pub page: PageMeta,
    pub sections: Vec<RenderedSection>,
    /// JSON-LD documents (FAQPage, Campground with AggregateRating), to inject as-is.
    pub json_ld: Vec<Value>,
    /// Values that texts may reference as `{name}` (`{opening_date}`: ISO date, formatted by
    /// the front in the page language).
    pub variables: Value,
    pub preview: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageMeta {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub page_type: String,
    pub locale: String,
    pub revision: Option<i32>,
    pub title: String,
    pub slug: String,
    pub path: String,
    pub seo: Seo,
    pub hreflang: Vec<Hreflang>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Seo {
    pub title: String,
    pub description: Option<String>,
    pub image: Option<MediaView>,
    pub canonical: Option<String>,
    pub noindex: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hreflang {
    pub locale: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedSection {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub block_type: String,
    pub anchor_id: Option<String>,
    pub visible_on: String,
    pub analytics_label: Option<String>,
    pub appearance: Value,
    pub settings: Value,
    pub content: Value,
    pub items: Vec<RenderedItem>,
    /// Live data of the section (`products`, `reviews`...) and `media`: id → resolved image.
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedItem {
    pub id: Uuid,
    pub settings: Value,
    pub content: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaView {
    pub id: Uuid,
    pub kind: String,
    pub mime_type: String,
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// `[{url, width}]`, smallest first (pre-generated variants).
    pub srcset: Vec<Variant>,
    pub blurhash: Option<String>,
    /// Tiny data-URI preview, when the asset has one instead of a blurhash.
    pub placeholder: Option<String>,
    /// Focal point as CSS `object-position` ("40% 60%").
    pub position: Option<String>,
    pub alt: Option<String>,
    /// The shared media fields (`modules::media::resolve`): AVIF/WebP sources, colour,
    /// focal point, texts, poster.
    #[serde(default)]
    pub srcset_avif: String,
    #[serde(default)]
    pub srcset_webp: String,
    #[serde(default)]
    pub dominant_color: Option<String>,
    #[serde(default = "centre")]
    pub focal: [f64; 2],
    #[serde(default)]
    pub decorative: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub credit: Option<String>,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub duration: Option<i32>,
}

fn centre() -> [f64; 2] {
    [0.5, 0.5]
}

impl From<crate::modules::media::resolve::ResolvedMedia> for MediaView {
    fn from(m: crate::modules::media::resolve::ResolvedMedia) -> Self {
        // `[{url, width}]` from the WebP sources (else the older ones), smallest first.
        let source = if m.srcset_webp.is_empty() {
            &m.srcset
        } else {
            &m.srcset_webp
        };
        let srcset = source
            .split(", ")
            .filter_map(|part| {
                let (url, w) = part.rsplit_once(' ')?;
                Some(Variant {
                    url: url.to_string(),
                    width: w.trim_end_matches('w').parse().ok()?,
                })
            })
            .collect();
        let position = Some(m.position());
        let (blurhash, placeholder) = match m.blurhash {
            Some(b) if b.starts_with("data:image/") => (None, Some(b)),
            other => (other, None),
        };
        Self {
            position,
            id: m.id,
            kind: m.kind,
            mime_type: m.mime_type,
            url: m.url,
            width: m.width,
            height: m.height,
            srcset,
            blurhash,
            placeholder,
            alt: m.alt,
            srcset_avif: m.srcset_avif,
            srcset_webp: m.srcset_webp,
            dominant_color: m.dominant_color,
            focal: m.focal,
            decorative: m.decorative,
            title: m.title,
            caption: m.caption,
            credit: m.credit,
            poster: m.poster,
            duration: m.duration,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Variant {
    pub url: String,
    pub width: i64,
}

/// Locale context of one render.
pub struct Lang<'a> {
    pub locale: &'a str,
    /// The default locale (URL prefixes).
    pub default: &'a str,
    pub all: &'a [String],
    /// `locale` is strict (es, de): content is never filled from another language.
    pub strict: bool,
}

impl Lang<'_> {
    /// The locale whose values fill missing content fields (`modules::i18n`): the default
    /// locale, or the locale itself when strict.
    pub fn fill(&self) -> &str {
        if self.strict {
            self.locale
        } else {
            self.default
        }
    }

    /// URL prefix of a locale (`""` for the default one: `prefix_except_default`).
    pub fn prefix(&self, locale: &str) -> String {
        if locale == self.default {
            String::new()
        } else {
            format!("/{locale}")
        }
    }
}

// ---- Visibility -----------------------------------------------------------------------------

fn period_contains(p: Option<TsRange>, now: DateTime<Utc>) -> bool {
    p.is_none_or(|p| p.contains(now))
}

/// Sections and items shown at `now` in `locale`.
pub fn visible_blocks(blocks: &[BlockDraft], locale: &str, now: DateTime<Utc>) -> Vec<BlockDraft> {
    blocks
        .iter()
        .filter(|b| {
            b.is_visible
                && period_contains(b.active_period, now)
                && !b.hidden_locales.iter().any(|l| l == locale)
        })
        .map(|b| BlockDraft {
            items: b
                .items
                .iter()
                .filter(|i| i.is_visible && period_contains(i.active_period, now))
                .cloned()
                .collect(),
            ..b.clone()
        })
        .collect()
}

/// Time until the next start or end of a schedule of the page (capped at `MAX_TTL`).
pub fn ttl_until_next_boundary(blocks: &[BlockDraft], now: DateTime<Utc>) -> Duration {
    let periods = blocks
        .iter()
        .flat_map(|b| {
            std::iter::once(b.active_period).chain(b.items.iter().map(|i| i.active_period))
        })
        .flatten();
    let next = periods
        .flat_map(|p| [p.start, p.end])
        .flatten()
        .filter(|t| *t > now)
        .min();
    match next {
        Some(t) => (t - now)
            .to_std()
            .unwrap_or(MAX_TTL)
            .min(MAX_TTL)
            .max(Duration::from_secs(1)),
        None => MAX_TTL,
    }
}

// ---- Locale fallback -------------------------------------------------------------------------

/// Field by field: the locale's value when present and not empty, else the default locale's.
pub fn localize(content: &BTreeMap<String, Value>, lang: &Lang<'_>) -> Value {
    let empty = Map::new();
    let base = content
        .get(lang.fill())
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let own = content
        .get(lang.locale)
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut out = base.clone();
    for (k, v) in own {
        if !is_blank(v) {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

fn is_blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

// ---- Rendering --------------------------------------------------------------------------------

/// Renders a snapshot (published, or built from the draft for a preview).
pub async fn render(
    state: &AppState,
    reg: &SectionRegistry,
    snapshot: &Snapshot,
    revision: Option<i32>,
    lang: &Lang<'_>,
    now: DateTime<Utc>,
    preview: bool,
) -> AppResult<RenderedPage> {
    let blocks = visible_blocks(&snapshot.blocks, lang.locale, now);
    let mut sections = Vec::with_capacity(blocks.len());
    let mut json_ld = Vec::new();
    for b in &blocks {
        let (section, ld) = render_section(state, reg, b, lang, now).await?;
        // In the builder preview an empty shop section stays, to explain why it is empty.
        let explained = preview
            && section.block_type == "shop_products"
            && section.data.get("shop_status").and_then(Value::as_str) != Some("closed");
        if renders_nothing(&section) && !explained {
            continue;
        }
        sections.push(section);
        json_ld.extend(ld);
    }
    // Legal pages: tokens filled from the data (seller identity, mediator, settings...).
    if snapshot.page.page_type == "legal" {
        let mut conn = state.db.acquire().await?;
        let urls = crate::services::shop::legal_pages::Urls {
            site: &state.config.email.public_site_url,
            api: &state.config.booking.api_public_url,
        };
        let values =
            crate::services::shop::legal_pages::values(&mut conn, lang.locale, &urls).await?;
        for s in &mut sections {
            crate::services::shop::legal_pages::render_content(&mut s.content, &values);
        }
    }
    // One Campground node per page: the home page always has it (with the camp's rating),
    // several camp testimonials sections add it once.
    let is_camp = |v: &Value| v.get("@type").and_then(Value::as_str) == Some("Campground");
    let mut seen = false;
    json_ld.retain(|v| !is_camp(v) || !std::mem::replace(&mut seen, true));
    if snapshot.page.page_type == "home" && !seen {
        let settings = crate::services::reviews::settings::ReviewSettings::load(&state.db).await?;
        let summary = crate::services::reviews::public::cached_summary(
            &state.db,
            &state.cache,
            &settings,
            None,
        )
        .await?;
        json_ld.push(
            crate::modules::reviews::camp_node(state, &settings, lang.locale, &summary).await?,
        );
    }
    let page = page_meta(state, snapshot, revision, lang).await?;
    let site = public_settings(state, &["site.opening_date", "site.status"]).await?;
    let variables = json!({ "opening_date": site.get("site.opening_date"), "site_status": site.get("site.status") });
    Ok(RenderedPage {
        page,
        sections,
        json_ld,
        variables,
        preview,
    })
}

/// Live sections with nothing to show are left out ("offers" before a promotion is active,
/// "testimonials" before the first review...), so the page never shows an empty band.
pub fn renders_nothing(s: &RenderedSection) -> bool {
    let empty = |key: &str| {
        s.data
            .get(key)
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    };
    match s.block_type.as_str() {
        "product_carousel" => empty("products"),
        // A closed shop shows nothing, even in the builder preview.
        "shop_products" => {
            s.data.get("shop_status").and_then(Value::as_str) == Some("closed") || empty("products")
        }
        "offers" => empty("promotions") && empty("products"),
        "testimonials" => empty("reviews"),
        "faq" => empty("faqs"),
        "posts_feed" => empty("posts"),
        "category_tiles" => empty("categories"),
        "seasonal_calendar" => empty("crops"),
        "gallery" => empty("preview"),
        _ => false,
    }
}

async fn page_meta(
    state: &AppState,
    snapshot: &Snapshot,
    revision: Option<i32>,
    lang: &Lang<'_>,
) -> AppResult<PageMeta> {
    let t = &snapshot.page.translations;
    let own = t.get(lang.locale);
    let base = t.get(lang.fill()).or(own);
    let pick = |f: fn(&super::model::PageText) -> Option<String>| {
        own.and_then(f)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| base.and_then(f))
    };
    let title = pick(|p| Some(p.title.clone())).unwrap_or_default();
    let slug = pick(|p| Some(p.slug.clone())).unwrap_or_default();
    let home = snapshot.page.page_type == "home";
    let path_of = |locale: &str, slug: &str| {
        let prefix = lang.prefix(locale);
        if home {
            if prefix.is_empty() {
                "/".to_string()
            } else {
                prefix
            }
        } else {
            format!("{prefix}/{slug}")
        }
    };
    let hreflang = lang
        .all
        .iter()
        .filter_map(|l| {
            let s = t
                .get(l)
                .map(|p| p.slug.clone())
                .or_else(|| home.then(String::new))?;
            Some(Hreflang {
                locale: l.clone(),
                path: path_of(l, &s),
            })
        })
        .collect();
    let og = own
        .and_then(|p| p.og_media_id)
        .or(base.and_then(|p| p.og_media_id))
        .or(snapshot.page.cover_media_id);
    let image = match og {
        Some(id) => media_views(state, &[id], lang).await?.remove(&id),
        None => None,
    };
    Ok(PageMeta {
        id: snapshot.page.id,
        page_type: snapshot.page.page_type.clone(),
        locale: lang.locale.to_string(),
        revision,
        path: path_of(lang.locale, &slug),
        seo: Seo {
            title: pick(|p| p.seo_title.clone()).unwrap_or_else(|| title.clone()),
            description: pick(|p| p.seo_description.clone())
                .or_else(|| pick(|p| p.excerpt.clone())),
            image,
            canonical: None,
            noindex: own.or(base).is_some_and(|p| p.noindex),
        },
        title,
        slug,
        hreflang,
    })
}

/// One section for one locale, with its live data. Also used by the live preview of a
/// section being edited (not saved yet).
pub async fn render_section(
    state: &AppState,
    reg: &SectionRegistry,
    b: &BlockDraft,
    lang: &Lang<'_>,
    now: DateTime<Utc>,
) -> AppResult<(RenderedSection, Vec<Value>)> {
    // Old snapshots keep version 1 galleries: rendered in the current shape.
    let upgraded;
    let b = if b.block_type == "gallery" && gallery::is_v1(&b.settings) {
        upgraded = gallery::upgrade_v1(b, None, b.id, lang.default);
        &upgraded
    } else {
        b
    };
    let mut settings = b.settings.clone();
    let mut items: Vec<RenderedItem> = b
        .items
        .iter()
        .map(|i: &ItemDraft| RenderedItem {
            id: i.id,
            settings: i.settings.clone(),
            content: localize(&i.content, lang),
        })
        .collect();
    let content = localize(&b.content, lang);
    let t = reg.get(&b.block_type);

    // Links → href (unpublished targets → null, the front hides the button).
    if let Some(t) = t {
        let mut targets = BTreeSet::new();
        collect_links(
            &t.settings_schema,
            &t.settings_schema,
            &settings,
            &mut targets,
        );
        if let Some(s) = &t.item_settings_schema {
            for i in &items {
                collect_links(s, s, &i.settings, &mut targets);
            }
        }
        let hrefs = link_targets(state, &targets, lang).await?;
        resolve_links(
            &t.settings_schema,
            &t.settings_schema,
            &mut settings,
            &hrefs,
            lang,
        );
        if let Some(s) = &t.item_settings_schema {
            for i in &mut items {
                resolve_links(s, s, &mut i.settings, &hrefs, lang);
            }
        }
    }

    let (mut data, ld) = section_data(state, b, &settings, lang, now).await?;
    // Media of the section, its items and its data.
    let mut media: BTreeSet<Uuid> = BTreeSet::new();
    if let Some(t) = t {
        media.extend(
            validate::block_refs(t, b)
                .into_iter()
                .filter(|(_, r)| r.ref_type == RefType::Media)
                .map(|(_, r)| r.ref_id),
        );
    }
    if let Some(bg) = b
        .appearance
        .get("background_media_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
    {
        media.insert(bg);
    }
    collect_media_ids(&data, &mut media);
    let ids: Vec<Uuid> = media.into_iter().collect();
    let views = media_views(state, &ids, lang).await?;
    data["media"] = serde_json::to_value(views).unwrap_or_else(|_| json!({}));

    Ok((
        RenderedSection {
            id: b.id,
            block_type: b.block_type.clone(),
            anchor_id: b.anchor_id.clone(),
            visible_on: b.visible_on.as_str().to_string(),
            analytics_label: b.analytics_label.clone(),
            appearance: b.appearance.clone(),
            settings,
            content,
            items,
            data,
        },
        ld,
    ))
}

/// `*_media_id` / `cover_media_id` keys inside resolved data.
fn collect_media_ids(v: &Value, out: &mut BTreeSet<Uuid>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                if (k == "cover_media_id" || k == "media_id")
                    && let Some(id) = v.as_str().and_then(|s| s.parse().ok())
                {
                    out.insert(id);
                } else if k == "photos"
                    && let Some(list) = v.as_array()
                {
                    out.extend(list.iter().filter_map(|x| x.as_str()?.parse::<Uuid>().ok()));
                } else {
                    collect_media_ids(v, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_media_ids(x, out)),
        _ => {}
    }
}

// ---- Links ------------------------------------------------------------------------------------

fn target<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    match node.get("$ref").and_then(Value::as_str) {
        Some(r) => r
            .strip_prefix("#/$defs/")
            .and_then(|n| root.get("$defs")?.get(n))
            .unwrap_or(node),
        None => node,
    }
}

fn is_link(root: &Value, node: &Value) -> bool {
    node.get("x-widget")
        .or_else(|| target(root, node).get("x-widget"))
        .and_then(Value::as_str)
        == Some("link")
}

fn collect_links(root: &Value, node: &Value, value: &Value, out: &mut BTreeSet<(String, Uuid)>) {
    if is_link(root, node) {
        if let (Some(kind), Some(id)) = (
            value.get("type").and_then(Value::as_str),
            value
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok()),
        ) {
            out.insert((kind.to_string(), id));
        }
        return;
    }
    let t = target(root, node);
    if let (Value::Object(map), Some(props)) =
        (value, t.get("properties").and_then(Value::as_object))
    {
        for (k, v) in map {
            if let Some(child) = props.get(k) {
                collect_links(root, child, v, out);
            }
        }
    }
}

fn resolve_links(
    root: &Value,
    node: &Value,
    value: &mut Value,
    hrefs: &HashMap<(String, Uuid), String>,
    lang: &Lang<'_>,
) {
    if is_link(root, node) {
        let href = link_href(value, hrefs, lang);
        if let Value::Object(m) = value {
            let external = m.get("type").and_then(Value::as_str) == Some("url");
            m.insert("href".into(), href.map_or(Value::Null, Value::String));
            m.insert("external".into(), Value::Bool(external));
        }
        return;
    }
    let t = target(root, node);
    let Some(props) = t.get("properties").and_then(Value::as_object) else {
        return;
    };
    if let Value::Object(map) = value {
        for (k, v) in map.iter_mut() {
            if let Some(child) = props.get(k) {
                resolve_links(root, child, v, hrefs, lang);
            }
        }
    }
}

fn link_href(
    link: &Value,
    hrefs: &HashMap<(String, Uuid), String>,
    lang: &Lang<'_>,
) -> Option<String> {
    let kind = link.get("type")?.as_str()?;
    match kind {
        "url" => link.get("url")?.as_str().map(str::to_string),
        "anchor" => link.get("anchor")?.as_str().map(|a| format!("#{a}")),
        "route" => {
            let route = link.get("route")?.as_str()?;
            let prefix = lang.prefix(lang.locale);
            Some(if route == "/" && !prefix.is_empty() {
                prefix
            } else {
                format!("{prefix}{route}")
            })
        }
        _ => {
            let id: Uuid = link.get("id")?.as_str()?.parse().ok()?;
            hrefs.get(&(kind.to_string(), id)).cloned()
        }
    }
}

/// Localised paths of the published targets of links.
async fn link_targets(
    state: &AppState,
    targets: &BTreeSet<(String, Uuid)>,
    lang: &Lang<'_>,
) -> AppResult<HashMap<(String, Uuid), String>> {
    let mut out = HashMap::new();
    if targets.is_empty() {
        return Ok(out);
    }
    let of = |kind: &str| -> Vec<Uuid> {
        targets
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, id)| *id)
            .collect()
    };
    let prefix = lang.prefix(lang.locale);
    // Addresses come from the route registry (`modules::seo::routes`), never built here.
    let ctx = {
        let mut conn = state.db.acquire().await?;
        routes::Ctx::load(&mut conn, Utc::now()).await?
    };
    let pages = of("page");
    if !pages.is_empty() {
        for r in sqlx::query!(
            r#"SELECT p.id, p.page_type, COALESCE(t.slug, d.slug) AS "slug?"
               FROM pages p
               LEFT JOIN page_translations t ON t.page_id = p.id AND t.locale = $2
               LEFT JOIN page_translations d ON d.page_id = p.id AND d.locale = $3
               WHERE p.id = ANY($1) AND p.deleted_at IS NULL
                 AND EXISTS (SELECT 1 FROM page_revisions r WHERE r.page_id = p.id AND r.status = 'published'
                             -- Strict locales: only pages live in that language.
                             AND (NOT locale_is_strict($2) OR $2 = ANY (COALESCE(r.locales, '{}'))))"#,
            &pages,
            lang.locale,
            lang.fill()
        )
        .fetch_all(&state.db)
        .await?
        {
            let kind = if r.page_type == "home" { routes::HOME } else { routes::PAGE };
            let Some(path) = ctx.path(kind, lang.locale, r.slug.as_deref().unwrap_or_default()) else {
                continue;
            };
            if kind == routes::PAGE && r.slug.is_none() {
                continue;
            }
            out.insert(("page".to_string(), r.id), path);
        }
    }
    let products = of("product");
    if !products.is_empty() {
        for r in sqlx::query!(
            r#"SELECT p.id, p.kind, COALESCE(t.slug, d.slug) AS "slug?"
               FROM products p
               LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $2
               LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = $3
               WHERE p.id = ANY($1) AND p.status = 'published' AND p.deleted_at IS NULL
                 AND (NOT locale_is_strict($2) OR t.published_at IS NOT NULL)"#,
            &products,
            lang.locale,
            lang.fill()
        )
        .fetch_all(&state.db)
        .await?
        {
            let path = routes::product_entity(&r.kind)
                .zip(r.slug.as_deref())
                .and_then(|(kind, slug)| ctx.path(kind, lang.locale, slug));
            if let Some(path) = path {
                out.insert(("product".to_string(), r.id), path);
            }
        }
    }
    let categories = of("category");
    if !categories.is_empty() {
        for r in sqlx::query!(
            r#"SELECT c.id, c.scope, COALESCE(t.slug, d.slug) AS "slug?"
               FROM categories c
               LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $2
               LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = $3
               WHERE c.id = ANY($1) AND c.is_active
                 AND (NOT locale_is_strict($2) OR t.published_at IS NOT NULL)"#,
            &categories,
            lang.locale,
            lang.fill()
        )
        .fetch_all(&state.db)
        .await?
        {
            if let Some(slug) = r.slug {
                // Shop categories have their own page; other scopes filter the activities list
                // (a query string, not a page of the registry).
                let path = if r.scope == "shop" {
                    ctx.path(routes::SHOP_CATEGORY, lang.locale, &slug)
                } else {
                    Some(format!(
                        "{prefix}/{}?category={slug}",
                        routes::segment("activities", lang.locale)
                    ))
                };
                if let Some(path) = path {
                    out.insert(("category".to_string(), r.id), path);
                }
            }
        }
    }
    // Places have no page of their own on the public site: such links are not rendered.
    Ok(out)
}

// ---- Media ------------------------------------------------------------------------------------

/// Resolves media ids (deleted or private ones are skipped). Storage provider `site` is used by
/// development placeholders: the key is a path served by the front itself.
pub async fn media_views(
    state: &AppState,
    ids: &[Uuid],
    lang: &Lang<'_>,
) -> AppResult<HashMap<Uuid, MediaView>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let resolved = crate::modules::media::resolve::resolve(
        &state.db,
        &state.cache,
        &state.media.storage(),
        ids,
        lang.locale,
    )
    .await?;
    Ok(resolved
        .into_iter()
        .map(|(id, m)| (id, MediaView::from(m)))
        .collect())
}

// ---- Live data --------------------------------------------------------------------------------

fn ids_of(v: Option<&Value>) -> Vec<Uuid> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str()?.parse().ok()).collect())
        .unwrap_or_default()
}

fn str_of<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

fn int_of(v: &Value, pointer: &str, default: i64) -> i64 {
    v.pointer(pointer)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

/// Keeps the order of `ids` (hand-picked lists).
fn in_order<T>(ids: &[Uuid], items: Vec<T>, id: impl Fn(&T) -> Uuid) -> Vec<T> {
    let mut by_id: HashMap<Uuid, T> = items.into_iter().map(|x| (id(&x), x)).collect();
    ids.iter().filter_map(|i| by_id.remove(i)).collect()
}

async fn section_data(
    state: &AppState,
    b: &BlockDraft,
    s: &Value,
    lang: &Lang<'_>,
    now: DateTime<Utc>,
) -> AppResult<(Value, Vec<Value>)> {
    let db = &state.db;
    let locale = lang.locale;
    let mut ld = Vec::new();
    let data = match b.block_type.as_str() {
        "product_carousel" => json!({ "products": products(state, s, lang).await? }),
        "shop_products" => shop_products(state, s, lang).await?,
        "offers" => {
            if str_of(s, "/source") == Some("products") {
                let ids = ids_of(s.get("product_ids"));
                let found = cards(state, locale, None, false, Some(&ids)).await?;
                json!({ "products": in_order(&ids, found, |c| c.id), "promotions": [] })
            } else {
                json!({ "promotions": promotions(state, &ids_of(s.get("promotion_ids")), lang, now).await? })
            }
        }
        "category_tiles" => {
            let manual = str_of(s, "/source/mode") == Some("manual");
            let ids = ids_of(s.pointer("/source/ids"));
            let limit = int_of(s, "/source/rule/limit", 6);
            let rows = sqlx::query!(
                r#"SELECT c.id, c.icon, c.cover_media_id,
                          COALESCE(NULLIF(t.name, ''), d.name) AS "name?", COALESCE(t.slug, d.slug) AS "slug?",
                          COALESCE(t.description, d.description) AS "description?"
                   FROM categories c
                   LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $1
                   LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = $2
                   WHERE c.scope = 'product' AND c.is_active AND (NOT $3 OR c.id = ANY($4))
                     -- Activity categories are shared data: shown once translated (strict locales).
                     AND (NOT locale_is_strict($1) OR NULLIF(t.name, '') IS NOT NULL)
                   ORDER BY c.sort_order, c.id LIMIT $5"#,
                locale,
                lang.fill(),
                manual,
                &ids,
                if manual { 24 } else { limit.clamp(1, 24) }
            )
            .fetch_all(db)
            .await?;
            let prefix = lang.prefix(locale);
            let list: Vec<Value> = rows
                .into_iter()
                .filter(|r| r.name.is_some() && r.slug.is_some())
                .map(|r| json!({"id": r.id, "name": r.name, "slug": r.slug, "description": r.description, "icon": r.icon,
                                "cover_media_id": r.cover_media_id,
                                "href": format!("{prefix}/activities?category={}", r.slug.unwrap_or_default())}))
                .collect();
            let list = if manual {
                in_order(&ids, list, |v| {
                    v["id"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_default()
                })
            } else {
                list
            };
            json!({ "categories": list })
        }
        "features" if str_of(s, "/source") == Some("amenities") => {
            let rows = sqlx::query!(
                r#"SELECT a.code::text AS "code!", a.icon, COALESCE(NULLIF(t.name, ''), d.name) AS "name?",
                          COALESCE(t.description, d.description) AS "description?"
                   FROM amenities a
                   LEFT JOIN amenity_translations t ON t.amenity_id = a.id AND t.locale = $1
                   LEFT JOIN amenity_translations d ON d.amenity_id = a.id AND d.locale = $2
                   WHERE a.is_site_wide ORDER BY a.sort_order, a.code"#,
                locale,
                lang.fill()
            )
            .fetch_all(db)
            .await?;
            json!({ "amenities": rows.into_iter().filter(|r| r.name.is_some())
                .map(|r| json!({"code": r.code, "icon": r.icon, "name": r.name, "description": r.description})).collect::<Vec<_>>() })
        }
        "seasonal_calendar" => {
            let rows = sqlx::query!(
                r#"SELECT c.code::text AS "code!", c.icon, c.cover_media_id, c.harvest_months,
                          COALESCE(NULLIF(t.name, ''), d.name) AS "name?", COALESCE(t.description, d.description) AS "description?"
                   FROM farm_crops c
                   LEFT JOIN farm_crop_translations t ON t.farm_crop_id = c.id AND t.locale = $1
                   LEFT JOIN farm_crop_translations d ON d.farm_crop_id = c.id AND d.locale = $2
                   WHERE c.is_published ORDER BY c.sort_order, c.code"#,
                locale,
                lang.fill()
            )
            .fetch_all(db)
            .await?;
            json!({
                "current_month": crate::camp_time::today(now).month(),
                "crops": rows.into_iter().filter(|r| r.name.is_some()).map(|r| json!({
                    "code": r.code, "name": r.name, "description": r.description, "icon": r.icon,
                    "cover_media_id": r.cover_media_id, "harvest_months": r.harvest_months })).collect::<Vec<_>>()
            })
        }
        // The preview only: the viewer loads the photos from GET /v1/sections/{id}/gallery.
        "gallery" => gallery::preview_data(state, b, lang).await?,
        "testimonials" => {
            // Same service as the reviews page and product pages (services::reviews::public).
            let product = str_of(s, "/product_id").and_then(|p| p.parse::<Uuid>().ok());
            let featured = s
                .get("featured_only")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let min = int_of(s, "/min_rating", 4).clamp(1, 5) as i16;
            let limit = int_of(s, "/limit", 6).clamp(1, 24);
            let q = crate::services::reviews::public::ListQuery {
                subject: Some(if product.is_some() { "product" } else { "camp" }.into()),
                product_id: product,
                featured,
                min_rating: Some(min),
                limit: Some(limit),
                ..Default::default()
            };
            let storage = state.media.storage();
            let page =
                crate::services::reviews::public::list(db, &state.cache, &storage, &q, lang.locale)
                    .await?;
            let settings = crate::services::reviews::settings::ReviewSettings::load(db).await?;
            let summary = crate::services::reviews::public::cached_summary(
                db,
                &state.cache,
                &settings,
                product,
            )
            .await?;
            if product.is_none() {
                // The camp's node comes from the one generator (and once per page, see `render`).
                ld.push(
                    crate::modules::reviews::camp_node(state, &settings, lang.locale, &summary)
                        .await?,
                );
            }
            json!({
                "summary": summary,
                "reviews": page.items,
                "google": crate::services::reviews::public::google_line(&settings),
                "policy_url": crate::services::reviews::public::policy_path(db, lang.locale).await?,
            })
        }
        "faq" => {
            let manual = str_of(s, "/source/mode") == Some("manual");
            let ids = ids_of(s.pointer("/source/ids"));
            let category =
                str_of(s, "/source/rule/category_id").and_then(|c| c.parse::<Uuid>().ok());
            let limit = int_of(s, "/source/rule/limit", 10).clamp(1, 24);
            let rows = sqlx::query!(
                r#"SELECT f.id, COALESCE(NULLIF(t.question, ''), d.question) AS "question?",
                          COALESCE(NULLIF(t.answer, ''), d.answer) AS "answer?"
                   FROM faqs f
                   LEFT JOIN faq_translations t ON t.faq_id = f.id AND t.locale = $1
                   LEFT JOIN faq_translations d ON d.faq_id = f.id AND d.locale = $2
                   WHERE f.is_published AND (CASE WHEN $3 THEN f.id = ANY($4) ELSE ($5::uuid IS NULL OR f.category_id = $5) END)
                   ORDER BY f.sort_order, f.id LIMIT $6"#,
                locale,
                lang.fill(),
                manual,
                &ids,
                category,
                if manual { 24 } else { limit }
            )
            .fetch_all(db)
            .await?;
            let faqs: Vec<Value> = rows
                .into_iter()
                .filter(|r| r.question.is_some() && r.answer.is_some())
                .map(|r| json!({"id": r.id, "question": r.question, "answer": r.answer}))
                .collect();
            let faqs = if manual {
                in_order(&ids, faqs, |v| {
                    v["id"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_default()
                })
            } else {
                faqs
            };
            if s.get("emit_schema")
                .and_then(Value::as_bool)
                .unwrap_or(true)
                && !faqs.is_empty()
            {
                ld.push(json!({
                    "@context": "https://schema.org",
                    "@type": "FAQPage",
                    "mainEntity": faqs.iter().map(|f| json!({
                        "@type": "Question", "name": f["question"],
                        "acceptedAnswer": { "@type": "Answer", "text": f["answer"] } })).collect::<Vec<_>>()
                }));
            }
            json!({ "faqs": faqs })
        }
        "map" => {
            let ids = ids_of(s.get("place_ids"));
            let rows = sqlx::query!(
                r#"SELECT p.id, p.kind, p.latitude::float8 AS "lat?", p.longitude::float8 AS "lng?",
                          p.distance_km::float8 AS "distance_km?", p.cover_media_id,
                          COALESCE(NULLIF(t.name, ''), d.name) AS "name?",
                          COALESCE(t.short_description, d.short_description) AS "description?"
                   FROM places p
                   LEFT JOIN place_translations t ON t.place_id = p.id AND t.locale = $2
                   LEFT JOIN place_translations d ON d.place_id = p.id AND d.locale = $3
                   WHERE p.id = ANY($1) AND p.is_published AND p.deleted_at IS NULL"#,
                &ids,
                locale,
                lang.fill()
            )
            .fetch_all(db)
            .await?;
            let places: Vec<Value> = rows
                .into_iter()
                .filter(|r| r.name.is_some())
                .map(|r| json!({"id": r.id, "kind": r.kind, "name": r.name, "description": r.description, "lat": r.lat,
                                "lng": r.lng, "distance_km": r.distance_km, "cover_media_id": r.cover_media_id}))
                .collect();
            let camp = public_settings(
                state,
                &["location.latitude", "location.longitude", "contact.address"],
            )
            .await?;
            let address = camp
                .get("contact.address")
                .and_then(|a| a.get(locale).or_else(|| a.get(lang.fill())))
                .cloned();
            json!({
                "places": in_order(&ids, places, |v| v["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or_default()),
                "camp": { "lat": camp.get("location.latitude"), "lng": camp.get("location.longitude"), "address": address }
            })
        }
        "contact" => {
            let c = public_settings(
                state,
                &[
                    "contact.email",
                    "contact.phone",
                    "contact.whatsapp",
                    "contact.address",
                ],
            )
            .await?;
            let address = c
                .get("contact.address")
                .and_then(|a| a.get(locale).or_else(|| a.get(lang.fill())))
                .cloned();
            json!({ "email": c.get("contact.email"), "phone": c.get("contact.phone"), "whatsapp": c.get("contact.whatsapp"), "address": address })
        }
        "posts_feed" => {
            let category = (str_of(s, "/source") == Some("category"))
                .then(|| str_of(s, "/category_id").and_then(|c| c.parse::<Uuid>().ok()))
                .flatten();
            let count = int_of(s, "/count", 3).clamp(3, 9);
            let prefix = lang.prefix(locale);
            let rows = sqlx::query!(
                r#"SELECT p.id, p.cover_media_id, r.published_at,
                          COALESCE(NULLIF(t.title, ''), d.title) AS "title?", COALESCE(t.slug, d.slug) AS "slug?",
                          COALESCE(t.excerpt, d.excerpt) AS "excerpt?"
                   FROM pages p
                   JOIN page_revisions r ON r.page_id = p.id AND r.status = 'published'
                   LEFT JOIN page_translations t ON t.page_id = p.id AND t.locale = $1
                   LEFT JOIN page_translations d ON d.page_id = p.id AND d.locale = $2
                   WHERE p.page_type = 'post' AND p.deleted_at IS NULL AND ($3::uuid IS NULL OR p.category_id = $3)
                   ORDER BY COALESCE(p.publish_at, r.published_at) DESC LIMIT $4"#,
                locale,
                lang.fill(),
                category,
                count
            )
            .fetch_all(db)
            .await?;
            json!({ "posts": rows.into_iter().filter(|r| r.slug.is_some()).map(|r| json!({
                "id": r.id, "title": r.title, "excerpt": r.excerpt, "cover_media_id": r.cover_media_id,
                "published_at": r.published_at, "href": format!("{prefix}/{}", r.slug.unwrap_or_default()) })).collect::<Vec<_>>() })
        }
        "hero" | "booking_search" => json!({}),
        _ => json!({}),
    };
    Ok((data, ld))
}

/// Redis memo of the availability status last shown for a shop product: a stock change that
/// keeps the status leaves cached pages alone (see `cache::PageCacheHandler`).
pub const SHOWN_AVAILABILITY_PREFIX: &str = "shop_shown:";

/// `shop_products`: the shop's own cards (the same [`listing`] as `GET /shop/products`), the
/// "view all" address (the rule's category, else the shop home) from the route registry, and
/// the shop status the cards follow. A closed shop: no products.
///
/// [`listing`]: crate::services::shop::catalog::listing
async fn shop_products(state: &AppState, s: &Value, lang: &Lang<'_>) -> AppResult<Value> {
    use crate::services::shop::{catalog, settings::ShopStatus};
    let settings = crate::modules::shop::public::shop_settings(state).await?;
    let status = serde_json::to_value(settings.status).unwrap_or(Value::Null);
    if settings.status == ShopStatus::Closed {
        return Ok(json!({ "products": [], "view_all_url": null, "shop_status": status }));
    }
    let mut q = catalog::ListQuery {
        section: true,
        ..Default::default()
    };
    let category = str_of(s, "/source/rule/category_id").and_then(|c| c.parse::<Uuid>().ok());
    if str_of(s, "/source/mode") == Some("manual") {
        let ids = ids_of(s.pointer("/source/ids"));
        q.per_page = Some(ids.len().clamp(1, 24) as i64);
        q.ids = Some(ids);
    } else {
        let flag = |k: &str, default: bool| {
            s.pointer(&format!("/source/rule/{k}"))
                .and_then(Value::as_bool)
                .unwrap_or(default)
        };
        q.category = category.map(|c| c.to_string());
        q.without_subcategories = !flag("include_subcategories", true);
        q.featured = flag("featured_only", false);
        q.in_stock = flag("in_stock_only", true);
        q.on_sale = flag("on_sale_only", false);
        q.sort = Some(
            match str_of(s, "/source/rule/sort").unwrap_or("featured") {
                // The category's manual order (pinned first): the listing's `manual` sort.
                "category_order" => "manual",
                other => other,
            }
            .to_string(),
        );
        q.per_page = Some(int_of(s, "/source/rule/limit", 8).clamp(1, 24));
    }
    let list = catalog::listing(state, &settings, &q, lang.locale).await?;
    let products: Vec<catalog::ProductCard> = list
        .data
        .into_iter()
        .filter(|c| !c.url.is_empty())
        .collect();
    for c in &products {
        state
            .cache
            .set_json(
                &format!("{SHOWN_AVAILABILITY_PREFIX}{}", c.id),
                &c.availability,
                Duration::from_secs(30 * 24 * 3600),
            )
            .await;
    }
    let mut conn = state.db.acquire().await?;
    let ctx = routes::Ctx::load(&mut conn, Utc::now()).await?;
    let view_all = match category.filter(|_| str_of(s, "/source/mode") != Some("manual")) {
        Some(c) => routes::path_for(&mut conn, &ctx, routes::SHOP_CATEGORY, c, lang.locale).await?,
        None => ctx.path(routes::LISTING_SHOP, lang.locale, ""),
    };
    Ok(json!({ "products": products, "view_all_url": view_all, "shop_status": status }))
}

/// `product_carousel` (v2: bookable kinds only): cards with their registry `url`. Shop products
/// (an older block, or hand-picked before v2) are skipped: they have their own section.
async fn products(state: &AppState, s: &Value, lang: &Lang<'_>) -> AppResult<Vec<ProductCard>> {
    let mut list = carousel_cards(state, s, lang).await?;
    let ctx = {
        let mut conn = state.db.acquire().await?;
        routes::Ctx::load(&mut conn, Utc::now()).await?
    };
    list.retain_mut(|c| {
        if c.kind == ProductKind::ShopProduct {
            return false;
        }
        c.url =
            routes::product_entity(c.kind.as_str()).and_then(|t| ctx.path(t, lang.locale, &c.slug));
        c.url.is_some()
    });
    Ok(list)
}

async fn carousel_cards(
    state: &AppState,
    s: &Value,
    lang: &Lang<'_>,
) -> AppResult<Vec<ProductCard>> {
    let locale = lang.locale;
    if str_of(s, "/source/mode") == Some("manual") {
        let ids = ids_of(s.pointer("/source/ids"));
        let found = cards(state, locale, None, false, Some(&ids)).await?;
        return Ok(in_order(&ids, found, |c| c.id));
    }
    let kind = str_of(s, "/source/rule/kind");
    if kind == Some("shop_product") {
        return Ok(vec![]);
    }
    let category = str_of(s, "/source/rule/category_id").and_then(|c| c.parse::<Uuid>().ok());
    let featured = s
        .pointer("/source/rule/featured_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sort = str_of(s, "/source/rule/sort").unwrap_or("sort_order");
    let limit = int_of(s, "/source/rule/limit", 6).clamp(1, 24) as usize;
    let ids = sqlx::query_scalar!(
        "SELECT p.id FROM products p
         WHERE p.status = 'published' AND p.deleted_at IS NULL AND ($1::text IS NULL OR p.kind = $1)
           AND (NOT $2 OR p.is_featured)
           AND ($3::uuid IS NULL OR EXISTS (SELECT 1 FROM product_categories pc WHERE pc.product_id = p.id AND pc.category_id = $3))
         ORDER BY CASE WHEN $4 = 'newest' THEN p.created_at END DESC NULLS LAST, p.sort_order, p.id",
        kind,
        featured,
        category,
        sort
    )
    .fetch_all(&state.db)
    .await?;
    let kind = kind.and_then(|k| ProductKind::ALL.iter().copied().find(|x| x.as_str() == k));
    let found = cards(state, locale, kind, featured, Some(&ids)).await?;
    let mut list = in_order(&ids, found, |c| c.id);
    match sort {
        "price_asc" => list.sort_by_key(|c| c.from_price_minor.unwrap_or(i64::MAX)),
        "rating" => list.sort_by(|a, b| {
            let r = |c: &ProductCard| c.rating.as_ref().map_or(0.0, |r| r.average);
            r(b).total_cmp(&r(a))
        }),
        _ => {}
    }
    list.truncate(limit);
    Ok(list)
}

/// Automatic offers (no code: codes are never published) active at `now`.
async fn promotions(
    state: &AppState,
    only: &[Uuid],
    lang: &Lang<'_>,
    now: DateTime<Utc>,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query!(
        r#"SELECT p.id, p.discount_type, p.discount_percent::float8 AS "discount_percent?", p.discount_amount_minor,
                  p.discount_free_nights, p.currency,
                  upper(p.booking_window) AS ends_at, p.stay_window::text AS stay_window,
                  COALESCE(NULLIF(t.name, ''), d.name) AS "name?", COALESCE(t.description, d.description) AS "description?"
           FROM promotions p
           LEFT JOIN promotion_translations t ON t.promotion_id = p.id AND t.locale = $1
           LEFT JOIN promotion_translations d ON d.promotion_id = p.id AND d.locale = $2
           WHERE p.is_active AND p.code IS NULL AND (p.booking_window IS NULL OR p.booking_window @> $3::timestamptz)
             AND (cardinality($4::uuid[]) = 0 OR p.id = ANY($4))
           ORDER BY ends_at NULLS LAST, p.id"#,
        lang.locale,
        lang.fill(),
        now,
        only
    )
    .fetch_all(&state.db)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|r| r.name.is_some())
        .map(|r| json!({"id": r.id, "name": r.name, "description": r.description, "discount_type": r.discount_type,
                        "discount_percent": r.discount_percent, "discount_amount_minor": r.discount_amount_minor,
                        "discount_free_nights": r.discount_free_nights, "currency": r.currency, "ends_at": r.ends_at,
                        "stay_window": r.stay_window}))
        .collect())
}

pub async fn public_settings(state: &AppState, keys: &[&str]) -> AppResult<HashMap<String, Value>> {
    let keys: Vec<String> = keys.iter().map(|k| (*k).to_string()).collect();
    Ok(sqlx::query!(
        "SELECT key, value FROM settings WHERE key = ANY($1) AND is_public",
        &keys
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .filter(|r| !r.value.is_null() && r.value != json!(""))
    .map(|r| (r.key, r.value))
    .collect())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, 1, h, 0, 0).unwrap()
    }

    fn block(period: Option<TsRange>) -> BlockDraft {
        serde_json::from_value(
            json!({"id": Uuid::now_v7(), "type": "rich_text", "active_period": period}),
        )
        .unwrap()
    }

    #[test]
    fn fallback_is_field_by_field() {
        let content = BTreeMap::from([
            (
                "fr".to_string(),
                json!({"title": "Titre", "subtitle": "Sous-titre", "eyebrow": "Avant"}),
            ),
            (
                "ar".to_string(),
                json!({"title": "عنوان", "subtitle": "  "}),
            ),
        ]);
        let all = vec!["fr".to_string(), "en".to_string(), "ar".to_string()];
        let lang = Lang {
            locale: "ar",
            default: "fr",
            all: &all,
            strict: false,
        };
        assert_eq!(
            localize(&content, &lang),
            json!({"title": "عنوان", "subtitle": "Sous-titre", "eyebrow": "Avant"})
        );
        let lang = Lang {
            locale: "en",
            default: "fr",
            all: &all,
            strict: false,
        };
        assert_eq!(localize(&content, &lang)["title"], json!("Titre"));
    }

    #[test]
    fn schedules_filter_sections_and_set_the_cache_lifetime() {
        let blocks = vec![block(None), block(Some(TsRange::new(at(12), at(14))))];
        assert_eq!(visible_blocks(&blocks, "fr", at(10)).len(), 1);
        assert_eq!(visible_blocks(&blocks, "fr", at(12)).len(), 2);
        assert_eq!(visible_blocks(&blocks, "fr", at(14)).len(), 1);
        assert_eq!(
            ttl_until_next_boundary(&blocks, at(11)),
            Duration::from_secs(3600)
        );
        assert_eq!(
            ttl_until_next_boundary(&blocks, at(13) - chrono::Duration::minutes(50)),
            Duration::from_secs(3600)
        );
        assert_eq!(
            ttl_until_next_boundary(&blocks, at(13) + chrono::Duration::minutes(30)),
            Duration::from_secs(1800)
        );
        assert_eq!(ttl_until_next_boundary(&blocks, at(15)), MAX_TTL);
        let mut hidden = block(None);
        hidden.hidden_locales = vec!["ar".into()];
        assert!(visible_blocks(&[hidden.clone()], "ar", at(10)).is_empty());
        assert_eq!(visible_blocks(&[hidden], "fr", at(10)).len(), 1);
    }
}
