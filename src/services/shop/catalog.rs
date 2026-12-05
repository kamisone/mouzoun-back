//! Public catalog reads: product list (filters, sort, facets, pages) and product page.
//! Only published shop products with at least one active variant are shown. Availability is a
//! status (`in_stock | low_stock | out_of_stock | backorder`); the exact quantity is shown only
//! below the low-stock threshold ("only 3 left").

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::inventory::{Availability, availability};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListQuery {
    /// Category slug (in the request locale) or id; its sub-categories are included.
    pub category: Option<String>,
    pub min_price: Option<i64>,
    pub max_price: Option<i64>,
    #[serde(default)]
    pub in_stock: bool,
    pub product_type: Option<String>,
    pub q: Option<String>,
    /// featured | newest | price_asc | price_desc | best_selling | name | manual. Absent (or
    /// `default`) in a category: the category's default sort, pinned products first.
    pub sort: Option<String>,
    /// Option value filter `code:value` (e.g. `size:500g`), repeatable via comma.
    pub options: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    /// Opaque cursor (the next page), same as `page`.
    pub cursor: Option<String>,
    /// Featured products only.
    #[serde(default)]
    pub featured: bool,
    /// Products with a compare-at price or an active automatic shop promotion.
    #[serde(default)]
    pub on_sale: bool,
    /// Hand-picked products, in this order (page-builder `shop_products` section).
    #[serde(skip)]
    pub ids: Option<Vec<Uuid>>,
    /// The category alone, without its subcategories.
    #[serde(skip)]
    pub without_subcategories: bool,
    /// Page-builder sections: only products inside their season and translated in the language
    /// (the card links to that language's page), and no facets.
    #[serde(skip)]
    pub section: bool,
}

/// `{average, count}` of approved reviews.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CardRating {
    pub average: f64,
    pub count: i64,
}

