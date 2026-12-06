//! Demo guest reviews (development only): about 25 reviews over the past 18 months on the camp, the
//! Khaïma nomade, the quad ride, the M'ssici village visit and the Medjool dates; texts in the five
//! languages; some with sub-ratings, replies or (placeholder) photos; 4 waiting for moderation,
//! 2 rejected with their reason, 1 collected at the camp, 1 open report. Each verified review has
//! its completed booking (or order) and request; more finished stays carry requests in every other
//! status. Authors are "Exemple A.", "Exemple B."... with `@example.com` addresses. Also installs
//! the reviews policy page. Never in production.

use anyhow::{Context, bail};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use mouzoun_api::{
    db::reviews::RejectionReason,
    modules::pages::registry::SectionRegistry,
    services::{reviews, shop::launch},
};

#[derive(Clone, Copy, PartialEq)]
enum Subject {
    Camp,
    Tent,
    Quad,
    Village,
    Dates,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Published,
    Pending,
    Rejected(&'static str),
    Manual,
}

/// (subject, locale, rating, title, body, days ago, state, sub-ratings, reply, photo slug).
type Demo = (
    Subject,
    &'static str,
    i16,
    &'static str,
    &'static str,
    i64,
    State,
    &'static [(&'static str, i16)],
    Option<&'static str>,
    Option<&'static str>,
);

use State::*;
use Subject::*;

