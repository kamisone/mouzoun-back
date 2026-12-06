//! Keeps Redis read caches consistent: content changes publish an outbox event, this handler
//! deletes the cache entries built from that content.
//!
//! Cache keys (all under the `mouzoun:` namespace). Read paths that cache MUST use these
//! prefixes, so invalidation reaches them:
//! - `catalog:` — anything built from products (lists, product pages, prices);
//! - `settings:` — public settings;
//! - `menus:` — navigation menus;
//! - `pages:` — CMS pages;
//! - `gallery:` — photo pages of gallery sections (`modules::pages::gallery`, invalidated with
//!   their page by `modules::pages::cache`);
//! - `availability:` — availability calendars and searches (every booking change);
//! - `reviews:` — public review lists and summaries (`review.updated`);
//! - `i18n:` — translation status per language (`modules::i18n::report`), rebuilt from content.

use async_trait::async_trait;

use crate::{
    db::operations::OutboxEvent,
    infra::cache::Cache,
    services::{outbox::types, reviews::events::types as reviews, shop::events::types as shop},
    worker::{HandlerError, OutboxHandler},
};

pub const CATALOG_PREFIX: &str = "catalog:";
pub const SETTINGS_PREFIX: &str = "settings:";
pub const MENUS_PREFIX: &str = "menus:";
pub const PAGES_PREFIX: &str = "pages:";
pub const AVAILABILITY_PREFIX: &str = "availability:";
pub const I18N_PREFIX: &str = "i18n:";
/// Resolved media (`media:<id>:<version>:<locale>`, see `modules::media::resolve`).
pub const MEDIA_PREFIX: &str = "media:";
/// Public review lists and summaries (`reviews:<subject>:<locale>:<query>`, see
/// `services::reviews::public`).
pub const REVIEWS_PREFIX: &str = "reviews:";
/// Shop lists and product pages (inside `catalog:`, so product changes reach them too).
pub const SHOP_CATALOG_PREFIX: &str = "catalog:shop:";

pub struct CacheInvalidationHandler {
    cache: Cache,
}

impl CacheInvalidationHandler {
    pub fn new(cache: Cache) -> Self {
        Self { cache }
    }
}

/// Cache prefixes invalidated by an event type.
pub fn prefixes_for(event_type: &str) -> &'static [&'static str] {
    match event_type {
        types::PRODUCT_UPDATED => &[CATALOG_PREFIX, AVAILABILITY_PREFIX, I18N_PREFIX],
        // Shop: product pages and lists carry prices, availability statuses and offers.
        shop::VARIANT_UPDATED | shop::STOCK_CHANGED | shop::PROMOTION_UPDATED => {
            &[SHOP_CATALOG_PREFIX]
        }
        types::SETTINGS_UPDATED => &[
            SETTINGS_PREFIX,
            AVAILABILITY_PREFIX,
            I18N_PREFIX,
            REVIEWS_PREFIX,
        ],
        types::MENU_UPDATED => &[MENUS_PREFIX, I18N_PREFIX],
        types::PAGE_UPDATED => &[PAGES_PREFIX, I18N_PREFIX],
        // Reviews appear in their own lists, on product pages and cards (stars, JSON-LD) and in
        // page-builder sections (testimonials, product carousels).
        reviews::UPDATED => &[REVIEWS_PREFIX, CATALOG_PREFIX, PAGES_PREFIX],
        types::CONTENT_CHANGED => &[I18N_PREFIX],
        types::LOCALES_CHANGED => &[
            CATALOG_PREFIX,
            SETTINGS_PREFIX,
            MENUS_PREFIX,
            PAGES_PREFIX,
            AVAILABILITY_PREFIX,
            I18N_PREFIX,
            REVIEWS_PREFIX,
        ],
        types::BOOKING_CREATED
        | types::BOOKING_CONFIRMED
        | types::BOOKING_MODIFIED
        | types::BOOKING_CANCELLED
        | types::BOOKING_EXPIRED
        | types::BOOKING_DECLINED => &[AVAILABILITY_PREFIX],
        _ => &[],
    }
}

#[async_trait]
impl OutboxHandler for CacheInvalidationHandler {
    fn name(&self) -> &'static str {
        "cache_invalidation"
    }

    fn event_types(&self) -> &'static [&'static str] {
        &[
            types::PRODUCT_UPDATED,
            types::SETTINGS_UPDATED,
            types::MENU_UPDATED,
            types::PAGE_UPDATED,
            types::CONTENT_CHANGED,
            types::LOCALES_CHANGED,
            types::BOOKING_CREATED,
            types::BOOKING_CONFIRMED,
            types::BOOKING_MODIFIED,
            types::BOOKING_CANCELLED,
            types::BOOKING_EXPIRED,
            types::BOOKING_DECLINED,
            shop::VARIANT_UPDATED,
            shop::STOCK_CHANGED,
            shop::PROMOTION_UPDATED,
            reviews::UPDATED,
        ]
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<(), HandlerError> {
        for prefix in prefixes_for(&event.event_type) {
            let deleted = self
                .cache
                .delete_prefix(prefix)
                .await
                .map_err(|e| HandlerError::Retry(anyhow::anyhow!("redis: {e}")))?;
            tracing::debug!(event_id = event.id, prefix, deleted, "cache invalidated");
        }
        Ok(())
    }
}
