//! Operations before the shop opens. Idempotent: run them again safely.
//!
//! ```text
//! cargo run --bin mouzoun-cli -- legal-pages install [--force] [--as <staff email>]
//!     creates and publishes Mouzoun's six legal pages from legal/pages/*.html (left alone when
//!     already set up, unless --force) and points the legal.* settings at them.
//! cargo run --bin mouzoun-cli -- legal-pages remove-notes [--as <staff email>]
//!     removes the reviewer note paragraphs of the earlier templates from the legal pages and
//!     republishes them (author: system). Idempotent.
//! cargo run --bin mouzoun-cli -- reviews policy-page [--force] [--as <staff email>]
//!     creates and publishes the reviews policy page ("Comment nous recueillons les avis") in
//!     every active language from legal/pages/reviews.*.html and points reviews.policy_page_id
//!     at it (left alone when already set up, unless --force).
//! cargo run --bin mouzoun-cli -- reviews run-requests [--at <RFC 3339 time>]
//!     runs the review request job once (plan, send, remind, expire), as the API does every 15
//!     minutes. `--at` runs it as if at that time (full-stack tests); refused in production.
//! cargo run --bin mouzoun-cli -- shipping seed-placeholders
//!     placeholder rates for mainland France (never offered until an admin confirms them).
//! cargo run --bin mouzoun-cli -- media regenerate [--below-spec N] [--id <uuid>] [--dry-run]
//!     queues new variants for files made with an older variant specification (or one file);
//!     the media worker generates them.
//! cargo run --bin mouzoun-cli -- media move-private [--dry-run]
//!     moves private files (private media, invoice PDFs) from the public bucket to
//!     GCS_PRIVATE_BUCKET_NAME.
//! cargo run --bin mouzoun-cli -- analytics refresh [--conversions-now]
//!     Statistiques now instead of at the next job: writes the queued events, rebuilds today's
//!     (and before 03:00 yesterday's) figures, and empties the reports cache.
//!     `--conversions-now` also records the pending purchases without their 60 s delay
//!     (full-stack tests); refused in production.
//! ```

use anyhow::{Context, bail};
use mouzoun_api::{app, modules::pages::registry::SectionRegistry, services::shop::launch};
use sqlx::PgPool;

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

