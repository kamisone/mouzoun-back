UPDATE settings SET value = value - 'es' - 'de' WHERE key IN ('shop.route_prefix', 'shop.checkout_button_label');

DELETE FROM role_permissions WHERE permission_code = 'locales.manage';
DELETE FROM permissions WHERE code = 'locales.manage';

ALTER TABLE page_revisions DROP COLUMN locales;
DROP TRIGGER IF EXISTS category_translations_content_changed ON category_translations;
DROP TRIGGER IF EXISTS page_translations_content_changed ON page_translations;
DROP TRIGGER IF EXISTS product_translations_content_changed ON product_translations;
DROP FUNCTION IF EXISTS translation_content_changed();
ALTER TABLE category_translations DROP COLUMN published_at, DROP COLUMN reviewed_at, DROP COLUMN IF EXISTS content_changed_at;
ALTER TABLE page_translations DROP COLUMN published_at, DROP COLUMN reviewed_at, DROP COLUMN IF EXISTS content_changed_at;
ALTER TABLE product_translations DROP COLUMN published_at, DROP COLUMN reviewed_at, DROP COLUMN IF EXISTS content_changed_at;

DROP FUNCTION locale_is_strict(text);
DROP FUNCTION content_fallback(text);
DROP TRIGGER locales_defaults ON locales;
DROP FUNCTION locales_defaults();

-- Everything pointing at es/de: translation rows are deleted, other references (bookings,
-- orders, customers, slots...) move to the default locale, or NULL where allowed.
DO $$
DECLARE r record;
BEGIN
    FOR r IN SELECT cl.relname AS tbl, a.attname AS col, a.attnotnull AS notnull
             FROM pg_constraint c
             JOIN pg_class cl ON cl.oid = c.conrelid
             JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1]
             WHERE c.contype = 'f' AND c.confrelid = 'locales'::regclass AND cl.relname <> 'locales'
    LOOP
        IF r.tbl LIKE '%\_translations' THEN
            EXECUTE format('DELETE FROM %I WHERE %I IN (''es'', ''de'')', r.tbl, r.col);
        ELSIF r.notnull THEN
            EXECUTE format('UPDATE %I SET %I = (SELECT code FROM locales WHERE is_default) WHERE %I IN (''es'', ''de'')', r.tbl, r.col, r.col);
        ELSE
            EXECUTE format('UPDATE %I SET %I = NULL WHERE %I IN (''es'', ''de'')', r.tbl, r.col, r.col);
        END IF;
    END LOOP;
END $$;
UPDATE activities SET guide_languages = array_remove(array_remove(guide_languages, 'es'), 'de');
UPDATE locales SET fallback_code = NULL;
DELETE FROM locales WHERE code IN ('es', 'de');

ALTER TABLE locales
    DROP CONSTRAINT locales_default_public,
    DROP CONSTRAINT locales_fallback_not_self,
    DROP COLUMN launched_by,
    DROP COLUMN launched_at,
    DROP COLUMN intl_locale,
    DROP COLUMN hreflang,
    DROP COLUMN fallback_code,
    DROP COLUMN publish_mode,
    DROP COLUMN is_public;