/// The shop's product card: the shop listing (`GET /shop/products`) and the page-builder
/// `shop_products` section both get it from [`listing`], so they never differ.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductCard {
    pub id: Uuid,
    /// Its page in the request language (route registry).
    pub url: String,
    pub slug: String,
    pub name: String,
    pub short_description: Option<String>,
    pub product_type: String,
    pub image_url: Option<String>,
    pub image_blurhash: Option<String>,
    pub price_min_minor: i64,
    pub price_max_minor: i64,
    pub compare_at_minor: Option<i64>,
    pub currency: String,
    pub availability: Availability,
    pub variant_count: i64,
    /// For "add to cart" from the card when there is a single variant.
    pub default_variant_id: Option<Uuid>,
    pub rating_avg: Option<f64>,
    pub rating_count: i64,
    pub is_featured: bool,
    /// Cover and second photo (media variants, blur-up, focal point, alt), set by [`listing`].
    pub cover: Option<crate::modules::pages::public::MediaView>,
    pub secondary_image: Option<crate::modules::pages::public::MediaView>,
    #[serde(skip)]
    pub cover_media_id: Option<Uuid>,
    #[serde(skip)]
    pub secondary_media_id: Option<Uuid>,
    /// Lowest active variant.
    pub price_minor: i64,
    pub compare_at_price_minor: Option<i64>,
    /// Variants have different prices ("à partir de").
    pub price_is_from: bool,
    /// `{amount_minor, unit}` of the lowest-priced variant (per kg, L or piece).
    pub unit_price: Option<Value>,
    /// Most units of the default variant one order line may take.
    pub max_quantity: i64,
    /// `sale`, `new` (published in the last 30 days), `seasonal`, `sold_out`.
    pub badges: Vec<String>,
    pub rating: Option<CardRating>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Facet {
    pub key: String,
    pub label: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProductList {
    pub data: Vec<ProductCard>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
    pub next_cursor: Option<String>,
    pub facets: Value,
    /// The sort applied (the category's default when the visitor chose none).
    pub sort: String,
}

fn page_of(q: &ListQuery) -> (i64, i64) {
    let per_page = q.per_page.unwrap_or(24).clamp(1, 60);
    let page = q
        .cursor
        .as_deref()
        .and_then(|c| c.strip_prefix('p'))
        .and_then(|n| n.parse().ok())
        .or(q.page)
        .unwrap_or(1)
        .max(1);
    (page, per_page)
}

/// A category listing: the category, its default sort, and it with its visible subcategories.
struct CategoryScope {
    root: Uuid,
    default_sort: String,
    ids: Vec<Uuid>,
}

/// Category from a slug or id (shop scope). Empty `ids` when it is hidden (inactive, or under an
/// inactive parent): its products are not listed through it.
async fn category_scope(
    conn: &mut PgConnection,
    key: &str,
    locale: &str,
) -> sqlx::Result<Option<CategoryScope>> {
    let root: Option<Uuid> = match key.parse::<Uuid>() {
        Ok(id) => Some(id),
        Err(_) => {
            sqlx::query_scalar!(
                "SELECT c.id FROM categories c JOIN category_translations t ON t.category_id = c.id
                 WHERE c.scope = 'shop' AND t.slug = $1 ORDER BY (t.locale = $2) DESC LIMIT 1",
                key,
                locale
            )
            .fetch_optional(&mut *conn)
            .await?
        }
    };
    let Some(root) = root else { return Ok(None) };
    let Some(default_sort) = sqlx::query_scalar!(
        "SELECT default_sort FROM categories WHERE id = $1 AND scope = 'shop'",
        root
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let ids = sqlx::query_scalar!(
        r#"SELECT id AS "id!" FROM shop_visible_categories() WHERE $1 = ANY(path)"#,
        root
    )
    .fetch_all(conn)
    .await?;
    Ok(Some(CategoryScope {
        root,
        default_sort,
        ids,
    }))
}

/// The availability status a card shows for one product (same rule as the listing), `None` when
/// the product is not listed (unpublished, no active variant...).
pub async fn availability_status(
    db: &sqlx::PgPool,
    product: Uuid,
) -> anyhow::Result<Option<Availability>> {
    let s = super::settings::load(db).await?;
    let mut conn = db.acquire().await?;
    let q = ListQuery {
        ids: Some(vec![product]),
        section: false,
        per_page: Some(1),
        ..Default::default()
    };
    let list = list(
        &mut conn,
        &q,
        "fr",
        s.low_stock_threshold,
        s.max_quantity_per_line,
        &|_| String::new(),
        Utc::now(),
    )
    .await?;
    Ok(list.data.first().map(|c| c.availability))
}

/// Shop product cards with their photos: the one function behind the shop listing and the
/// page-builder `shop_products` section.
pub async fn listing(
    state: &crate::state::AppState,
    settings: &super::settings::ShopSettings,
    q: &ListQuery,
    locale: &str,
) -> crate::error::AppResult<ProductList> {
    let mut conn = state.db.acquire().await?;
    let public_url = |k: &str| state.media.public_url(k);
    let mut out = list(
        &mut conn,
        q,
        locale,
        settings.low_stock_threshold,
        settings.max_quantity_per_line,
        &public_url,
        state.clock.now(),
    )
    .await?;
    let media: Vec<Uuid> = out
        .data
        .iter()
        .flat_map(|c| [c.cover_media_id, c.secondary_media_id])
        .flatten()
        .collect();
    if !media.is_empty() {
        let (default, all) = crate::modules::pages::service::locales(&mut conn).await?;
        let strict = crate::modules::i18n::locales::Locales::load(&mut conn)
            .await?
            .is_strict(locale);
        let lang = crate::modules::pages::public::Lang {
            locale,
            default: &default,
            all: &all,
            strict,
        };
        let views = crate::modules::pages::public::media_views(state, &media, &lang).await?;
        for c in &mut out.data {
            c.cover = c.cover_media_id.and_then(|m| views.get(&m).cloned());
            c.secondary_image = c.secondary_media_id.and_then(|m| views.get(&m).cloned());
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_lines)]
pub async fn list(
    conn: &mut PgConnection,
    q: &ListQuery,
    locale: &str,
    low_threshold: i64,
    max_per_line: i64,
    public_url: &(dyn Fn(&str) -> String + Sync),
    now: DateTime<Utc>,
) -> sqlx::Result<ProductList> {
    let (page, per_page) = page_of(q);
    let ctx = crate::modules::seo::routes::Ctx::load(conn, now).await?;
    let scope = match q.category.as_deref().filter(|c| !c.is_empty()) {
        Some(c) => match category_scope(conn, c, locale).await? {
            Some(s) if !s.ids.is_empty() => Some(s),
            _ => {
                return Ok(ProductList {
                    data: vec![],
                    total: 0,
                    page,
                    per_page,
                    next_cursor: None,
                    facets: json!({}),
                    sort: q.sort.clone().unwrap_or_default(),
                });
            }
        },
        None => None,
    };
    let categories = scope.as_ref().map(|s| {
        if q.without_subcategories {
            vec![s.root]
        } else {
            s.ids.clone()
        }
    });
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let option_filters: Vec<String> = q
        .options
        .as_deref()
        .map(|o| {
            o.split(',')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| s.contains(':'))
                .collect()
        })
        .unwrap_or_default();
    let chosen = q
        .sort
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "default");
    let sort = chosen
        .or(scope.as_ref().map(|s| s.default_sort.as_str()))
        .unwrap_or("featured")
        .to_string();
    // In a category, its pinned products come first unless the visitor picked a sort.
    let pinned_first = scope.is_some() && (chosen.is_none() || chosen == Some("manual"));
    let rows = sqlx::query!(
        r#"WITH base AS (
               SELECT p.id, p.is_featured, p.sort_order, p.published_at, p.created_at, sp.product_type,
                      COALESCE(t.name, d.name) AS name, COALESCE(t.slug, d.slug) AS slug,
                      COALESCE(t.short_description, d.short_description) AS short_description,
                      m.object_key AS image_key, m.variants AS image_variants, m.blurhash,
                      v.price_min, v.price_max, v.compare_at, v.variants, v.default_variant,
                      v.free_total, v.untracked, v.backorder,
                      (SELECT COALESCE(sum(oi.quantity), 0) FROM order_items oi JOIN orders o ON o.id = oi.order_id
                       WHERE oi.product_id = p.id AND o.status IN ('open', 'completed')) AS sold,
                      r.avg AS rating_avg, COALESCE(r.n, 0) AS rating_count,
                      rc.is_pinned AS pinned, rc.sort_order AS manual_order,
                      p.cover_media_id, sp.max_per_order, upper(sp.available_period) AS season_end,
                      (SELECT gi.media_id FROM gallery_items gi WHERE gi.gallery_id = p.gallery_id
                         AND gi.media_id IS DISTINCT FROM p.cover_media_id ORDER BY gi.sort_order LIMIT 1) AS second_media,
                      v.unit_quantity, v.unit_name,
                      EXISTS (SELECT 1 FROM promotions pr
                              WHERE pr.code IS NULL AND pr.is_active AND pr.scope IN ('shop', 'all')
                                AND (pr.booking_window IS NULL OR pr.booking_window @> $9::timestamptz)
                                AND (pr.applies_to_all
                                     OR EXISTS (SELECT 1 FROM promotion_products pp WHERE pp.promotion_id = pr.id AND pp.product_id = p.id)
                                     OR EXISTS (SELECT 1 FROM promotion_categories pcat JOIN product_categories xc ON xc.category_id = pcat.category_id
                                                WHERE pcat.promotion_id = pr.id AND xc.product_id = p.id))) AS promoted,
                      (SELECT min(x.sort_order) FROM product_categories x WHERE x.product_id = p.id AND x.category_id = ANY($2)) AS sub_order
               FROM products p
               LEFT JOIN product_categories rc ON rc.product_id = p.id AND rc.category_id = $13
               JOIN shop_products sp ON sp.product_id = p.id
               LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $1
               LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = content_fallback($1)
               LEFT JOIN media_assets m ON m.id = p.cover_media_id AND m.deleted_at IS NULL AND m.status = 'ready'
                    AND m.visibility = 'public'
               JOIN LATERAL (
                   SELECT min(pv.price_minor) AS price_min, max(pv.price_minor) AS price_max,
                          min(pv.compare_at_price_minor) AS compare_at, count(*) AS variants,
                          (array_agg(pv.id ORDER BY pv.is_default DESC, pv.sort_order))[1] AS default_variant,
                          (array_agg(pv.net_quantity ORDER BY pv.price_minor, pv.sort_order))[1] AS unit_quantity,
                          (array_agg(pv.net_unit ORDER BY pv.price_minor, pv.sort_order))[1] AS unit_name,
                          COALESCE(sum(GREATEST(lv.free, 0)) FILTER (WHERE pv.track_inventory), 0) AS free_total,
                          bool_or(NOT pv.track_inventory) AS untracked,
                          COALESCE(sum(lv.backorder) FILTER (WHERE pv.track_inventory), 0) AS backorder
                   FROM product_variants pv
                   LEFT JOIN LATERAL (
                       SELECT sum(l.on_hand - l.reserved) AS free, sum(l.backorder_limit) AS backorder
                       FROM inventory_levels l JOIN stock_locations s ON s.id = l.location_id
                       WHERE l.variant_id = pv.id AND s.is_active AND s.fulfills_online_orders AND (s.legal_entity_id IS NULL OR s.legal_entity_id = shop_entity_id())) lv ON true
                   WHERE pv.product_id = p.id AND pv.status = 'active' AND pv.deleted_at IS NULL
               ) v ON v.variants > 0
               LEFT JOIN LATERAL (SELECT avg(rating)::float8 AS avg, count(*) AS n FROM reviews
                                  WHERE product_id = p.id AND status = 'approved') r ON true
               WHERE p.kind = 'shop_product' AND p.status = 'published' AND p.deleted_at IS NULL
                 -- Strict locales (es, de): only what is published in that language.
                 AND (NOT locale_is_strict($1) OR t.published_at IS NOT NULL)
                 AND (sp.available_period IS NULL OR upper(sp.available_period) IS NULL OR upper(sp.available_period) > $9)
                 AND ($2::uuid[] IS NULL OR EXISTS (SELECT 1 FROM product_categories pc WHERE pc.product_id = p.id AND pc.category_id = ANY($2)))
                 AND ($3::text IS NULL OR sp.product_type = $3)
                 AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM product_translations st WHERE st.product_id = p.id
                        AND (st.search_vector @@ websearch_to_tsquery('simple', $4) OR st.name ILIKE '%' || $4 || '%')))
                 AND (cardinality($10::text[]) = 0 OR EXISTS (
                        SELECT 1 FROM product_variants fv JOIN product_variant_option_values pvo ON pvo.variant_id = fv.id
                        JOIN product_options o ON o.id = pvo.option_id JOIN product_option_values ov ON ov.id = pvo.option_value_id
                        WHERE fv.product_id = p.id AND fv.status = 'active' AND fv.deleted_at IS NULL
                          AND lower(o.code::text || ':' || ov.code::text) = ANY($10)))
                 AND (NOT $15 OR p.is_featured)
                 AND ($16::uuid[] IS NULL OR p.id = ANY($16))
                 AND (NOT $18 OR ((sp.available_period IS NULL OR lower(sp.available_period) IS NULL OR lower(sp.available_period) <= $9)
                                  AND t.slug IS NOT NULL))
           )
           SELECT id AS "id!", is_featured AS "is_featured!", product_type AS "product_type!", name AS "name!", slug AS "slug!",
                  short_description AS "short_description?", image_key AS "image_key?", image_variants AS "image_variants?", blurhash AS "blurhash?", price_min AS "price_min!", price_max AS "price_max!", compare_at AS "compare_at?",
                  variants AS "variants!", default_variant AS "default_variant?", free_total::bigint AS "free_total!", COALESCE(untracked, false) AS "untracked!",
                  backorder::bigint AS "backorder!", rating_avg AS "rating_avg?", rating_count AS "rating_count!", count(*) OVER () AS "total!",
                  cover_media_id AS "cover_media_id?", second_media AS "second_media?", max_per_order AS "max_per_order?",
                  season_end AS "season_end?", unit_quantity AS "unit_quantity?", unit_name AS "unit_name?", promoted AS "promoted!",
                  published_at AS "published_at?"
           FROM base
           WHERE ($5::bigint IS NULL OR price_max >= $5) AND ($6::bigint IS NULL OR price_min <= $6)
             AND (NOT $7 OR untracked OR free_total + backorder > 0)
             AND (NOT $17 OR compare_at IS NOT NULL OR promoted)
           ORDER BY
             CASE WHEN $16::uuid[] IS NOT NULL THEN array_position($16, id) END ASC,
             CASE WHEN $14 THEN COALESCE(pinned, false) END DESC,
             CASE WHEN $8 = 'manual' THEN manual_order END ASC,
             CASE WHEN $8 = 'manual' THEN sub_order END ASC,
             CASE WHEN $8 = 'name' THEN name END ASC,
             CASE WHEN $8 = 'price_asc' THEN price_min END ASC,
             CASE WHEN $8 = 'price_desc' THEN price_max END DESC,
             CASE WHEN $8 = 'newest' THEN COALESCE(published_at, created_at) END DESC,
             CASE WHEN $8 = 'best_selling' THEN sold END DESC,
             CASE WHEN $8 = 'featured' THEN is_featured END DESC,
             sort_order, name, id
           LIMIT $11 OFFSET $12"#,
        locale,
        categories.as_deref(),
        q.product_type.as_deref(),
        search,
        q.min_price,
        q.max_price,
        q.in_stock,
        sort,
        now,
        &option_filters,
        per_page,
        (page - 1) * per_page,
        scope.as_ref().map(|s| s.root),
        pinned_first,
        q.featured,
        q.ids.as_deref(),
        q.on_sale,
        q.section
    )
    .fetch_all(&mut *conn)
    .await?;
    let total = rows.first().map_or(0, |r| r.total);
    let data: Vec<ProductCard> = rows
        .into_iter()
        .map(|r| {
            let available = if r.untracked {
                Availability::InStock
            } else {
                availability(r.free_total, r.backorder, low_threshold)
            };
            let line_max = r
                .max_per_order
                .map_or(max_per_line, |m| i64::from(m).min(max_per_line));
            let mut badges = vec![];
            if r.compare_at.is_some() || r.promoted {
                badges.push("sale".to_string());
            }
            if r.published_at
                .is_some_and(|t| now - t < chrono::Duration::days(30))
            {
                badges.push("new".to_string());
            }
            if r.season_end.is_some() {
                badges.push("seasonal".to_string());
            }
            if available == Availability::OutOfStock {
                badges.push("sold_out".to_string());
            }
            let url = ctx
                .path(crate::modules::seo::routes::SHOP_PRODUCT, locale, &r.slug)
                .unwrap_or_default();
            ProductCard {
                id: r.id,
                url,
                slug: r.slug,
                name: r.name,
                short_description: r.short_description,
                product_type: r.product_type,
                image_url: r.image_key.as_deref().map(|k| {
                    public_url(&crate::modules::media::resolve::display_key(
                        k,
                        &r.image_variants.clone().unwrap_or_default(),
                        640,
                    ))
                }),
                image_blurhash: r.blurhash,
                price_min_minor: r.price_min,
                price_max_minor: r.price_max,
                compare_at_minor: r.compare_at,
                currency: "EUR".into(),
                availability: available,
                variant_count: r.variants,
                default_variant_id: (r.variants == 1).then_some(r.default_variant).flatten(),
                rating_avg: r.rating_avg,
                rating_count: r.rating_count,
                is_featured: r.is_featured,
                cover: None,
                secondary_image: None,
                cover_media_id: r.cover_media_id,
                secondary_media_id: r.second_media,
                price_minor: r.price_min,
                compare_at_price_minor: r.compare_at,
                price_is_from: r.price_max > r.price_min,
                unit_price: unit_price(r.price_min, r.unit_quantity, r.unit_name.as_deref()),
                max_quantity: if r.untracked {
                    line_max
                } else {
                    line_max.min((r.free_total + r.backorder).max(0))
                },
                badges,
                rating: r.rating_avg.map(|average| CardRating {
                    average: (average * 10.0).round() / 10.0,
                    count: r.rating_count,
                }),
            }
        })
        .collect();
    let facets = if q.section {
        json!({})
    } else {
        facets(conn, locale).await?
    };
    Ok(ProductList {
        next_cursor: (page * per_page < total).then(|| format!("p{}", page + 1)),
        data,
        total,
        page,
        per_page,
        facets,
        sort,
    })
}