const USAGE: &str = "usage: mouzoun-cli legal-pages install [--force] [--as <staff email>]
       mouzoun-cli legal-pages remove-notes [--as <staff email>]
       mouzoun-cli reviews policy-page [--force] [--as <staff email>]
       mouzoun-cli reviews run-requests [--at <RFC 3339 time>]
       mouzoun-cli shipping seed-placeholders
       mouzoun-cli media regenerate [--below-spec N] [--id <uuid>] [--dry-run]
       mouzoun-cli media move-private [--dry-run]
       mouzoun-cli analytics refresh [--conversions-now]";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    app::install_crypto_provider();
    dotenvy::dotenv().ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = (
        args.first().map(String::as_str).unwrap_or_default(),
        args.get(1).map(String::as_str).unwrap_or_default(),
    );
    let url = std::env::var("DATABASE_URL").context("missing DATABASE_URL")?;
    let pool = PgPool::connect(&url).await?;
    match command {
        ("legal-pages", "install") => {
            let reg = SectionRegistry::load();
            reg.sync(&pool).await?;
            let staff = launch::staff_for(&pool, option(&args, "--as")).await?;
            for (key, outcome) in
                launch::install_legal_pages(&pool, &reg, &staff, flag(&args, "--force")).await?
            {
                let label = match outcome {
                    launch::PageOutcome::Created => "created and published",
                    launch::PageOutcome::Replaced => "replaced by the template and republished",
                    launch::PageOutcome::AlreadyInstalled => {
                        "already installed (use --force to replace)"
                    }
                };
                println!("{key}: {label}");
            }
            Ok(())
        }
        ("legal-pages", "remove-notes") => {
            let reg = SectionRegistry::load();
            reg.sync(&pool).await?;
            let staff = launch::staff_for(&pool, option(&args, "--as")).await?;
            for (slug, outcome) in launch::remove_legal_page_notes(&pool, &reg, &staff).await? {
                let label = match outcome {
                    launch::CleanOutcome::Republished => "notes removed, republished",
                    launch::CleanOutcome::DraftOnly => {
                        "draft clean, but it has other unpublished changes: publish it in the builder to remove the notes from the live page"
                    }
                    launch::CleanOutcome::Clean => "nothing to remove",
                };
                println!("{slug}: {label}");
            }
            Ok(())
        }
        ("reviews", "policy-page") => {
            let reg = SectionRegistry::load();
            reg.sync(&pool).await?;
            let staff = launch::staff_for(&pool, option(&args, "--as")).await?;
            let (id, outcome) = mouzoun_api::services::reviews::policy::install(
                &pool,
                &reg,
                &staff,
                flag(&args, "--force"),
            )
            .await?;
            let label = match outcome {
                mouzoun_api::services::reviews::policy::Installed::Created => {
                    "created and published"
                }
                mouzoun_api::services::reviews::policy::Installed::Replaced => {
                    "replaced by the template and republished"
                }
                mouzoun_api::services::reviews::policy::Installed::AlreadyInstalled => {
                    "already installed (use --force to replace)"
                }
            };
            println!("reviews policy page {id}: {label}");
            Ok(())
        }
        ("reviews", "run-requests") => {
            let at = match option(&args, "--at") {
                None => chrono::Utc::now(),
                Some(_) if std::env::var("APP_ENV").as_deref() == Ok("production") => {
                    bail!("--at is refused with APP_ENV=production")
                }
                Some(v) => chrono::DateTime::parse_from_rfc3339(v)
                    .context("--at must be an RFC 3339 time")?
                    .with_timezone(&chrono::Utc),
            };
            let report = mouzoun_api::services::reviews::requests::run_once(&pool, at).await?;
            println!("{report:?}");
            Ok(())
        }
        ("shipping", "seed-placeholders") => {
            let n = launch::seed_placeholder_shipping(&pool).await?;
            println!("placeholder rates created: {n}");
            Ok(())
        }
        ("media", "regenerate") => {
            let below = option(&args, "--below-spec")
                .map(str::parse)
                .transpose()
                .context("--below-spec must be a number")?;
            let id = option(&args, "--id")
                .map(str::parse)
                .transpose()
                .context("--id must be a UUID")?;
            let dry = flag(&args, "--dry-run");
            let n = mouzoun_api::modules::media::ops::regenerate(&pool, below, id, dry).await?;
            if dry {
                println!("{n} file(s) would be regenerated (dry run, nothing queued)");
            } else {
                println!("{n} file(s) queued for the media worker");
            }
            Ok(())
        }
        ("media", "move-private") => {
            let config = mouzoun_api::config::Config::from_env()?;
            let buckets = mouzoun_api::infra::storage::gcs::connect(&config.storage).await?;
            let dry = flag(&args, "--dry-run");
            let n = mouzoun_api::modules::media::ops::move_private(&pool, &buckets, dry).await?;
            println!(
                "{n} private file(s) {}",
                if dry {
                    "would be moved (dry run)"
                } else {
                    "moved to the private bucket"
                }
            );
            Ok(())
        }
        ("analytics", "refresh") => {
            use mouzoun_api::{
                infra::cache::Cache,
                services::analytics::{conversions, ingest, rollup},
            };
            let redis = std::env::var("REDIS_URL").context("missing REDIS_URL")?;
            let cache = Cache::connect(&redis, "mouzoun").await?;
            let now = chrono::Utc::now();
            if flag(&args, "--conversions-now") {
                if std::env::var("APP_ENV").as_deref() == Ok("production") {
                    bail!("--conversions-now is refused with APP_ENV=production");
                }
                let n =
                    conversions::run_due(&pool, &cache, now + chrono::Duration::minutes(5)).await?;
                println!("conversions recorded: {n}");
            }
            let written = ingest::drain(&pool, &cache).await?;
            for day in rollup::live_days(now) {
                let report = rollup::run_day(&pool, day).await?;
                println!("{day}: {report:?}");
            }
            rollup::mark_done(&cache, now).await;
            let cleared = clear_reports(&cache).await?;
            println!("events written: {written}; cached reports cleared: {cleared}");
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}

/// Empties the Statistiques reports cache (`analytics:report:*`).
async fn clear_reports(cache: &mouzoun_api::infra::cache::Cache) -> anyhow::Result<usize> {
    let mut conn = cache.connection();
    let pattern = cache.key("analytics:report:*");
    let mut cursor: u64 = 0;
    let mut n = 0;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(&pattern)
            .arg("COUNT")
            .arg(200)
            .query_async(&mut conn)
            .await?;
        if !keys.is_empty() {
            n += keys.len();
            let _: () = redis::cmd("DEL").arg(&keys).query_async(&mut conn).await?;
        }
        if next == 0 {
            return Ok(n);
        }
        cursor = next;
    }
}
