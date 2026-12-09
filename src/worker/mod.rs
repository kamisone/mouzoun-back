//! Outbox worker: dispatches outbox events to their handlers (emails, cache invalidation) and
//! plans scheduled emails.
//!
//! Runs inside the API (`OUTBOX_WORKER_ENABLED=true`, default) or alone (`cargo run --bin
//! worker`); any number of instances can run at once. It wakes up instantly on
//! `NOTIFY outbox_events` (trigger on insert) and also polls every `OUTBOX_POLL_SECS`.
//! On shutdown it finishes the batch in progress, then exits.

pub mod dispatcher;
pub mod handler;
pub mod scheduler;

use std::{sync::Arc, time::Duration};

use chrono::Utc;
use sqlx::{PgPool, postgres::PgListener};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use dispatcher::{BatchReport, process_batch};
pub use handler::{HandlerError, OutboxHandler, Registry};

use crate::{
    config::WorkerConfig,
    infra::cache::Cache,
    services::{
        cache_invalidation::CacheInvalidationHandler, email::Mailer, email::handler::EmailHandler,
    },
};

pub const CHANNEL: &str = "outbox_events";

/// The production handlers.
pub fn registry(
    pool: &PgPool,
    cache: &Cache,
    mailer: &Mailer,
    storage: Option<crate::infra::storage::Buckets>,
) -> Registry {
    Registry::new()
        .register(Arc::new(EmailHandler::new(pool.clone(), mailer.clone())))
        .register(Arc::new(CacheInvalidationHandler::new(cache.clone())))
        .register(Arc::new(
            crate::modules::media::cache::MediaCacheHandler::new(pool.clone(), cache.clone()),
        ))
        .register(Arc::new(
            crate::modules::media::licences::LicenceEmailHandler::new(
                pool.clone(),
                mailer.clone(),
                mailer.settings().public_site_url.clone(),
            ),
        ))
        .register(Arc::new(crate::modules::seo::SeoCacheHandler::new(
            pool.clone(),
            cache.clone(),
        )))
        .register(Arc::new(
            crate::modules::pages::cache::PageCacheHandler::new(pool.clone(), cache.clone()),
        ))
        .register(Arc::new(
            crate::services::shop::emails::ShopEmailHandler::new(
                pool.clone(),
                mailer.clone(),
                mailer.settings().link_secret.clone(),
            ),
        ))
        .register(Arc::new(
            crate::services::shop::emails::InvoiceHandler::new(
                pool.clone(),
                storage.clone().map(|b| b.private),
            ),
        ))
        .register(Arc::new(
            crate::services::reviews::emails::ReviewEmailHandler::new(pool.clone(), mailer.clone()),
        ))
        .register(Arc::new(
            crate::services::reviews::notify::ReviewPhotoHandler::new(
                pool.clone(),
                storage.clone(),
            ),
        ))
        // Analytics: the paid / placed / requested conversion of a measured checkout.
        .register(Arc::new(
            crate::services::analytics::conversions::ConversionHandler::new(cache.clone()),
        ))
        // Stored provider events are parsed the Stripe way (the fake provider sends the same).
        .register(Arc::new(
            crate::services::shop::webhooks::WebhookHandler::new(
                pool.clone(),
                crate::services::shop::payments::ShopPayments::default(),
            ),
        ))
}

/// Starts the dispatcher and the scheduler; both stop when `shutdown` is cancelled.
pub fn spawn(
    pool: PgPool,
    registry: Registry,
    config: WorkerConfig,
    shutdown: CancellationToken,
) -> Vec<JoinHandle<()>> {
    let scheduler = {
        let (pool, shutdown, period) = (pool.clone(), shutdown.clone(), config.scheduler_interval);
        tokio::spawn(async move { run_scheduler(pool, period, shutdown).await })
    };
    let dispatcher =
        tokio::spawn(
            async move { run_dispatcher(pool, Arc::new(registry), config, shutdown).await },
        );
    vec![dispatcher, scheduler]
}

async fn run_dispatcher(
    pool: PgPool,
    registry: Arc<Registry>,
    config: WorkerConfig,
    shutdown: CancellationToken,
) {
    let mut listener = match listen(&pool).await {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!(error = %e, "outbox: LISTEN failed, polling only");
            None
        }
    };
    tracing::info!(
        batch = config.batch_size,
        max_attempts = config.max_attempts,
        "outbox dispatcher started"
    );
    loop {
        // Drain everything due; shutdown is only checked between batches, so a batch in progress
        // always completes.
        loop {
            match process_batch(
                &pool,
                &registry,
                config.batch_size,
                config.max_attempts,
                Utc::now(),
            )
            .await
            {
                Ok(report)
                    if report.claimed as i64 >= config.batch_size && !shutdown.is_cancelled() =>
                {
                    continue;
                }
                Ok(_) => break,
                Err(e) => {
                    tracing::error!(error = %e, "outbox: batch failed");
                    break;
                }
            }
        }
        let woke = async {
            match listener.as_mut() {
                Some(l) => {
                    if let Err(e) = l.recv().await {
                        tracing::warn!(error = %e, "outbox: notification channel lost, reconnecting");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
                None => std::future::pending::<()>().await,
            }
        };
        let wait = next_wait(&pool, config.poll_interval).await;
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = woke => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
    tracing::info!("outbox dispatcher stopped");
}

/// How long to wait before the next batch: until the earliest event not yet due, at most the
/// poll interval. Events become due by the database clock (`available_at DEFAULT now()`) but are
/// claimed by this process's clock: when the database runs a little ahead, a notification can
/// arrive while its event is still "in the future" here. Waking at its due time (instead of a
/// whole poll interval later) also sends scheduled emails on time.
async fn next_wait(pool: &PgPool, poll: Duration) -> Duration {
    let next: Option<chrono::DateTime<Utc>> = sqlx::query_scalar(
        "SELECT min(available_at) FROM outbox_events
         WHERE processed_at IS NULL AND failed_at IS NULL AND available_at > $1",
    )
    .bind(Utc::now())
    .fetch_one(pool)
    .await
    .unwrap_or(None);
    next.and_then(|at| (at - Utc::now()).to_std().ok())
        .map_or(poll, |until| until.min(poll))
}

async fn listen(pool: &PgPool) -> sqlx::Result<PgListener> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen(CHANNEL).await?;
    Ok(listener)
}

async fn run_scheduler(pool: PgPool, period: Duration, shutdown: CancellationToken) {
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = ticker.tick() => {
                if let Err(e) = scheduler::plan(&pool, Utc::now()).await {
                    tracing::warn!(error = %e, "email scheduler failed");
                }
            }
        }
    }
}
