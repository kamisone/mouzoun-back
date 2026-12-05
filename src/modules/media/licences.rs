//! The weekly licence check (§ "Licence expirée ou bientôt expirée"): the media worker queues one
//! `media.licences_expiring` event per ISO week when some licence ends within 30 days; this
//! handler emails the list to every active staff member who manages media (`media.write`), in
//! their language (the staff template exists in fr, en and ar).

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Utc};
use serde_json::json;
use sqlx::PgPool;

use crate::{
    db::operations::OutboxEvent,
    services::{
        email::{EmailJob, Mailer, Source},
        outbox::{self, Event, types},
    },
    worker::{HandlerError, OutboxHandler},
};

/// Files whose licence ends within 30 days (or has ended), out of the trash.
async fn expiring(pool: &PgPool) -> sqlx::Result<Vec<serde_json::Value>> {
    Ok(sqlx::query!(
        "SELECT original_filename, license_expires_at, credit FROM media_assets
         WHERE deleted_at IS NULL AND license_expires_at <= current_date + 30
         ORDER BY license_expires_at, original_filename LIMIT 200"
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| json!({ "name": r.original_filename, "expires_on": r.license_expires_at, "credit": r.credit }))
    .collect())
}

/// Queues this week's email if a licence ends soon (once per ISO week).
pub async fn schedule(pool: &PgPool, now: DateTime<Utc>) -> anyhow::Result<bool> {
    if expiring(pool).await?.is_empty() {
        return Ok(false);
    }
    let week = now.iso_week();
    let key = format!("{}-W{:02}", week.year(), week.week());
    let mut conn = pool.acquire().await?;
    let queued = outbox::enqueue_scheduled(
        &mut conn,
        &Event::MediaLicencesExpiring { week: key.clone() },
        now,
        &format!("media-licences:{key}"),
    )
    .await?;
    Ok(queued.is_some())
}

pub struct LicenceEmailHandler {
    pool: PgPool,
    mailer: Mailer,
    site_url: String,
}

impl LicenceEmailHandler {
    pub fn new(pool: PgPool, mailer: Mailer, site_url: String) -> Self {
        Self {
            pool,
            mailer,
            site_url,
        }
    }
}

#[async_trait]
impl OutboxHandler for LicenceEmailHandler {
    fn name(&self) -> &'static str {
        "media_licences"
    }

    fn event_types(&self) -> &'static [&'static str] {
        &[types::MEDIA_LICENCES_EXPIRING]
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<(), HandlerError> {
        let retry = |e: sqlx::Error| HandlerError::Retry(e.into());
        let files = expiring(&self.pool).await.map_err(retry)?;
        if files.is_empty() {
            return Ok(());
        }
        let staff = sqlx::query!(
            r#"SELECT DISTINCT u.email::text AS "email!", u.full_name, u.preferred_locale
               FROM users u JOIN user_roles ur ON ur.user_id = u.id
               JOIN role_permissions rp ON rp.role_id = ur.role_id
               WHERE u.is_staff AND u.status = 'active' AND rp.permission_code = 'media.write'"#
        )
        .fetch_all(&self.pool)
        .await
        .map_err(retry)?;
        let admin_url = format!(
            "{}/admin/media?licence=expiring",
            self.site_url.trim_end_matches('/')
        );
        for s in staff {
            let job = EmailJob {
                template: "staff_media_licences".into(),
                to_email: s.email,
                to_name: Some(s.full_name),
                locales: vec![s.preferred_locale],
                booking_id: None,
                source: Source::Data(json!({ "files": files, "admin_url": admin_url })),
            };
            if let Err(e) = self.mailer.deliver(Some(event.id), &job).await {
                tracing::warn!(error = %e, "media licence email not sent");
                if e.is_transient() {
                    return Err(HandlerError::Retry(e.into()));
                }
            }
        }
        Ok(())
    }
}