const DEMO: &[Demo] = &[
    (
        Camp,
        "fr",
        5,
        "Une nuit sous les étoiles",
        "Accueil chaleureux, thé à l'arrivée et un ciel incroyable. Le dîner sous la tente était délicieux.",
        20,
        Published,
        &[
            ("cleanliness", 5),
            ("welcome", 5),
            ("location", 5),
            ("food", 5),
        ],
        Some("Merci beaucoup ! Au plaisir de vous revoir au camp."),
        Some("hero-dunes"),
    ),
    (
        Camp,
        "en",
        4,
        "Peaceful and authentic",
        "Lovely hosts and a quiet camp. The showers could be warmer in winter, but we would come back.",
        45,
        Published,
        &[("cleanliness", 4), ("welcome", 5), ("comfort", 3)],
        Some("Thank you! We are adding a second solar water heater this season."),
        None,
    ),
    (
        Camp,
        "ar",
        5,
        "تجربة رائعة",
        "استقبال جميل وهدوء تام. الطعام لذيذ والفريق لطيف جدًا.",
        70,
        Published,
        &[],
        None,
        None,
    ),
    (
        Camp,
        "es",
        4,
        "Muy recomendable",
        "El campamento es sencillo y acogedor. La puesta de sol desde la duna es inolvidable.",
        110,
        Published,
        &[],
        None,
        None,
    ),
    (
        Camp,
        "de",
        3,
        "Schön, aber abgelegen",
        "Die Lage ist traumhaft, die Anfahrt über die Piste aber lang. Das Essen war gut.",
        160,
        Published,
        &[("location", 3), ("food", 4), ("value", 3)],
        Some("Danke für Ihr Feedback! Wir bieten einen Transfer im 4x4 ab Rissani an."),
        None,
    ),
    (
        Camp,
        "fr",
        2,
        "Déçus par le bruit",
        "Un groupe a fait du bruit tard dans la nuit, personne n'est intervenu. Dommage, le lieu est beau.",
        230,
        Published,
        &[],
        Some(
            "Nous sommes désolés pour cette nuit. Nous avons depuis fixé des heures de calme affichées dans chaque tente.",
        ),
        None,
    ),
    (
        Camp,
        "en",
        5,
        "Best part of our trip",
        "Everything was simple and genuine. Hassan's stories by the fire were the highlight.",
        300,
        Published,
        &[],
        None,
        None,
    ),
    (
        Camp,
        "fr",
        5,
        "Livre d'or",
        "Merci pour ces deux nuits magiques, on reviendra avec les enfants !",
        400,
        Manual,
        &[],
        None,
        None,
    ),
    (
        Tent,
        "fr",
        5,
        "Tente très confortable",
        "Grand lit, couvertures épaisses, prise pour recharger. Parfait.",
        30,
        Published,
        &[("comfort", 5), ("cleanliness", 5), ("value", 4)],
        None,
        Some("nomad-tent"),
    ),
    (
        Tent,
        "en",
        4,
        "Cosy tent",
        "Warm blankets and a good bed. Bring a torch for the walk to the showers.",
        95,
        Published,
        &[("comfort", 4), ("value", 4)],
        None,
        None,
    ),
    (
        Tent,
        "de",
        5,
        "Wie im Märchen",
        "Die Khaïma ist liebevoll eingerichtet und sehr sauber.",
        140,
        Published,
        &[],
        None,
        None,
    ),
    (
        Tent,
        "es",
        3,
        "Correcta",
        "La tienda está bien, pero hacía frío por la noche en enero.",
        260,
        Published,
        &[],
        Some("¡Gracias! En invierno ahora dejamos mantas extra en cada tienda."),
        None,
    ),
    (
        Tent,
        "ar",
        4,
        "خيمة مريحة",
        "الخيمة نظيفة ومريحة والسرير جيد.",
        330,
        Published,
        &[],
        None,
        None,
    ),
    (
        Quad,
        "fr",
        5,
        "Sensations garanties",
        "Guide prudent et sympa, paysages magnifiques. Une heure qui passe trop vite !",
        25,
        Published,
        &[("guide", 5), ("organisation", 5), ("value", 4)],
        None,
        None,
    ),
    (
        Quad,
        "en",
        4,
        "Fun ride",
        "Great fun in the dunes. Goggles were provided, which helped with the sand.",
        120,
        Published,
        &[],
        None,
        None,
    ),
    (
        Quad,
        "de",
        2,
        "Zu kurz",
        "Wir haben lange gewartet und die Fahrt war kürzer als angekündigt.",
        200,
        Published,
        &[],
        None,
        None,
    ),
    (
        Village,
        "fr",
        5,
        "Une belle rencontre",
        "Visite passionnante du village de M'ssici, le thé chez l'habitant était un moment fort.",
        60,
        Published,
        &[("guide", 5), ("organisation", 4)],
        None,
        Some("ksar"),
    ),
    (
        Village,
        "es",
        5,
        "Auténtico",
        "Aprendimos mucho sobre la vida en el oasis. Guía excelente.",
        180,
        Published,
        &[],
        None,
        None,
    ),
    (
        Village,
        "ar",
        4,
        "زيارة جميلة",
        "زيارة ممتعة وشرح وافٍ عن تاريخ القرية.",
        380,
        Published,
        &[],
        None,
        None,
    ),
    (
        Dates,
        "fr",
        5,
        "Dattes délicieuses",
        "Moelleuses et parfumées, bien emballées. On recommande.",
        50,
        Published,
        &[("quality", 5), ("value", 4)],
        None,
        None,
    ),
    (
        Dates,
        "de",
        4,
        "Sehr lecker",
        "Gute Qualität, die Lieferung hat etwas gedauert.",
        210,
        Published,
        &[],
        None,
        None,
    ),
    // Waiting for moderation (one with a photo).
    (
        Camp,
        "en",
        1,
        "Not as described",
        "Our tent was not the one we booked and nobody answered our messages.",
        3,
        Pending,
        &[],
        None,
        Some("camp"),
    ),
    (
        Tent,
        "fr",
        4,
        "Très bien",
        "Bonne nuit, petit-déjeuner copieux.",
        2,
        Pending,
        &[],
        None,
        None,
    ),
    (
        Quad,
        "es",
        5,
        "Genial",
        "Una experiencia increíble con amigos.",
        1,
        Pending,
        &[],
        None,
        None,
    ),
    (
        Village,
        "de",
        3,
        "Interessant",
        "Schöner Rundgang, aber sehr heiß am Mittag.",
        1,
        Pending,
        &[],
        None,
        None,
    ),
    // Rejected, with their reason.
    (
        Camp,
        "fr",
        4,
        "Super séjour",
        "Appelez Youssef au 06 12 34 56 78 pour réserver moins cher !",
        90,
        Rejected("personal_data"),
        &[],
        None,
        None,
    ),
    (
        Quad,
        "en",
        5,
        "Cheap quad tours",
        "Visit www.example.com for cheaper quad tours in Merzouga!",
        150,
        Rejected("spam"),
        &[],
        None,
        None,
    ),
];

/// Requests without a review, one per remaining status.
const OTHER_REQUESTS: &[(&str, i64)] = &[
    ("scheduled", 0),
    ("sent", 2),
    ("reminded", 8),
    ("opened", 4),
    ("expired", 75),
    ("cancelled", 12),
    ("suppressed", 6),
    ("bounced", 9),
];