/// Counts per category (with its subcategories; categories shown in menus only) and per option
/// value over the published catalogue.
async fn facets(conn: &mut PgConnection, locale: &str) -> sqlx::Result<Value> {
    let categories = sqlx::query!(
        r#"WITH vis AS (SELECT * FROM shop_visible_categories()),
           counts AS (
               SELECT a.id, count(DISTINCT pc.product_id) AS n
               FROM vis a JOIN vis d ON a.id = ANY(d.path)
               JOIN product_categories pc ON pc.category_id = d.id
               JOIN products p ON p.id = pc.product_id AND p.kind = 'shop_product' AND p.status = 'published' AND p.deleted_at IS NULL
               GROUP BY a.id)
           SELECT c.id, c.parent_id, COALESCE(t.name, d.name) AS "name!", COALESCE(t.slug, d.slug) AS "slug!",
                  COALESCE(n.n, 0) AS "count!"
           FROM vis v JOIN categories c ON c.id = v.id
           LEFT JOIN counts n ON n.id = c.id
           LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $1
           LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = content_fallback($1)
           WHERE v.in_menu AND (NOT locale_is_strict($1) OR t.published_at IS NOT NULL)
           ORDER BY c.sort_order, 3"#,
        locale
    )
    .fetch_all(&mut *conn)
    .await?;
    let options = sqlx::query!(
        r#"SELECT o.code::text AS "option!", ov.code::text AS "value!",
                  COALESCE(ot.name, o.code::text) AS "option_label!", COALESCE(vt.label, ov.code::text) AS "label!",
                  count(DISTINCT v.product_id) AS "count!"
           FROM product_variant_option_values pvo
           JOIN product_variants v ON v.id = pvo.variant_id AND v.status = 'active' AND v.deleted_at IS NULL
           JOIN products p ON p.id = v.product_id AND p.status = 'published' AND p.deleted_at IS NULL
           JOIN product_options o ON o.id = pvo.option_id
           JOIN product_option_values ov ON ov.id = pvo.option_value_id
           LEFT JOIN product_option_translations ot ON ot.option_id = o.id AND ot.locale = $1
           LEFT JOIN product_option_value_translations vt ON vt.option_value_id = ov.id AND vt.locale = $1
           GROUP BY 1, 2, 3, 4 ORDER BY 1, 2"#,
        locale
    )
    .fetch_all(conn)
    .await?;
    Ok(json!({
        "categories": categories.iter().map(|c| json!({ "id": c.id, "parent_id": c.parent_id, "name": c.name, "slug": c.slug, "count": c.count })).collect::<Vec<_>>(),
        "options": options.iter().map(|o| json!({ "key": format!("{}:{}", o.option, o.value), "option": o.option_label, "label": o.label, "count": o.count })).collect::<Vec<_>>(),
    }))
}

