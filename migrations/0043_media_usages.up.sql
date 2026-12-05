-- 0043_media_usages: "où est utilisé ce fichier ?" (back/docs/media/README.md).
--
-- `media_usages` answers it from every reference to a media asset: each foreign key (guarded by
-- an integration test: a new media column must be added here), the galleries expanded to their
-- owners, the `media_id` settings, the page builder's references (`content_block_refs`) and the
-- live (published or scheduled) page revisions. `media_references` holds what the view cannot
-- see (image URLs written in HTML sections), rebuilt by the API with its owner.
-- Owners that are soft-deleted do not count. `entity_id` is text: settings and section types
-- have text keys.

CREATE TABLE media_references (
    media_id    uuid NOT NULL REFERENCES media_assets (id) ON DELETE RESTRICT,
    entity_type text NOT NULL,
    entity_id   text NOT NULL,
    field       text NOT NULL,
    locale      text,
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX media_references_uniq
    ON media_references (media_id, entity_type, entity_id, field, COALESCE(locale, ''));
CREATE INDEX media_references_owner_idx ON media_references (entity_type, entity_id);

-- "Remplacer le fichier": the new version being processed while the current one is served.
ALTER TABLE media_assets ADD COLUMN pending_version integer CHECK (pending_version > version);

-- The worker also deletes a replaced version's files (a week later) and purges the trash.
ALTER TABLE media_jobs DROP CONSTRAINT media_jobs_kind_check,
    ADD CONSTRAINT media_jobs_kind_check
        CHECK (kind IN ('process', 'regenerate', 'focal', 'purge_version'));

CREATE VIEW media_usages AS
          SELECT cover_media_id AS media_id, 'category'::text AS entity_type, id::text AS entity_id,
                 'cover'::text AS field, NULL::text AS locale
          FROM categories WHERE cover_media_id IS NOT NULL
UNION ALL SELECT cover_media_id, 'place', id::text, 'cover', NULL
          FROM places WHERE cover_media_id IS NOT NULL AND deleted_at IS NULL
UNION ALL SELECT gi.media_id, 'place', p.id::text, 'gallery', NULL
          FROM places p JOIN gallery_items gi ON gi.gallery_id = p.gallery_id WHERE p.deleted_at IS NULL
UNION ALL SELECT cover_media_id, 'farm_crop', id::text, 'cover', NULL
          FROM farm_crops WHERE cover_media_id IS NOT NULL
UNION ALL SELECT cover_media_id, 'product', id::text, 'cover', NULL
          FROM products WHERE cover_media_id IS NOT NULL AND deleted_at IS NULL
UNION ALL SELECT video_media_id, 'product', id::text, 'video', NULL
          FROM products WHERE video_media_id IS NOT NULL AND deleted_at IS NULL
UNION ALL SELECT gi.media_id, 'product', p.id::text, 'gallery', NULL
          FROM products p JOIN gallery_items gi ON gi.gallery_id = p.gallery_id WHERE p.deleted_at IS NULL
UNION ALL SELECT t.og_media_id, 'product', t.product_id::text, 'og_image', t.locale
          FROM product_translations t JOIN products p ON p.id = t.product_id
          WHERE t.og_media_id IS NOT NULL AND p.deleted_at IS NULL
UNION ALL SELECT s.media_id, 'product', s.product_id::text, 'itinerary', NULL
          FROM itinerary_steps s JOIN products p ON p.id = s.product_id
          WHERE s.media_id IS NOT NULL AND p.deleted_at IS NULL
UNION ALL SELECT ov.swatch_media_id, 'product', o.product_id::text, 'swatch', NULL
          FROM product_option_values ov JOIN product_options o ON o.id = ov.option_id
          WHERE ov.swatch_media_id IS NOT NULL
UNION ALL SELECT v.cover_media_id, 'product', v.product_id::text, 'variant_image', NULL
          FROM product_variants v WHERE v.cover_media_id IS NOT NULL AND v.deleted_at IS NULL
UNION ALL SELECT vm.media_id, 'product', v.product_id::text, 'variant_gallery', NULL
          FROM product_variant_media vm JOIN product_variants v ON v.id = vm.variant_id
          WHERE v.deleted_at IS NULL
UNION ALL SELECT swatch_media_id, 'variation_attribute', attribute_id::text, 'swatch', NULL
          FROM variation_values WHERE swatch_media_id IS NOT NULL
UNION ALL SELECT cover_media_id, 'page', id::text, 'cover', NULL
          FROM pages WHERE cover_media_id IS NOT NULL AND deleted_at IS NULL
UNION ALL SELECT t.og_media_id, 'page', t.page_id::text, 'og_image', t.locale
          FROM page_translations t JOIN pages p ON p.id = t.page_id
          WHERE t.og_media_id IS NOT NULL AND p.deleted_at IS NULL
UNION ALL SELECT media_id, 'banner', id::text, 'image', NULL
          FROM banners WHERE media_id IS NOT NULL
UNION ALL SELECT preview_media_id, 'section_type', code, 'preview', NULL
          FROM section_types WHERE preview_media_id IS NOT NULL
UNION ALL SELECT pdf_media_id, 'invoice', id::text, 'pdf', NULL
          FROM invoices WHERE pdf_media_id IS NOT NULL
UNION ALL SELECT avatar_media_id, 'user', id::text, 'avatar', NULL
          FROM users WHERE avatar_media_id IS NOT NULL
UNION ALL SELECT (value #>> '{}')::uuid, 'setting', key::text, 'value', NULL
          FROM settings
          WHERE value_type = 'media_id'
            AND value #>> '{}' ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
UNION ALL SELECT x.ref_id, 'page_section', b.id::text, 'section', NULL
          FROM content_block_refs x JOIN content_blocks b ON b.id = x.block_id
          WHERE x.ref_type = 'media' AND b.deleted_at IS NULL
UNION ALL SELECT gi.media_id, 'page_section', b.id::text, 'gallery', NULL
          FROM content_block_refs x JOIN content_blocks b ON b.id = x.block_id
          JOIN gallery_items gi ON gi.gallery_id = x.ref_id
          WHERE x.ref_type = 'gallery' AND b.deleted_at IS NULL
UNION ALL SELECT (r ->> 'ref_id')::uuid, 'page', pr.page_id::text, 'published', NULL
          FROM page_revisions pr CROSS JOIN LATERAL jsonb_array_elements(pr.snapshot -> 'refs') r
          WHERE pr.status IN ('published', 'scheduled') AND r ->> 'ref_type' = 'media'
UNION ALL SELECT gi.media_id, 'page', pr.page_id::text, 'published', NULL
          FROM page_revisions pr CROSS JOIN LATERAL jsonb_array_elements(pr.snapshot -> 'refs') r
          JOIN gallery_items gi ON gi.gallery_id = (r ->> 'ref_id')::uuid
          WHERE pr.status IN ('published', 'scheduled') AND r ->> 'ref_type' = 'gallery'
UNION ALL SELECT r.media_id, r.entity_type, r.entity_id, r.field, r.locale
          FROM media_references r
          WHERE r.entity_type <> 'page_section'
             OR EXISTS (SELECT 1 FROM content_blocks b WHERE b.id::text = r.entity_id AND b.deleted_at IS NULL);

COMMENT ON VIEW media_usages IS
    'Every use of a media asset (modules::media::usages). Add each new media column here: tests/it/media_usages.rs fails otherwise.';
