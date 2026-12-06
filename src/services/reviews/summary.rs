//! `review_summaries`: the one read model of ratings (count, average, histogram, sub-ratings,
//! photos) used by the public API, the page builder, product pages and the JSON-LD.
//!
//! Rebuilt by [`rebuild`] in the same transaction as any change that affects it (publication,
//! rejection, edit, deletion, photo moderation). Counted: approved reviews without an incentive
//! disclosure (an incentivised review is listed with its disclosure, never in the stars).

use sqlx::PgConnection;
use uuid::Uuid;

/// Recomputes the summary of one subject: the camp (`None`) or a product.
pub async fn rebuild(conn: &mut PgConnection, product_id: Option<Uuid>) -> sqlx::Result<()> {
    let subject = if product_id.is_some() {
        "product"
    } else {
        "camp"
    };
    sqlx::query!(
        r#"WITH r AS (
               SELECT id, rating, sub_ratings, published_at FROM reviews
               WHERE status = 'approved' AND incentive_disclosure IS NULL
                 AND subject_type = $1 AND product_id IS NOT DISTINCT FROM $2
           ),
           subs AS (
               SELECT s.key, round(avg(s.value::numeric), 2) AS avg, count(*) AS n
               FROM r, jsonb_each_text(r.sub_ratings) AS s (key, value)
               WHERE s.value ~ '^[1-5]$'
               GROUP BY s.key
           )
           INSERT INTO review_summaries (subject_type, product_id, review_count, rating_avg, rating_histogram,
                                         sub_rating_avgs, photo_count, last_published_at, updated_at)
           SELECT $1, $2, count(*), round(avg(r.rating), 2),
                  ARRAY[count(*) FILTER (WHERE rating = 1), count(*) FILTER (WHERE rating = 2),
                        count(*) FILTER (WHERE rating = 3), count(*) FILTER (WHERE rating = 4),
                        count(*) FILTER (WHERE rating = 5)]::int[],
                  COALESCE((SELECT jsonb_object_agg(key, jsonb_build_object('avg', avg, 'count', n)) FROM subs), '{}'),
                  (SELECT count(*) FROM review_media m JOIN r r2 ON r2.id = m.review_id WHERE m.status = 'approved'),
                  max(r.published_at), now()
           FROM r
           ON CONFLICT (subject_type, product_id) DO UPDATE SET
               review_count = EXCLUDED.review_count, rating_avg = EXCLUDED.rating_avg,
               rating_histogram = EXCLUDED.rating_histogram, sub_rating_avgs = EXCLUDED.sub_rating_avgs,
               photo_count = EXCLUDED.photo_count, last_published_at = EXCLUDED.last_published_at,
               updated_at = now()"#,
        subject,
        product_id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Rebuilds the summaries of every subject the given reviews belong to.
pub async fn rebuild_for_reviews(conn: &mut PgConnection, review_ids: &[Uuid]) -> sqlx::Result<()> {
    let subjects = sqlx::query_scalar!(
        "SELECT DISTINCT product_id FROM reviews WHERE id = ANY($1)",
        review_ids
    )
    .fetch_all(&mut *conn)
    .await?;
    for product_id in subjects {
        rebuild(conn, product_id).await?;
    }
    Ok(())
}
