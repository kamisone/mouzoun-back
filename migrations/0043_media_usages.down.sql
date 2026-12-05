DROP VIEW media_usages;
DELETE FROM media_jobs WHERE kind = 'purge_version';
ALTER TABLE media_jobs DROP CONSTRAINT media_jobs_kind_check,
    ADD CONSTRAINT media_jobs_kind_check CHECK (kind IN ('process', 'regenerate', 'focal'));
ALTER TABLE media_assets DROP COLUMN pending_version;
DROP TABLE media_references;
