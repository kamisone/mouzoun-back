-- 0044_media_replace_pending: "Remplacer le fichier" keeps the current name and checksum until
-- the new version is processed; the new ones wait here and are copied over on success only.
ALTER TABLE media_assets
    ADD COLUMN pending_filename text,
    ADD COLUMN pending_checksum text CHECK (pending_checksum ~ '^[0-9a-f]{64}$');
