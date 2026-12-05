DELETE FROM settings WHERE key IN ('media.max_image_mb', 'media.max_image_megapixels', 'media.max_video_mb',
    'media.max_document_mb', 'media.trash_retention_days', 'media.alt_max_chars', 'media.allowed_svg');

DELETE FROM role_permissions WHERE permission_code IN ('media.read', 'media.delete');
DELETE FROM permissions WHERE code IN ('media.read', 'media.delete');

DROP TABLE media_jobs;
DROP TABLE media_tags;

ALTER TABLE media_asset_translations DROP CONSTRAINT media_asset_translations_alt_length;

ALTER TABLE media_folders DROP CONSTRAINT media_folders_parent_id_fkey,
    ADD CONSTRAINT media_folders_parent_id_fkey
        FOREIGN KEY (parent_id) REFERENCES media_folders (id) ON DELETE CASCADE;
ALTER TABLE media_folders DROP COLUMN sort_order;
-- The seeded folders stay (they may hold files by now).

DROP INDEX media_assets_list_idx;
DROP INDEX media_assets_checksum_idx;
DROP INDEX media_assets_kind_idx;
DROP INDEX media_assets_license_idx;
DROP INDEX media_assets_search_idx;
CREATE INDEX media_assets_recent_idx ON media_assets (created_at DESC) WHERE deleted_at IS NULL;

ALTER TABLE media_assets
    DROP COLUMN status, DROP COLUMN processing_error, DROP COLUMN processed_at, DROP COLUMN origin,
    DROP COLUMN version, DROP COLUMN is_decorative, DROP COLUMN dominant_color, DROP COLUMN has_alpha,
    DROP COLUMN is_animated, DROP COLUMN page_count, DROP COLUMN credit, DROP COLUMN license,
    DROP COLUMN license_expires_at, DROP COLUMN source_url, DROP COLUMN taken_at, DROP COLUMN camera,
    DROP COLUMN variants_spec, DROP COLUMN deleted_by, DROP COLUMN replaced_at, DROP COLUMN replaced_by,
    DROP COLUMN search_text;

DROP FUNCTION IF EXISTS media_search_text(text);