async fn product(pool: &PgPool, s: Subject) -> anyhow::Result<Option<Uuid>> {
    let q = match s {
        Camp => return Ok(None),
        Tent => "SELECT id FROM products WHERE sku = 'NOMAD-TENT'",
        Quad => "SELECT id FROM products WHERE sku = 'QUAD-1H'",
        Village => "SELECT id FROM products WHERE sku = 'VILLAGE-VISIT'",
        Dates => {
            "SELECT p.id FROM products p JOIN product_translations t ON t.product_id = p.id
             WHERE t.locale = 'fr' AND t.slug = 'dattes-medjool'"
        }
    };
    Ok(Some(
        sqlx::query_scalar(q)
            .fetch_optional(pool)
            .await?
            .with_context(|| format!("demo product for reviews ({q})"))?,
    ))
}

fn letter(i: usize) -> char {
    (b'A' + (i % 26) as u8) as char
}

fn random_hash() -> Vec<u8> {
    let mut v = Uuid::new_v4().as_bytes().to_vec();
    v.extend_from_slice(Uuid::new_v4().as_bytes());
    v
}

async fn customer(pool: &PgPool, i: usize, locale: &str) -> anyhow::Result<(Uuid, String)> {
    let email = format!("exemple.{}@example.com", i + 1);
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO customers (email, first_name, last_name, preferred_locale, country_code)
         VALUES ($1, 'Exemple', $2, $3, 'FR') RETURNING id",
    )
    .bind(&email)
    .bind(format!("{}emo", letter(i)))
    .bind(locale)
    .fetch_one(pool)
    .await?;
    Ok((id, email))
}

/// A completed booking of `product` (or a camp stay in the Khaïma) that ended on `end`.
async fn stay(
    pool: &PgPool,
    n: usize,
    customer: Uuid,
    locale: &str,
    end: NaiveDate,
    item: Uuid,
    kind: &str,
) -> anyhow::Result<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO bookings (reference, customer_id, status, locale, currency, arrival_date, departure_date, adults,
                               total_minor, amount_paid_minor, checked_out_at)
         VALUES ($1, $2, 'completed', $3, 'EUR', $4, $5, 2, 18000, 18000, $5::date + time '11:00')
         RETURNING id",
    )
    .bind(format!("MZ-{}-{:06}", end.format("%y"), 990_000 + n))
    .bind(customer)
    .bind(locale)
    .bind(end - Duration::days(2))
    .bind(end)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "INSERT INTO booking_items (booking_id, product_id, product_kind, quantity) VALUES ($1, $2, $3, 1)",
    )
    .bind(id)
    .bind(item)
    .bind(kind)
    .execute(pool)
    .await?;
    Ok(id)
}

/// A completed, delivered order of one box of dates.
async fn order(
    pool: &PgPool,
    n: usize,
    customer: Uuid,
    email: &str,
    locale: &str,
    at: DateTime<Utc>,
    product: Uuid,
) -> anyhow::Result<Uuid> {
    let (variant, sku): (Uuid, String) = sqlx::query_as(
        "SELECT id, sku FROM product_variants WHERE product_id = $1 AND deleted_at IS NULL ORDER BY is_default DESC LIMIT 1",
    )
    .bind(product)
    .fetch_one(pool)
    .await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO orders (number, customer_id, email, locale, currency, fulfillment_method, channel, status,
                             payment_status, fulfillment_status, subtotal_minor, total_minor, amount_paid_minor,
                             placed_at, completed_at)
         VALUES ($1, $2, $3, $4, 'EUR', 'shipping', 'admin', 'completed', 'paid', 'fulfilled', 1490, 1490, 1490, $5, $5)
         RETURNING id",
    )
    .bind(format!("MZS-{}-{:06}", at.format("%y"), 990_000 + n))
    .bind(customer)
    .bind(email)
    .bind(locale)
    .bind(at)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "INSERT INTO order_items (order_id, variant_id, product_id, sku, quantity, unit_price_minor, subtotal_minor,
                                  total_minor, fulfilled_quantity)
         VALUES ($1, $2, $3, $4, 1, 1490, 1490, 1490, 1)",
    )
    .bind(id)
    .bind(variant)
    .bind(product)
    .bind(sku)
    .execute(pool)
    .await?;
    Ok(id)
}