#[derive(Debug, Clone, Serialize)]
pub struct VariantView {
    pub id: Uuid,
    pub sku: String,
    pub barcode: Option<String>,
    pub is_default: bool,
    pub price_minor: i64,
    pub compare_at_price_minor: Option<i64>,
    /// Lowest price of the 30 days before the current price (the reference of a reduction).
    pub reference_price_minor: Option<i64>,
    pub country_of_origin: Option<String>,
    /// Price per kg / L / piece when the net quantity is known.
    pub unit_price: Option<Value>,
    pub net_quantity: Option<Decimal>,
    pub net_unit: Option<String>,
    pub weight_grams: i32,
    pub availability: Availability,
    /// Only below the low-stock threshold.
    pub quantity_left: Option<i64>,
    pub max_quantity: i64,
    /// `{option_code: value_code}`.
    pub options: HashMap<String, String>,
    pub media: Vec<Value>,
}

/// Unit price (`€24.00 / kg`) from a price and a net quantity.
pub fn unit_price(
    price_minor: i64,
    net_quantity: Option<Decimal>,
    unit: Option<&str>,
) -> Option<Value> {
    let q = net_quantity?;
    if q <= Decimal::ZERO {
        return None;
    }
    let (per, base) = match unit? {
        "g" => (q / Decimal::from(1000), "kg"),
        "kg" => (q, "kg"),
        "ml" => (q / Decimal::from(1000), "l"),
        "l" => (q, "l"),
        "piece" => (q, "piece"),
        _ => return None,
    };
    let amount = (Decimal::from(price_minor) / per).round();
    Some(json!({ "amount_minor": amount.to_string().parse::<i64>().unwrap_or(0), "unit": base }))
}

