//! What the public sees: the rating summary of a subject (from `review_summaries`) and the
//! published reviews, cached in Redis under `reviews:` (dropped by `review.updated` and settings
//! changes, `services::cache_invalidation`). One service for the reviews page, product pages,
//! listing cards and page-builder sections.
//!
//! Never returned: emails, full names, booking references, IP data, moderation notes.

use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::settings::{CriterionScope, ReviewSettings};
use crate::{
    infra::{cache::Cache, storage::SharedStorage},
    modules::media::resolve,
    services::cache_invalidation::REVIEWS_PREFIX,
};

pub const PAGE_SIZE: i64 = 10;
const TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CriterionAvg {
    pub code: String,
    pub average: f64,
    pub count: i64,
}

/// The rating summary of the camp or of one product.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Summary {
    pub subject: String,
    pub product_id: Option<Uuid>,
    pub count: i64,
    /// One decimal, `None` without reviews.
    pub average: Option<f64>,
    /// Number of 1★ … 5★ reviews.
    pub histogram: [i64; 5],
    /// Only criteria answered at least `reviews.min_count_for_criteria` times.
    pub criteria: Vec<CriterionAvg>,
    pub photo_count: i64,
    /// At least `reviews.min_count_to_display` reviews: stars, badges and JSON-LD are shown.
    pub displayable: bool,
}

pub fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// The summary of the camp (`None`) or a product, from the read model.
pub async fn summary(
    conn: &mut PgConnection,
    settings: &ReviewSettings,
    product_id: Option<Uuid>,
    scope: CriterionScope,
) -> sqlx::Result<Summary> {
    let row = sqlx::query!(
        r#"SELECT review_count, rating_avg::float8 AS "avg?", rating_histogram, sub_rating_avgs, photo_count
           FROM review_summaries
           WHERE subject_type = $1 AND product_id IS NOT DISTINCT FROM $2"#,
        if product_id.is_some() { "product" } else { "camp" },
        product_id
    )
    .fetch_optional(conn)
    .await?;
    let mut s = Summary {
        subject: if product_id.is_some() {
            "product"
        } else {
            "camp"
        }
        .into(),
        product_id,
        count: 0,
        average: None,
        histogram: [0; 5],
        criteria: vec![],
        photo_count: 0,
        displayable: false,
    };
    if let Some(r) = row {
        s.count = i64::from(r.review_count);
        s.average = r.avg.filter(|_| r.review_count > 0).map(round1);
        for (i, n) in r.rating_histogram.iter().take(5).enumerate() {
            s.histogram[i] = i64::from(*n);
        }
        s.photo_count = i64::from(r.photo_count);
        for code in settings.criteria_for(scope) {
            let Some(c) = r.sub_rating_avgs.get(code) else {
                continue;
            };
            let count = c.get("count").and_then(Value::as_i64).unwrap_or(0);
            let avg = c.get("avg").and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            });
            if let Some(avg) = avg.filter(|_| count >= settings.min_count_for_criteria) {
                s.criteria.push(CriterionAvg {
                    code: code.to_string(),
                    average: round1(avg),
                    count,
                });
            }
        }
    }
    s.displayable = s.count > 0 && s.count >= settings.min_count_to_display;
    Ok(s)
}

