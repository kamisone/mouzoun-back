//! Background workers. Each runs until the shutdown token is cancelled. All of them are safe to
//! run on several API instances at once (row locks with SKIP LOCKED, idempotent inserts).

mod accounts;
mod booking_holds;
pub mod booking_ops;
mod inventory;
mod page_publishing;

use std::{future::Future, time::Duration};

use tokio::{
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};
use tokio_util::sync::CancellationToken;

use crate::state::AppState;

pub fn spawn_all(state: &AppState, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
    vec![
        every(
            "booking holds",
            Duration::from_secs(60),
            shutdown.clone(),
            {
                let (db, payments) = (state.db.clone(), state.payments.clone());
                move || booking_holds::run_once(db.clone(), payments.clone())
            },
        ),
        every(
            "booking operations",
            Duration::from_secs(3600),
            shutdown.clone(),
            {
                let (db, payments) = (state.db.clone(), state.payments.clone());
                move || booking_ops::run_once(db.clone(), payments.clone())
            },
        ),
        // Review requests: plan, send in the window, one reminder, expire (services::reviews).
        every(
            "review requests",
            Duration::from_secs(15 * 60),
            shutdown.clone(),
            {
                let db = state.db.clone();
                move || {
                    let db = db.clone();
                    async move {
                        crate::services::reviews::requests::run_once(&db, chrono::Utc::now())
                            .await?;
                        Ok(())
                    }
                }
            },
        ),
        // Guest photos uploaded from a review form but never submitted: trashed after 24 h (the
        // media cleanup deletes their files).
        every(
            "review photos",
            Duration::from_secs(3600),
            shutdown.clone(),
            {
                let db = state.db.clone();
                move || {
                    let db = db.clone();
                    async move {
                        crate::services::reviews::photos::cleanup(&db, chrono::Utc::now()).await?;
                        Ok(())
                    }
                }
            },
        ),
        // New reviews of the past hour in one email to the staff (1-2 stars are sent at once).
        every(
            "review staff digest",
            Duration::from_secs(3600),
            shutdown.clone(),
            {
                let db = state.db.clone();
                move || {
                    let db = db.clone();
                    async move {
                        crate::services::reviews::notify::queue_digest(&db).await?;
                        Ok(())
                    }
                }
            },
        ),
        // Reviews: IP hashes and request emails purged after their retention, published reviews
        // archived after `reviews.retention_years` (daily; the brief's "monthly" is a ceiling).
        every(
            "review retention",
            Duration::from_secs(24 * 3600),
            shutdown.clone(),
            {
                let db = state.db.clone();
                move || {
                    let db = db.clone();
                    async move {
                        crate::services::reviews::privacy::retention(&db, chrono::Utc::now())
                            .await?;
                        Ok(())
                    }
                }
            },
        ),
        every("shop holds", Duration::from_secs(60), shutdown.clone(), {
            let (db, payments) = (state.db.clone(), state.shop_payments.clone());
            move || {
                let (db, payments) = (db.clone(), payments.clone());
                async move {
                    crate::services::shop::jobs::expire_holds(&db, &payments, chrono::Utc::now())
                        .await?;
                    Ok(())
                }
            }
        }),
        every("shop carts", Duration::from_secs(3600), shutdown.clone(), {
            let db = state.db.clone();
            move || {
                let db = db.clone();
                async move {
                    crate::services::shop::jobs::carts(&db, chrono::Utc::now()).await?;
                    Ok(())
                }
            }
        }),
        every(
            "stripe settlements",
            Duration::from_secs(24 * 3600),
            shutdown.clone(),
            {
                let (db, payments) = (state.db.clone(), state.shop_payments.clone());
                move || {
                    let (db, payments) = (db.clone(), payments.clone());
                    async move {
                        crate::services::shop::jobs::import_settlements(
                            &db,
                            &payments,
                            chrono::Utc::now(),
                        )
                        .await?;
                        Ok(())
                    }
                }
            },
        ),
        every(
            "shop retention",
            Duration::from_secs(24 * 3600),
            shutdown.clone(),
            {
                let db = state.db.clone();
                move || {
                    let db = db.clone();
                    async move {
                        crate::services::shop::jobs::retention(&db, chrono::Utc::now()).await?;
                        Ok(())
                    }
                }
            },
        ),
        every("accounts", Duration::from_secs(900), shutdown.clone(), {
            let db = state.db.clone();
            move || accounts::run_once(db.clone())
        }),
        every(
            "page publishing",
            Duration::from_secs(60),
            shutdown.clone(),
            {
                let (db, clock) = (state.db.clone(), state.clock.clone());
                move || page_publishing::run_once(db.clone(), clock.clone())
            },
        ),
        // SEO: redirect and 404 visits counted in Redis, written every minute; old 404s purged.
        every("seo hits", Duration::from_secs(60), shutdown.clone(), {
            let (db, cache) = (state.db.clone(), state.cache.clone());
            move || {
                let (db, cache) = (db.clone(), cache.clone());
                async move {
                    crate::modules::seo::hits::flush(&cache, &db)
                        .await
                        .map(|_| ())
                }
            }
        }),
        every(
            "seo 404 purge",
            Duration::from_secs(24 * 3600),
            shutdown.clone(),
            {
                let db = state.db.clone();
                move || {
                    let db = db.clone();
                    async move { Ok(crate::modules::seo::hits::purge(&db).await.map(|_| ())?) }
                }
            },
        ),
        // Analytics: the Level A salt rotation (checked every minute, acts at Casablanca
        // midnight), then partitions, retention and the country database (daily).
        every(
            "analytics salt",
            Duration::from_secs(60),
            shutdown.clone(),
            {
                let cache = state.cache.clone();
                move || {
                    let cache = cache.clone();
                    async move {
                        crate::services::analytics::maintenance::rotate_salt(
                            &cache,
                            chrono::Utc::now(),
                        )
                        .await
                        .map(|_| ())
                    }
                }
            },
        ),
        // Analytics: the roll-ups of today (and yesterday until 03:00), every 5 minutes.
        every(
            "analytics roll-up",
            Duration::from_secs(5 * 60),
            shutdown.clone(),
            {
                let (db, cache) = (state.db.clone(), state.cache.clone());
                move || {
                    let (db, cache) = (db.clone(), cache.clone());
                    async move {
                        crate::services::analytics::rollup::live(&db, &cache, chrono::Utc::now())
                            .await
                    }
                }
            },
        ),
        // Analytics: partitions, retention and the country database at start-up, then the
        // nightly pass (checked every minute, runs once after 03:00 Casablanca).
        tokio::spawn({
            let (db, http, analytics) = (
                state.db.clone(),
                state.http.clone(),
                state.analytics.clone(),
            );
            async move {
                if let Err(e) =
                    crate::services::analytics::maintenance::startup(&analytics, &db, &http).await
                {
                    tracing::warn!(error = ?e, "analytics maintenance failed");
                }
            }
        }),
        every(
            "analytics nightly",
            Duration::from_secs(60),
            shutdown.clone(),
            {
                let (db, cache, http, analytics) = (
                    state.db.clone(),
                    state.cache.clone(),
                    state.http.clone(),
                    state.analytics.clone(),
                );
                move || {
                    let (db, cache, http, analytics) =
                        (db.clone(), cache.clone(), http.clone(), analytics.clone());
                    async move {
                        crate::services::analytics::maintenance::nightly(
                            &analytics,
                            &db,
                            &cache,
                            &http,
                            chrono::Utc::now(),
                        )
                        .await
                        .map(|_| ())
                    }
                }
            },
        ),
        // Analytics: conversions scheduled by the outbox (a minute after payment), recorded.
        every(
            "analytics conversions",
            Duration::from_secs(15),
            shutdown.clone(),
            {
                let (db, cache) = (state.db.clone(), state.cache.clone());
                move || {
                    let (db, cache) = (db.clone(), cache.clone());
                    async move {
                        crate::services::analytics::conversions::run_due(
                            &db,
                            &cache,
                            chrono::Utc::now(),
                        )
                        .await
                        .map(|_| ())
                    }
                }
            },
        ),
        // Analytics: the event stream written to Postgres (continuous).
        tokio::spawn(crate::services::analytics::ingest::run(
            state.db.clone(),
            state.cache.clone(),
            shutdown.clone(),
        )),
        every("inventory", Duration::from_secs(24 * 3600), shutdown, {
            let db = state.db.clone();
            move || inventory::run_once(db.clone())
        }),
    ]
}

/// Runs `task` immediately, then every `period`, until shutdown. Errors are logged, never fatal.
fn every<F, Fut>(
    name: &'static str,
    period: Duration,
    shutdown: CancellationToken,
    task: F,
) -> JoinHandle<()>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send,
{
    tokio::spawn(async move {
        let mut ticker = interval(period);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    if let Err(e) = task().await {
                        tracing::warn!(job = name, error = ?e, "background job failed");
                    }
                }
            }
        }
        tracing::debug!(job = name, "background job stopped");
    })
}