#[allow(clippy::too_many_lines)]
pub async fn detail(
    conn: &mut PgConnection,
    slug: &str,
    locale: &str,
    low_threshold: i64,
    max_per_line: i64,
    public_url: &(dyn Fn(&str) -> String + Sync),
) -> sqlx::Result<Option<Value>> {
    let Some(p) = sqlx::query!(
        r#"SELECT p.id, p.cover_media_id, p.gallery_id, p.is_featured,
                  sp.product_type, sp.is_perishable, sp.withdrawal_exemption, sp.allergens, sp.nutrition, sp.shelf_life_days,
                  sp.max_per_order, sp.option_count, sp.track_lots,
                  lower(sp.available_period) AS available_from, upper(sp.available_period) AS available_until,
                  COALESCE(t.name, d.name) AS "name!", COALESCE(t.slug, d.slug) AS "slug!",
                  COALESCE(t.subtitle, d.subtitle) AS subtitle, COALESCE(t.short_description, d.short_description) AS short_description,
                  COALESCE(t.description, d.description) AS description, COALESCE(t.seo_title, d.seo_title) AS seo_title,
                  COALESCE(t.seo_description, d.seo_description) AS seo_description,
                  st.ingredients, st.storage_instructions, st.usage_tips, st.origin_story, st.producer_name, st.legal_notice,
                  sp.origin_place_id, sp.farm_crop_id
           FROM product_translations tt
           JOIN products p ON p.id = tt.product_id
           JOIN shop_products sp ON sp.product_id = p.id
           LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $2
           LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = content_fallback($2)
           LEFT JOIN LATERAL (SELECT * FROM shop_product_translations s
                              WHERE s.product_id = p.id AND (NOT locale_is_strict($2) OR s.locale = $2)
                              ORDER BY (s.locale = $2) DESC, (s.locale = content_fallback($2)) DESC LIMIT 1) st ON true
           WHERE tt.slug = $1 AND p.kind = 'shop_product' AND p.status = 'published' AND p.deleted_at IS NULL
             AND (NOT locale_is_strict($2) OR t.published_at IS NOT NULL)
           ORDER BY (tt.locale = $2) DESC LIMIT 1"#,
        slug,
        locale
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };

    let options = sqlx::query!(
        r#"SELECT o.id, o.code::text AS "code!", COALESCE(ot.name, od.name, o.code::text) AS "name!", o.display_type,
                  (SELECT code::text FROM product_option_values WHERE id = o.default_value_id) AS default_value,
                  COALESCE(jsonb_agg(jsonb_build_object('code', v.code::text, 'label', COALESCE(vt.label, vd.label, v.code::text),
                                    'swatch_url', COALESCE(sm.object_key, lm.object_key),
                                    'swatch_variants', COALESCE(sm.variants, lm.variants), 'swatch_color', v.swatch_color)
                                    ORDER BY v.sort_order, v.code)
                           FILTER (WHERE v.id IS NOT NULL), '[]') AS "values!"
           FROM product_options o
           LEFT JOIN product_option_translations ot ON ot.option_id = o.id AND ot.locale = $2
           LEFT JOIN product_option_translations od ON od.option_id = o.id AND od.locale = content_fallback($2)
           LEFT JOIN product_option_values v ON v.option_id = o.id
           LEFT JOIN product_option_value_translations vt ON vt.option_value_id = v.id AND vt.locale = $2
           LEFT JOIN product_option_value_translations vd ON vd.option_value_id = v.id AND vd.locale = content_fallback($2)
           LEFT JOIN media_assets sm ON sm.id = v.swatch_media_id AND sm.deleted_at IS NULL AND sm.status = 'ready'
                AND sm.visibility = 'public'
           -- A library value's picture when the product has none of its own.
           LEFT JOIN variation_values lv ON lv.id = v.variation_value_id
           LEFT JOIN media_assets lm ON lm.id = lv.swatch_media_id AND lm.deleted_at IS NULL AND lm.status = 'ready'
                AND lm.visibility = 'public'
           WHERE o.product_id = $1 GROUP BY o.id, ot.name, od.name ORDER BY o.sort_order, o.code"#,
        p.id,
        locale
    )
    .fetch_all(&mut *conn)
    .await?;
    let options: Vec<Value> = options
        .into_iter()
        .map(|o| {
            let mut values = o.values;
            if let Some(arr) = values.as_array_mut() {
                for v in arr {
                    if let Some(key) = v["swatch_url"].as_str().map(str::to_string) {
                        let key =
                            crate::modules::media::resolve::thumb_key(&key, &v["swatch_variants"]);
                        v["swatch_url"] = json!(public_url(&key));
                    }
                    if let Some(map) = v.as_object_mut() {
                        map.remove("swatch_variants");
                    }
                }
            }
            json!({ "code": o.code, "name": o.name, "display_type": o.display_type, "default_value": o.default_value, "values": values })
        })
        .collect();

    let variants = sqlx::query!(
        r#"SELECT v.id, v.sku::text AS "sku!", v.barcode, v.is_default, v.price_minor, v.compare_at_price_minor,
                  variant_reference_price(v.id) AS reference_price_minor, v.country_of_origin::text AS country_of_origin,
                  v.net_quantity, v.net_unit, v.weight_grams, v.track_inventory, v.low_stock_threshold,
                  COALESCE((SELECT sum(l.on_hand - l.reserved) FROM inventory_levels l JOIN stock_locations s ON s.id = l.location_id
                            WHERE l.variant_id = v.id AND s.is_active AND s.fulfills_online_orders AND (s.legal_entity_id IS NULL OR s.legal_entity_id = shop_entity_id())), 0)::bigint AS "free!",
                  COALESCE((SELECT sum(l.backorder_limit) FROM inventory_levels l JOIN stock_locations s ON s.id = l.location_id
                            WHERE l.variant_id = v.id AND s.is_active AND s.fulfills_online_orders AND (s.legal_entity_id IS NULL OR s.legal_entity_id = shop_entity_id())), 0)::bigint AS "backorder!",
                  COALESCE((SELECT jsonb_object_agg(o.code::text, ov.code::text) FROM product_variant_option_values pvo
                            JOIN product_options o ON o.id = pvo.option_id JOIN product_option_values ov ON ov.id = pvo.option_value_id
                            WHERE pvo.variant_id = v.id), '{}') AS "options!",
                  COALESCE((SELECT jsonb_agg(jsonb_build_object('key', m.object_key, 'variants', m.variants) ORDER BY vm.sort_order)
                            FROM product_variant_media vm
                            JOIN media_assets m ON m.id = vm.media_id AND m.deleted_at IS NULL AND m.status = 'ready'
                                 AND m.visibility = 'public'
                            WHERE vm.variant_id = v.id), '[]') AS "media!",
                  cm.object_key AS "cover_key?", cm.variants AS "cover_variants?"
           FROM product_variants v LEFT JOIN media_assets cm ON cm.id = v.cover_media_id AND cm.deleted_at IS NULL
                AND cm.status = 'ready' AND cm.visibility = 'public'
           WHERE v.product_id = $1 AND v.status = 'active' AND v.deleted_at IS NULL
           ORDER BY v.sort_order, v.sku"#,
        p.id
    )
    .fetch_all(&mut *conn)
    .await?;
    let max_qty = p
        .max_per_order
        .map_or(max_per_line, |m| i64::from(m).min(max_per_line));
    let variants: Vec<VariantView> = variants
        .into_iter()
        .map(|v| {
            let threshold = v.low_stock_threshold.map_or(low_threshold, i64::from);
            let avail = if v.track_inventory {
                availability(v.free, v.backorder, threshold)
            } else {
                Availability::InStock
            };
            let shown = |key: &str, variants: &Value| {
                json!({ "url": public_url(&crate::modules::media::resolve::display_key(key, variants, 960)) })
            };
            let mut media: Vec<Value> = v
                .cover_key
                .iter()
                .map(|k| shown(k, v.cover_variants.as_ref().unwrap_or(&Value::Null)))
                .collect();
            media.extend(v.media.as_array().into_iter().flatten().filter_map(|m| {
                Some(shown(m["key"].as_str()?, &m["variants"]))
            }));
            VariantView {
                id: v.id,
                sku: v.sku,
                barcode: v.barcode,
                is_default: v.is_default,
                price_minor: v.price_minor,
                compare_at_price_minor: v.compare_at_price_minor,
                reference_price_minor: v.reference_price_minor,
                country_of_origin: v.country_of_origin,
                unit_price: unit_price(v.price_minor, v.net_quantity, v.net_unit.as_deref()),
                net_quantity: v.net_quantity,
                net_unit: v.net_unit,
                weight_grams: v.weight_grams,
                availability: avail,
                quantity_left: (v.track_inventory && avail == Availability::LowStock)
                    .then_some(v.free),
                max_quantity: if v.track_inventory {
                    max_qty.min((v.free + v.backorder).max(0))
                } else {
                    max_qty
                },
                options: serde_json::from_value(v.options).unwrap_or_default(),
                media,
            }
        })
        .collect();
    if variants.is_empty() {
        return Ok(None);
    }

    let gallery: Vec<Value> = sqlx::query!(
        r#"SELECT m.object_key, m.variants, m.blurhash, m.dominant_color, m.focal_x, m.focal_y, m.width, m.height,
                  (SELECT alt_text FROM media_asset_translations mt WHERE mt.media_asset_id = m.id AND mt.locale = $3) AS alt
           FROM media_assets m
           WHERE m.deleted_at IS NULL AND m.status = 'ready' AND m.visibility = 'public'
             AND (m.id = $1 OR m.id IN (SELECT media_id FROM gallery_items WHERE gallery_id = $2))
           ORDER BY (m.id = $1) DESC, (SELECT sort_order FROM gallery_items gi WHERE gi.gallery_id = $2 AND gi.media_id = m.id)"#,
        p.cover_media_id,
        p.gallery_id,
        locale
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|m| {
        let (srcset_avif, srcset_webp) = crate::modules::media::resolve::srcsets(&m.variants, public_url);
        json!({ "url": public_url(&crate::modules::media::resolve::display_key(&m.object_key, &m.variants, 1600)),
                "srcset_avif": srcset_avif, "srcset_webp": srcset_webp, "dominant_color": m.dominant_color,
                "blurhash": m.blurhash, "focal_x": m.focal_x, "focal_y": m.focal_y,
                "width": m.width, "height": m.height, "alt": m.alt })
    })
    .collect();

    let origin = match p.origin_place_id {
        Some(id) => sqlx::query!(
            r#"SELECT COALESCE(t.name, d.name) AS "name!", COALESCE(t.slug, d.slug) AS "slug!", pl.is_published
               FROM places pl
               LEFT JOIN place_translations t ON t.place_id = pl.id AND t.locale = $2
               LEFT JOIN place_translations d ON d.place_id = pl.id AND d.locale = content_fallback($2)
               WHERE pl.id = $1 AND pl.deleted_at IS NULL"#,
            id,
            locale
        )
        .fetch_optional(&mut *conn)
        .await?
        .map(|o| json!({ "name": o.name, "slug": o.is_published.then_some(o.slug) })),
        None => None,
    };
    let crop = match p.farm_crop_id {
        Some(id) => sqlx::query!(
            r#"SELECT COALESCE(t.name, d.name, c.code::text) AS "name!", c.harvest_months FROM farm_crops c
               LEFT JOIN farm_crop_translations t ON t.farm_crop_id = c.id AND t.locale = $2
               LEFT JOIN farm_crop_translations d ON d.farm_crop_id = c.id AND d.locale = content_fallback($2)
               WHERE c.id = $1"#,
            id,
            locale
        )
        .fetch_optional(&mut *conn)
        .await?
        .map(|c| json!({ "name": c.name, "harvest_months": c.harvest_months })),
        None => None,
    };
    let reviews = sqlx::query!(
        r#"SELECT avg(rating)::float8 AS avg, count(*) AS "count!",
                  COALESCE(jsonb_agg(jsonb_build_object('author', author_name, 'rating', rating, 'title', title, 'body', body,
                           'verified', order_id IS NOT NULL, 'date', created_at) ORDER BY created_at DESC)
                           FILTER (WHERE rn <= 6), '[]') AS "latest!"
           FROM (SELECT *, row_number() OVER (ORDER BY created_at DESC) AS rn FROM reviews WHERE product_id = $1 AND status = 'approved') r"#,
        p.id
    )
    .fetch_one(&mut *conn)
    .await?;
    let related = sqlx::query!(
        r#"SELECT p.id, COALESCE(t.name, d.name) AS "name!", COALESCE(t.slug, d.slug) AS "slug!", m.object_key AS "image_key?",
                  m.variants AS "image_variants?",
                  (SELECT min(price_minor) FROM product_variants v WHERE v.product_id = p.id AND v.status = 'active' AND v.deleted_at IS NULL) AS price_min
           FROM related_products r JOIN products p ON p.id = r.related_product_id
           LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $2
           LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = content_fallback($2)
           LEFT JOIN media_assets m ON m.id = p.cover_media_id AND m.deleted_at IS NULL AND m.status = 'ready'
                AND m.visibility = 'public'
           WHERE r.product_id = $1 AND p.status = 'published' AND p.deleted_at IS NULL
             AND (NOT locale_is_strict($2) OR t.published_at IS NOT NULL)
           ORDER BY r.sort_order LIMIT 8"#,
        p.id,
        locale
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|r| {
        let image = r.image_key.as_deref().map(|k| {
            public_url(&crate::modules::media::resolve::display_key(
                k,
                r.image_variants.as_ref().unwrap_or(&Value::Null),
                640,
            ))
        });
        json!({ "id": r.id, "name": r.name, "slug": r.slug, "image_url": image, "price_min_minor": r.price_min })
    })
    .collect::<Vec<_>>();
    let slugs: HashMap<String, String> = sqlx::query!(
        "SELECT t.locale, t.slug FROM product_translations t JOIN locales l ON l.code = t.locale
         WHERE t.product_id = $1 AND l.is_public AND (l.publish_mode = 'fallback' OR t.published_at IS NOT NULL)",
        p.id
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|r| (r.locale, r.slug))
    .collect();
    // Visible categories, the primary one first.
    let categories = sqlx::query!(
        r#"SELECT c.id, COALESCE(t.name, d.name) AS "name!", COALESCE(t.slug, d.slug) AS "slug!", pc.is_primary
           FROM product_categories pc JOIN categories c ON c.id = pc.category_id AND c.scope = 'shop'
           JOIN shop_visible_categories() v ON v.id = c.id
           LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $2
           LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = content_fallback($2)
           WHERE pc.product_id = $1 AND (NOT locale_is_strict($2) OR t.published_at IS NOT NULL)
           ORDER BY pc.is_primary DESC, v.depth DESC, c.sort_order"#,
        p.id,
        locale
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|c| json!({ "id": c.id, "name": c.name, "slug": c.slug, "is_primary": c.is_primary }))
    .collect::<Vec<_>>();
    // Breadcrumbs: from the root down to the primary category (or the deepest visible one).
    let breadcrumbs = sqlx::query!(
        r#"WITH prim AS (
               SELECT v.path FROM product_categories pc JOIN shop_visible_categories() v ON v.id = pc.category_id
               WHERE pc.product_id = $1 ORDER BY pc.is_primary DESC, v.depth DESC LIMIT 1)
           SELECT c.id, COALESCE(t.name, d.name) AS "name!", COALESCE(t.slug, d.slug) AS "slug!"
           FROM prim, unnest(prim.path) WITH ORDINALITY AS u(id, n)
           JOIN categories c ON c.id = u.id
           LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $2
           LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = content_fallback($2)
           WHERE NOT locale_is_strict($2) OR t.published_at IS NOT NULL
           ORDER BY u.n"#,
        p.id,
        locale
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|c| json!({ "id": c.id, "name": c.name, "slug": c.slug }))
    .collect::<Vec<_>>();

    Ok(Some(json!({
        "id": p.id,
        "name": p.name,
        "slug": p.slug,
        "subtitle": p.subtitle,
        "short_description": p.short_description,
        "description": p.description,
        "seo": { "title": p.seo_title, "description": p.seo_description },
        "product_type": p.product_type,
        "is_featured": p.is_featured,
        "categories": categories,
        "breadcrumbs": breadcrumbs,
        "currency": "EUR",
        "options": options,
        "variants": variants,
        "gallery": gallery,
        "food": {
            "is_perishable": p.is_perishable,
            "withdrawal_exemption": p.withdrawal_exemption,
            "allergens": p.allergens,
            "nutrition": p.nutrition,
            "shelf_life_days": p.shelf_life_days,
            "lot_tracked": p.track_lots,
            "ingredients": p.ingredients,
            "storage_instructions": p.storage_instructions,
            "usage_tips": p.usage_tips,
            "origin_story": p.origin_story,
            "producer_name": p.producer_name,
            "legal_notice": p.legal_notice,
        },
        "season": { "from": p.available_from, "until": p.available_until },
        "origin_place": origin,
        "crop": crop,
        "reviews": { "average": reviews.avg, "count": reviews.count, "latest": reviews.latest },
        "related": related,
        "slugs": slugs,
        "max_quantity": max_qty,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn unit_prices_are_per_kg_or_litre() {
        assert_eq!(
            unit_price(1200, Some(Decimal::from(500)), Some("g")).unwrap()["amount_minor"],
            2400
        );
        assert_eq!(
            unit_price(1800, Some(Decimal::from_str("0.75").unwrap()), Some("l")).unwrap()["amount_minor"],
            2400
        );
        assert_eq!(unit_price(1800, None, Some("l")), None);
    }
}