#[allow(clippy::too_many_arguments)]
async fn request(
    pool: &PgPool,
    booking: Option<Uuid>,
    order: Option<Uuid>,
    customer: Uuid,
    email: &str,
    locale: &str,
    status: &str,
    ended: DateTime<Utc>,
    products: &[Uuid],
) -> anyhow::Result<Uuid> {
    let sent = ended + Duration::hours(20);
    let past = |s: &[&str]| s.contains(&status);
    Ok(sqlx::query_scalar(
        "INSERT INTO review_requests (booking_id, order_id, customer_id, email, locale, token_hash, product_ids, status,
                                      scheduled_for, sent_at, reminder_due_at, reminded_at, opened_at, completed_at,
                                      expires_at, cancel_reason, experience_ended_at, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18) RETURNING id",
    )
    .bind(booking)
    .bind(order)
    .bind(customer)
    .bind(email)
    .bind(locale)
    .bind(random_hash())
    .bind(products)
    .bind(status)
    .bind(sent)
    .bind(past(&["sent", "reminded", "opened", "completed", "expired", "bounced"]).then_some(sent))
    .bind(past(&["sent", "opened", "reminded"]).then_some(sent + Duration::days(5)))
    .bind(past(&["reminded"]).then_some(sent + Duration::days(5)))
    .bind(past(&["opened", "completed"]).then_some(sent + Duration::hours(3)))
    .bind(past(&["completed"]).then_some(sent + Duration::hours(4)))
    .bind(sent + Duration::days(60))
    .bind(match status {
        "cancelled" => Some("refunded"),
        _ => None,
    })
    .bind(ended)
    .bind(ended)
    .fetch_one(pool)
    .await?)
}

/// A placeholder photo: one of the site's own pictures, as a review file (own "bucket" name, so
/// it never clashes with the library row of the same picture).
async fn photo(pool: &PgPool, slug: &str, public: bool, admin: Uuid) -> anyhow::Result<Uuid> {
    let folder: Option<Uuid> = sqlx::query_scalar(
        "SELECT f.id FROM media_folders f LEFT JOIN media_folders p ON p.id = f.parent_id
         WHERE (f.name = 'Avis clients' AND f.parent_id IS NULL AND $1) OR (f.name = 'En attente' AND p.name = 'Avis clients' AND NOT $1)",
    )
    .bind(public)
    .fetch_optional(pool)
    .await?;
    let variants: serde_json::Map<String, Value> = [480, 800, 1200]
        .iter()
        .map(|w| {
            (
                format!("w{w}"),
                json!({"key": format!("/images/photos/{slug}-{w}.webp"), "width": w}),
            )
        })
        .collect();
    Ok(sqlx::query_scalar(
        "INSERT INTO media_assets (storage_provider, bucket, object_key, original_filename, mime_type, kind, size_bytes,
                                   width, height, variants, uploaded_by, origin, visibility, folder_id)
         VALUES ('site', 'site-reviews', $1, $2, 'image/jpeg', 'image', 0, 1600, 1200, $3, $4, 'review', $5, $6) RETURNING id",
    )
    .bind(format!("/images/photos/{slug}.jpg"))
    .bind(format!("avis-{slug}.jpg"))
    .bind(Value::Object(variants))
    .bind(admin)
    .bind(if public { "public" } else { "private" })
    .bind(folder)
    .fetch_one(pool)
    .await?)
}