/// Criteria scope of a subject.
pub async fn scope_of(
    conn: &mut PgConnection,
    product_id: Option<Uuid>,
) -> sqlx::Result<CriterionScope> {
    let Some(id) = product_id else {
        return Ok(CriterionScope::Camp);
    };
    let kind = sqlx::query_scalar!("SELECT kind FROM products WHERE id = $1", id)
        .fetch_optional(conn)
        .await?;
    Ok(kind
        .as_deref()
        .and_then(CriterionScope::of_product_kind)
        .unwrap_or(CriterionScope::Camp))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Photo {
    pub id: Uuid,
    pub url: String,
    pub srcset: String,
    pub square_url: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
    pub alt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply {
    pub body: String,
    pub date: DateTime<Utc>,
    pub locale: Option<String>,
}

/// A published review as the site shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub id: Uuid,
    pub subject: String,
    pub product_id: Option<Uuid>,
    /// The product's name in the page language (lists mixing subjects).
    pub product_name: Option<String>,
    pub display_name: String,
    pub country: Option<String>,
    pub traveller_type: Option<String>,
    pub rating: i16,
    pub sub_ratings: Value,
    pub title: Option<String>,
    pub body: Option<String>,
    /// The language it was written in.
    pub locale: String,
    /// Linked to a booking or an order.
    pub verified: bool,
    /// `website` or `manual` (never another site).
    pub source: String,
    /// `YYYY-MM` of the stay or purchase.
    pub experience_month: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub photos: Vec<Photo>,
    pub reply: Option<Reply>,
    /// Shown on the review; such a review is never counted nor marked up.
    pub incentive_disclosure: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct ListQuery {
    /// `camp`, `product` or absent (everything: the reviews page).
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub product_id: Option<Uuid>,
    /// `recent` (default), `highest`, `lowest`, `photos`.
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub rating: Option<i16>,
    /// Only this language.
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub page: Option<i64>,
    /// Page-builder `testimonials`: featured reviews only.
    #[serde(skip)]
    pub featured: bool,
    /// Page-builder `testimonials`: at least this rating.
    #[serde(skip)]
    pub min_rating: Option<i16>,
    /// Page-builder `testimonials`: page size.
    #[serde(skip)]
    pub limit: Option<i64>,
}

impl ListQuery {
    fn sort(&self) -> &str {
        match self.sort.as_deref() {
            Some(s @ ("highest" | "lowest" | "photos")) => s,
            _ => "recent",
        }
    }
    fn page(&self) -> i64 {
        self.page.unwrap_or(1).clamp(1, 10_000)
    }
    fn subject(&self) -> Option<&str> {
        match (self.subject.as_deref(), self.product_id) {
            (_, Some(_)) => Some("product"),
            (Some(s @ ("camp" | "product")), None) => Some(s),
            _ => None,
        }
    }
    /// A language code (`fr`, `pt-BR`), anything else ignored.
    fn lang(&self) -> Option<&str> {
        self.lang.as_deref().filter(|l| {
            (2..=8).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
        })
    }
    fn cache_key(&self, kind: &str, locale: &str) -> String {
        format!(
            "{REVIEWS_PREFIX}{kind}:{}:{}:{locale}:{}:{}:{}:{}:{}:{}:{}",
            self.subject().unwrap_or("all"),
            self.product_id.map(|p| p.to_string()).unwrap_or_default(),
            self.sort(),
            self.rating.filter(|r| (1..=5).contains(r)).unwrap_or(0),
            self.lang().unwrap_or(""),
            self.page(),
            self.featured,
            self.min_rating.unwrap_or(0),
            self.limit.unwrap_or(PAGE_SIZE),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<Item>,
    pub page: i64,
    pub pages: i64,
    pub total: i64,
    /// Languages present (for the "Toutes les langues / Français..." filter).
    pub languages: Vec<String>,
}

fn month(d: Option<NaiveDate>) -> Option<String> {
    d.map(|d| format!("{:04}-{:02}", d.year(), d.month()))
}

/// Published reviews, 10 per page. With no language filter, reviews written in the page language
/// come first ("recent" sort), then the others with their language chip.
pub async fn list(
    pool: &PgPool,
    cache: &Cache,
    storage: &SharedStorage,
    q: &ListQuery,
    locale: &str,
) -> sqlx::Result<Page> {
    let key = q.cache_key("list", locale);
    if let Some(page) = cache.get_json::<Page>(&key).await {
        return Ok(page);
    }
    let size = q.limit.unwrap_or(PAGE_SIZE).clamp(1, 24);
    let page = q.page();
    let sort = q.sort();
    let subject = q.subject();
    let rows = sqlx::query!(
        r#"SELECT r.id, r.subject_type, r.product_id, COALESCE(NULLIF(t.name, ''), d.name) AS product_name,
                  r.display_name, r.author_country, r.traveller_type, r.rating, r.sub_ratings, r.title, r.body,
                  r.locale, r.verified AS "verified!", r.source, r.experience_date, r.published_at,
                  r.reply_body, COALESCE(r.reply_updated_at, r.replied_at) AS reply_date, r.reply_locale,
                  r.incentive_disclosure, count(*) OVER () AS "total!"
           FROM reviews r
           LEFT JOIN product_translations t ON t.product_id = r.product_id AND t.locale = $1
           LEFT JOIN product_translations d ON d.product_id = r.product_id
                AND d.locale = (SELECT code FROM locales WHERE is_default)
           WHERE r.status = 'approved'
             AND ($2::text IS NULL OR r.subject_type = $2)
             AND ($3::uuid IS NULL OR r.product_id = $3)
             AND ($4::int2 IS NULL OR r.rating = $4)
             AND ($5::text IS NULL OR r.locale = $5)
             AND (NOT $6 OR (r.is_featured AND r.body IS NOT NULL))
             AND ($7::int2 IS NULL OR r.rating >= $7)
           ORDER BY
             (CASE WHEN $8 = 'photos' THEN EXISTS (SELECT 1 FROM review_media m WHERE m.review_id = r.id AND m.status = 'approved') ELSE false END) DESC,
             (CASE WHEN $8 = 'highest' THEN r.rating ELSE 0 END) DESC,
             (CASE WHEN $8 = 'lowest' THEN r.rating ELSE 0 END) ASC,
             (CASE WHEN $5::text IS NULL THEN r.locale = $1 ELSE false END) DESC,
             r.published_at DESC, r.id DESC
           LIMIT $9 OFFSET $10"#,
        locale,
        subject,
        q.product_id,
        q.rating.filter(|r| (1..=5).contains(r)),
        q.lang(),
        q.featured,
        q.min_rating,
        sort,
        size,
        (page - 1) * size,
    )
    .fetch_all(pool)
    .await?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    let languages = sqlx::query_scalar!(
        r#"SELECT DISTINCT locale AS "locale!" FROM reviews
           WHERE status = 'approved' AND ($1::text IS NULL OR subject_type = $1)
             AND ($2::uuid IS NULL OR product_id = $2)
           ORDER BY 1"#,
        subject,
        q.product_id
    )
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let photos = photos_of(pool, cache, storage, &ids, locale).await?;
    let items = rows
        .into_iter()
        .map(|r| {
            let alt = |i: usize| {
                super::texts::photo_alt(&r.display_name, r.experience_date, &r.locale, i)
            };
            Item {
                photos: photos
                    .get(&r.id)
                    .map(|ps| {
                        ps.iter()
                            .enumerate()
                            .map(|(i, p)| Photo {
                                alt: if p.alt.is_empty() {
                                    alt(i)
                                } else {
                                    p.alt.clone()
                                },
                                ..p.clone()
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                id: r.id,
                subject: r.subject_type,
                product_id: r.product_id,
                product_name: r.product_name,
                display_name: r.display_name,
                country: r.author_country.map(|c| c.trim().to_string()),
                traveller_type: r.traveller_type,
                rating: r.rating,
                sub_ratings: r.sub_ratings,
                title: r.title,
                body: r.body,
                locale: r.locale,
                verified: r.verified,
                source: r.source,
                experience_month: month(r.experience_date),
                published_at: r.published_at,
                reply: match (r.reply_body, r.reply_date) {
                    (Some(body), Some(date)) => Some(Reply {
                        body,
                        date,
                        locale: r.reply_locale,
                    }),
                    _ => None,
                },
                incentive_disclosure: r.incentive_disclosure,
            }
        })
        .collect();
    let result = Page {
        items,
        page,
        pages: (total + size - 1) / size,
        total,
        languages,
    };
    cache.set_json(&key, &result, TTL).await;
    Ok(result)
}

/// Approved photos (public files) of the given reviews, in their order.
async fn photos_of(
    pool: &PgPool,
    cache: &Cache,
    storage: &SharedStorage,
    review_ids: &[Uuid],
    locale: &str,
) -> sqlx::Result<HashMap<Uuid, Vec<Photo>>> {
    if review_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query!(
        "SELECT m.review_id, m.media_id FROM review_media m
         JOIN media_assets a ON a.id = m.media_id
         WHERE m.review_id = ANY($1) AND m.status = 'approved'
           AND a.visibility = 'public' AND a.status = 'ready' AND a.deleted_at IS NULL
         ORDER BY m.review_id, m.sort_order, m.created_at",
        review_ids
    )
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.media_id).collect();
    let resolved = resolve::resolve(pool, cache, storage, &ids, locale).await?;
    let mut out: HashMap<Uuid, Vec<Photo>> = HashMap::new();
    for r in rows {
        let Some(m) = resolved.get(&r.media_id) else {
            continue;
        };
        out.entry(r.review_id).or_default().push(Photo {
            id: m.id,
            url: m.url.clone(),
            srcset: m.srcset.clone(),
            square_url: m.square_url.clone(),
            width: m.width,
            height: m.height,
            blurhash: m.blurhash.clone(),
            alt: m.alt.clone().unwrap_or_default(),
        });
    }
    Ok(out)
}

/// The Google Business Profile line of `ReviewSummary` ("4,9 ★ sur Google · 212 avis (au …)"):
/// typed by the owner, labelled as Google's, never merged with ours nor marked up.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleLine {
    pub profile_url: Option<String>,
    pub rating: Option<f64>,
    pub count: Option<i64>,
    pub updated_on: Option<NaiveDate>,
}

pub fn google_line(settings: &ReviewSettings) -> Option<GoogleLine> {
    let g = &settings.google;
    if !g.show_link {
        return None;
    }
    let profile = g.profile_url.clone().filter(|u| !u.is_empty());
    profile.as_ref()?;
    Some(GoogleLine {
        profile_url: profile,
        rating: g.rating,
        count: g.count,
        updated_on: g.updated_on,
    })
}

/// `GET /public/reviews/summary`: the summary, cached.
pub async fn cached_summary(
    pool: &PgPool,
    cache: &Cache,
    settings: &ReviewSettings,
    product_id: Option<Uuid>,
) -> sqlx::Result<Summary> {
    let key = format!(
        "{REVIEWS_PREFIX}summary:{}",
        product_id
            .map(|p| p.to_string())
            .unwrap_or_else(|| "camp".into())
    );
    if let Some(s) = cache.get_json::<Summary>(&key).await {
        return Ok(s);
    }
    let mut conn = pool.acquire().await?;
    let scope = scope_of(&mut conn, product_id).await?;
    let s = summary(&mut conn, settings, product_id, scope).await?;
    cache.set_json(&key, &s, TTL).await;
    Ok(s)
}

/// The reviews block of a product page: its summary, the camp's when the product has too few
/// reviews ("Avis sur le camp"), the first page of reviews and the review part of its JSON-LD.
/// Rendered server-side with the page, so the markup matches what is visible.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductBlock {
    pub summary: Summary,
    pub camp: Option<Summary>,
    pub page: Page,
    /// `{aggregateRating, review}` to merge into the page's `Product` node (empty below the
    /// threshold).
    pub json_ld: Value,
    pub google: Option<GoogleLine>,
    pub policy_url: String,
}

pub async fn product_block(
    pool: &PgPool,
    cache: &Cache,
    storage: &SharedStorage,
    product_id: Uuid,
    locale: &str,
) -> sqlx::Result<ProductBlock> {
    let settings = ReviewSettings::load(pool).await?;
    let summary = cached_summary(pool, cache, &settings, Some(product_id)).await?;
    let camp = if summary.displayable {
        None
    } else {
        Some(cached_summary(pool, cache, &settings, None).await?)
    };
    let q = ListQuery {
        product_id: Some(product_id),
        ..ListQuery::default()
    };
    let page = list(pool, cache, storage, &q, locale).await?;
    let json_ld = super::jsonld::product_fragment(&summary, &page.items);
    let policy_url = policy_path(pool, locale).await?;
    Ok(ProductBlock {
        summary,
        camp,
        page,
        json_ld,
        google: google_line(&settings),
        policy_url,
    })
}

/// "Comment nous recueillons les avis" in `locale` (path only).
pub async fn policy_path(pool: &PgPool, locale: &str) -> sqlx::Result<String> {
    let active = crate::services::email::templates::active_locales(pool).await?;
    let default = crate::services::email::templates::resolve_locale(&[], &active);
    super::emails::policy_url(pool, "", locale, &default).await
}

/// Stars of listing cards: `(average, count)` of each product meeting the display threshold.
pub async fn card_ratings(
    conn: &mut PgConnection,
    product_ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, (f64, i64)>> {
    let min = ReviewSettings::load(&mut *conn).await?.min_count_to_display;
    Ok(sqlx::query!(
        r#"SELECT product_id AS "product_id!", rating_avg::float8 AS "avg!", review_count
           FROM review_summaries
           WHERE subject_type = 'product' AND product_id = ANY($1) AND review_count >= GREATEST($2, 1)
             AND rating_avg IS NOT NULL"#,
        product_ids,
        min as i32
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|r| (r.product_id, (round1(r.avg), i64::from(r.review_count))))
    .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_keys_follow_every_parameter() {
        let a = ListQuery::default().cache_key("list", "fr");
        let b = ListQuery {
            sort: Some("lowest".into()),
            ..ListQuery::default()
        }
        .cache_key("list", "fr");
        assert_ne!(a, b);
        assert_ne!(a, ListQuery::default().cache_key("list", "en"));
        assert!(a.starts_with("reviews:"));
        // Unknown sorts fall back to the default (no unbounded key space).
        let c = ListQuery {
            sort: Some("x".repeat(500)),
            ..ListQuery::default()
        };
        assert_eq!(c.cache_key("list", "fr"), a);
    }
}
