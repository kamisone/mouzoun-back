//! Caches dropped when a media file changes (`media.ready`, `media.updated`): its resolved
//! entries (`media:<id>:`), and the cached lists and pages of what uses it, found in
//! `media_usages` (catalog and shop entries for products, categories, places, crops and
//! variations; settings for `media_id` settings). Published pages are handled by the page cache
//! handler, which follows the `content.changed` event sent with every media change.

use std::collections::BTreeSet;

use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    db::operations::OutboxEvent,
    infra::cache::Cache,
    services::{
        cache_invalidation::{CATALOG_PREFIX, I18N_PREFIX, MEDIA_PREFIX, SETTINGS_PREFIX},
        outbox::types,
    },
    worker::{HandlerError, OutboxHandler},
};

pub struct MediaCacheHandler {
    db: PgPool,
    cache: Cache,
}

impl MediaCacheHandler {
    pub fn new(db: PgPool, cache: Cache) -> Self {
        Self { db, cache }
    }
}

/// Cache prefixes holding what uses a file of these entity types.
pub fn prefixes_for(entity_types: &BTreeSet<String>) -> Vec<&'static str> {
    let mut out = Vec::new();
    if entity_types.iter().any(|t| {
        matches!(
            t.as_str(),
            "product" | "category" | "place" | "farm_crop" | "variation_attribute"
        )
    }) {
        out.extend([CATALOG_PREFIX, I18N_PREFIX]);
    }
    if entity_types.contains("setting") {
        out.push(SETTINGS_PREFIX);
    }
    out
}

#[async_trait]
impl OutboxHandler for MediaCacheHandler {
    fn name(&self) -> &'static str {
        "media_cache"
    }

    fn event_types(&self) -> &'static [&'static str] {
        &[types::MEDIA_READY, types::MEDIA_UPDATED]
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<(), HandlerError> {
        let Some(id) = event
            .payload
            .get("media_id")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Uuid>().ok())
        else {
            return Ok(());
        };
        let retry = |e: redis::RedisError| HandlerError::Retry(anyhow::anyhow!("redis: {e}"));
        self.cache
            .delete_prefix(&format!("{MEDIA_PREFIX}{id}:"))
            .await
            .map_err(retry)?;
        let entity_types: BTreeSet<String> = sqlx::query_scalar!(
            r#"SELECT DISTINCT entity_type AS "t!" FROM media_usages WHERE media_id = $1"#,
            id
        )
        .fetch_all(&self.db)
        .await
        .map_err(|e| HandlerError::Retry(e.into()))?
        .into_iter()
        .collect();
        for prefix in prefixes_for(&entity_types) {
            self.cache.delete_prefix(prefix).await.map_err(retry)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_caches_of_what_uses_the_file_are_dropped() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert!(prefixes_for(&set(&["page", "page_section"])).is_empty());
        assert_eq!(
            prefixes_for(&set(&["product"])),
            vec![CATALOG_PREFIX, I18N_PREFIX]
        );
        assert_eq!(prefixes_for(&set(&["setting"])), vec![SETTINGS_PREFIX]);
    }
}