pub async fn seed(pool: &PgPool, admin_email: &str) -> anyhow::Result<String> {
    if std::env::var("APP_ENV").as_deref() == Ok("production") {
        bail!("demo reviews refused with APP_ENV=production");
    }
    let reg = SectionRegistry::load();
    reg.sync(pool).await?;
    let staff = launch::staff_for(pool, Some(admin_email)).await?;
    let (policy, _) = reviews::policy::install(pool, &reg, &staff, false).await?;

    let now = Utc::now();
    let tent = product(pool, Tent).await?.expect("tent");
    let mut n = 0usize;
    let mut published = vec![];
    for (i, (subject, locale, rating, title, body, days, state, subs, reply, photo_slug)) in
        DEMO.iter().enumerate()
    {
        let created = now - Duration::days(*days) - Duration::hours(i as i64);
        let ended = created - Duration::days(1);
        let product_id = product(pool, *subject).await?;
        let (customer, email) = customer(pool, i, locale).await?;
        let author = format!("Exemple {}emo", letter(i));
        let display = format!("Exemple {}.", letter(i));
        let (mut booking_id, mut order_id, mut request_id) = (None, None, None);
        if *state != Manual {
            n += 1;
            let products: Vec<Uuid>;
            if *subject == Dates {
                let p = product_id.expect("dates");
                order_id = Some(order(pool, n, customer, &email, locale, ended, p).await?);
                products = vec![p];
            } else {
                let (item, kind) = match (*subject, product_id) {
                    (Quad | Village, Some(p)) => (p, "activity"),
                    (_, Some(p)) => (p, "accommodation"),
                    _ => (tent, "accommodation"),
                };
                booking_id =
                    Some(stay(pool, n, customer, locale, ended.date_naive(), item, kind).await?);
                products = vec![item];
            }
            request_id = Some(
                request(
                    pool,
                    booking_id,
                    order_id,
                    customer,
                    &email,
                    locale,
                    "completed",
                    ended,
                    &products,
                )
                .await?,
            );
        }
        let (status, reason, note) = match state {
            Published | Manual => ("approved", None, None),
            Pending => ("pending", None, None),
            Rejected(r) => (
                "rejected",
                Some(*r),
                Some(reviews::texts::rejection_note(
                    *RejectionReason::ALL
                        .iter()
                        .find(|x| x.as_str() == *r)
                        .context("reason")?,
                    locale,
                )),
            ),
        };
        let moderated = (status != "pending").then_some(created + Duration::hours(30));
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO reviews (product_id, subject_type, booking_id, order_id, customer_id, request_id, author_name,
                                  display_name, author_country, locale, rating, sub_ratings, title, body, experience_date,
                                  source, status, published_at, moderated_at, moderated_by, rejection_reason, rejection_note,
                                  reply_body, reply_locale, replied_at, replied_by, created_at, consent_publish_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'FR', $9, $10, $11, $12, $13, $14, $15, $16,
                     CASE WHEN $16 = 'approved' THEN $17 END, $17, CASE WHEN $17 IS NOT NULL THEN $18 END, $19, $20,
                     $21, CASE WHEN $21 IS NOT NULL THEN $9 END, CASE WHEN $21 IS NOT NULL THEN $17 END,
                     CASE WHEN $21 IS NOT NULL THEN $18 END, $22, $22)
             RETURNING id",
        )
        .bind(product_id)
        .bind(if product_id.is_some() { "product" } else { "camp" })
        .bind(booking_id)
        .bind(order_id)
        .bind(customer)
        .bind(request_id)
        .bind(&author)
        .bind(&display)
        .bind(locale)
        .bind(rating)
        .bind(Value::Object(subs.iter().map(|(k, v)| (k.to_string(), json!(v))).collect()))
        .bind(title)
        .bind(body)
        .bind(ended.date_naive())
        .bind(if *state == Manual { "manual" } else { "website" })
        .bind(status)
        .bind(moderated)
        .bind(staff.id)
        .bind(reason)
        .bind(note)
        .bind(reply)
        .bind(created)
        .fetch_one(pool)
        .await?;
        if let Some(slug) = photo_slug {
            let approved = status == "approved";
            let media = photo(pool, slug, approved, staff.id).await?;
            sqlx::query(
                "INSERT INTO review_media (review_id, media_id, status) VALUES ($1, $2, $3)",
            )
            .bind(id)
            .bind(media)
            .bind(if approved { "approved" } else { "pending" })
            .execute(pool)
            .await?;
        }
        if status == "approved" {
            published.push((id, *subject));
        }
    }
    // One open report, on the quad review that complains.
    if let Some((id, _)) = published.iter().rev().find(|(_, s)| *s == Quad) {
        sqlx::query(
            "INSERT INTO review_reports (review_id, reason, details) VALUES ($1, 'fake', 'Je pense que cet avis vient d''un concurrent.')",
        )
        .bind(id)
        .execute(pool)
        .await?;
    }
    // Finished stays whose request is in each other status.
    for (j, (status, days)) in OTHER_REQUESTS.iter().enumerate() {
        n += 1;
        let i = DEMO.len() + j;
        let (customer, email) = customer(pool, i, "fr").await?;
        let ended = now - Duration::days(*days) - Duration::hours(22);
        let booking = stay(
            pool,
            n,
            customer,
            "fr",
            ended.date_naive(),
            tent,
            "accommodation",
        )
        .await?;
        if *status == "suppressed" {
            sqlx::query(
                "INSERT INTO review_email_suppressions (email, reason) VALUES ($1, 'unsubscribed') ON CONFLICT DO NOTHING",
            )
            .bind(&email)
            .execute(pool)
            .await?;
        }
        request(
            pool,
            Some(booking),
            None,
            customer,
            &email,
            "fr",
            status,
            ended,
            &[tent],
        )
        .await?;
    }
    // Summaries (camp and products), as the moderation keeps them.
    let mut conn = pool.acquire().await?;
    reviews::summary::rebuild(&mut conn, None).await?;
    for s in [Tent, Quad, Village, Dates] {
        reviews::summary::rebuild(&mut conn, product(pool, s).await?).await?;
    }
    Ok(format!(
        "{} demo reviews ({} published), {} requests, policy page {policy}",
        DEMO.len(),
        published.len(),
        n
    ))
}
