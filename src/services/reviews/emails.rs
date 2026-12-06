//! Outbox handler of review emails.
//!
//! | event                  | email                                        |
//! |------------------------|----------------------------------------------|
//! | review_request.send    | review_request (List-Unsubscribe one-click)  |
//! | review_request.remind  | review_reminder (List-Unsubscribe one-click) |
//! | review.published / rejected / replied | author emails ([`super::notify`]) |
//! | review.submitted / staff_digest       | `review_new_staff` ([`super::notify`]) |
//!
//! The handler re-reads the request: a request cancelled, completed or suppressed after the event
//! was queued sends nothing. Each email is sent at most once per event (`email_log`).

use async_trait::async_trait;
use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    events::{RequestPayload, types},
    links, suppressions, views,
};
use crate::{
    db::operations::OutboxEvent,
    modules::seo::routes,
    services::email::{EmailJob, Mailer, Source, templates},
    worker::{HandlerError, OutboxHandler},
};

pub struct ReviewEmailHandler {
    pool: PgPool,
    mailer: Mailer,
}

impl ReviewEmailHandler {
    pub fn new(pool: PgPool, mailer: Mailer) -> Self {
        Self { pool, mailer }
    }
}

const EVENTS: &[&str] = &[
    types::REQUEST_SEND,
    types::REQUEST_REMIND,
    types::PUBLISHED,
    types::REJECTED,
    types::REPLIED,
    types::SUBMITTED,
    types::STAFF_DIGEST,
];

fn retry<E: Into<anyhow::Error>>(e: E) -> HandlerError {
    HandlerError::Retry(e.into())
}

/// The URL of "Comment nous recueillons les avis" in `locale`: the CMS page set in
/// `reviews.policy_page_id`, else the public reviews page (which links to it).
pub async fn policy_url(
    pool: &PgPool,
    site_url: &str,
    locale: &str,
    default_locale: &str,
) -> sqlx::Result<String> {
    let page: Option<Uuid> = sqlx::query_scalar!(
        "SELECT value #>> '{}' FROM settings WHERE key = 'reviews.policy_page_id'"
    )
    .fetch_optional(pool)
    .await?
    .flatten()
    .and_then(|v| v.parse().ok());
    if let Some(page_id) = page {
        let mut conn = pool.acquire().await?;
        let ctx = routes::Ctx::load(&mut conn, Utc::now()).await?;
        if let Some(path) = routes::path_for(&mut conn, &ctx, routes::PAGE, page_id, locale).await?
        {
            return Ok(format!("{}{path}", site_url.trim_end_matches('/')));
        }
    }
    Ok(links::reviews_page(site_url, locale, default_locale))
}

#[async_trait]
impl OutboxHandler for ReviewEmailHandler {
    fn name(&self) -> &'static str {
        "review_email"
    }

    fn event_types(&self) -> &'static [&'static str] {
        EVENTS
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<(), HandlerError> {
        match event.event_type.as_str() {
            types::PUBLISHED | types::REJECTED | types::REPLIED => {
                return super::notify::author_email(&self.pool, &self.mailer, event).await;
            }
            types::SUBMITTED => {
                return super::notify::submitted(&self.pool, &self.mailer, event).await;
            }
            types::STAFF_DIGEST => {
                return super::notify::digest(&self.pool, &self.mailer, event).await;
            }
            _ => {}
        }
        let p: RequestPayload = serde_json::from_value(event.payload.clone())
            .map_err(|e| HandlerError::Permanent(e.into()))?;
        let Some(token) = p.secret.map(|s| s.token) else {
            // Already processed once (the secret is scrubbed): nothing left to send.
            return Ok(());
        };
        let reminder = event.event_type == types::REQUEST_REMIND;
        let r = sqlx::query!(
            r#"SELECT r.status, r.email::text AS "email!", r.locale, c.first_name AS "first_name?",
                      c.preferred_locale, b.arrival_date, b.departure_date, o.completed_at AS "order_completed_at?"
               FROM review_requests r
               LEFT JOIN customers c ON c.id = r.customer_id
               LEFT JOIN bookings b ON b.id = r.booking_id
               LEFT JOIN orders o ON o.id = r.order_id
               WHERE r.id = $1"#,
            p.request_id
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(retry)?;
        let Some(r) = r else { return Ok(()) };
        let sendable = if reminder {
            matches!(r.status.as_str(), "reminded" | "opened")
        } else {
            matches!(r.status.as_str(), "sent" | "opened" | "reminded")
        };
        if !sendable {
            return Ok(());
        }
        let mut conn = self.pool.acquire().await.map_err(retry)?;
        if suppressions::find(&mut conn, &r.email)
            .await
            .map_err(retry)?
            .is_some()
        {
            return Ok(());
        }
        drop(conn);

        let active = templates::active_locales(&self.pool).await.map_err(retry)?;
        let candidates = vec![Some(r.locale.clone()), r.preferred_locale.clone()];
        let locale = templates::resolve_locale(&candidates, &active);
        let default_locale = templates::resolve_locale(&[], &active);
        let settings = self.mailer.settings();
        let policy = policy_url(
            &self.pool,
            &settings.public_site_url,
            &locale,
            &default_locale,
        )
        .await
        .map_err(retry)?;
        let (from, to) = match (r.arrival_date, r.departure_date, r.order_completed_at) {
            (Some(a), d, _) => (Some(a), d),
            (None, _, Some(at)) => (Some(crate::camp_time::today(at)), None),
            _ => (None, None),
        };
        let (vars, unsubscribe) = views::request(&views::RequestFacts {
            site_url: &settings.public_site_url,
            api_public_url: &settings.api_public_url,
            locale: &locale,
            default_locale: &default_locale,
            token: &token,
            first_name: r.first_name.as_deref().unwrap_or(""),
            from,
            to,
            policy_url: &policy,
        });
        let job = EmailJob {
            template: if reminder {
                "review_reminder"
            } else {
                "review_request"
            }
            .into(),
            to_email: r.email,
            to_name: r.first_name,
            locales: vec![Some(locale)],
            booking_id: None,
            source: Source::Review {
                vars,
                unsubscribe_url: Some(unsubscribe),
            },
        };
        match self.mailer.deliver(Some(event.id), &job).await {
            Ok(_) => Ok(()),
            Err(e) if e.is_transient() => Err(HandlerError::Retry(e.into())),
            Err(e) => Err(HandlerError::Permanent(e.into())),
        }
    }
}
