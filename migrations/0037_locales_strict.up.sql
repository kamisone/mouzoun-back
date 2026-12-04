-- 0037_locales_strict: Spanish and German, strict locales and per-locale publication
-- (back/docs/i18n/README.md).
--
-- Until now `locales.is_active` meant both "editable in the admin" and "served on the public site".
-- It now means editable only; `is_public` says the public site serves the language. Existing rows
-- get is_public = is_active, so fr, en and ar behave exactly as before.
--
-- `publish_mode`: `fallback` (today: a missing field shows the default locale's value) or `strict`
-- (content appears only once complete and published in that language, never mixed). es and de
-- are strict. `fallback_code` is for what is not content (an email template or UI string missing
-- at runtime), never to fill a strict locale's content fields.

ALTER TABLE locales
    ADD COLUMN is_public     boolean NOT NULL DEFAULT false,
    ADD COLUMN publish_mode  text NOT NULL DEFAULT 'fallback' CHECK (publish_mode IN ('fallback', 'strict')),
    ADD COLUMN fallback_code text REFERENCES locales (code) ON UPDATE CASCADE ON DELETE SET NULL,
    ADD COLUMN hreflang      text,
    ADD COLUMN intl_locale   text,
    ADD COLUMN launched_at   timestamptz,
    ADD COLUMN launched_by   uuid REFERENCES users (id) ON DELETE SET NULL,
    ADD CONSTRAINT locales_fallback_not_self CHECK (fallback_code IS DISTINCT FROM code);

UPDATE locales SET is_public = is_active, hreflang = code,
    -- What the Nuxt app formatted with until now (app/utils/i18n-format.ts).
    intl_locale = CASE code WHEN 'fr' THEN 'fr-FR' WHEN 'en' THEN 'en-GB' WHEN 'ar' THEN 'ar-MA' ELSE code END;

INSERT INTO locales (code, name, native_name, is_rtl, is_default, is_active, is_public, publish_mode, hreflang, intl_locale, sort_order)
VALUES
    ('es', 'Spanish', 'Español', false, false, true, false, 'strict', 'es', 'es-ES', 4),
    ('de', 'German',  'Deutsch', false, false, true, false, 'strict', 'de', 'de-DE', 5)
ON CONFLICT (code) DO UPDATE SET is_active = true, publish_mode = 'strict', hreflang = EXCLUDED.hreflang,
    intl_locale = EXCLUDED.intl_locale, sort_order = EXCLUDED.sort_order;

UPDATE locales l SET fallback_code = v.fallback
FROM (VALUES ('es', 'en'), ('de', 'en'), ('en', 'fr'), ('ar', 'fr')) AS v (code, fallback)
WHERE l.code = v.code AND EXISTS (SELECT 1 FROM locales x WHERE x.code = v.fallback);

ALTER TABLE locales
    ALTER COLUMN hreflang SET NOT NULL,
    ALTER COLUMN intl_locale SET NOT NULL,
    -- The default locale is the last resort of every fallback: always public, never strict.
    ADD CONSTRAINT locales_default_public CHECK (NOT is_default OR (is_public AND is_active AND publish_mode = 'fallback'));

-- hreflang and intl_locale default to the code (a column default cannot read another column).
CREATE FUNCTION locales_defaults() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.hreflang := coalesce(NEW.hreflang, NEW.code);
    NEW.intl_locale := coalesce(NEW.intl_locale, NEW.code);
    RETURN NEW;
END $$;
CREATE TRIGGER locales_defaults BEFORE INSERT OR UPDATE ON locales FOR EACH ROW EXECUTE FUNCTION locales_defaults();

-- ---- Helpers for the public queries ----------------------------------------------------------
-- The public API joins each translation twice: the requested locale, then a fallback used
-- field by field (COALESCE). `content_fallback` is that fallback: the default locale for a
-- `fallback` locale, the locale itself for a `strict` one (so nothing from another language).
CREATE FUNCTION content_fallback(loc text) RETURNS text LANGUAGE sql STABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN l.publish_mode = 'strict' THEN l.code ELSE (SELECT d.code FROM locales d WHERE d.is_default) END
    FROM locales l WHERE l.code = loc
    UNION ALL SELECT (SELECT d.code FROM locales d WHERE d.is_default)
    LIMIT 1
$$;
CREATE FUNCTION locale_is_strict(loc text) RETURNS boolean LANGUAGE sql STABLE PARALLEL SAFE AS $$
    SELECT coalesce((SELECT publish_mode = 'strict' FROM locales WHERE code = loc), false)
$$;

-- ---- Per-locale publication of routable content -------------------------------------------------
-- `published_at`: live in that language (NULL = not published there). Only read for strict
-- locales: fallback locales keep today's rule (live whenever the parent is). Backfilled for the
-- rows of existing (fallback) locales whose parent is live, so nothing changes for fr, en and ar.
-- `reviewed_at`: when this translation was last checked against the default locale ("fr modifié
-- depuis la publication" when the default row's updated_at is later; warning only).

ALTER TABLE product_translations
    ADD COLUMN published_at timestamptz,
    ADD COLUMN reviewed_at  timestamptz;
UPDATE product_translations t SET published_at = now(), reviewed_at = now()
FROM products p, locales l
WHERE p.id = t.product_id AND l.code = t.locale AND l.publish_mode = 'fallback'
  AND p.status = 'published' AND p.deleted_at IS NULL;

ALTER TABLE page_translations
    ADD COLUMN published_at timestamptz,
    ADD COLUMN reviewed_at  timestamptz;
UPDATE page_translations t SET published_at = now(), reviewed_at = now()
FROM pages p, locales l
WHERE p.id = t.page_id AND l.code = t.locale AND l.publish_mode = 'fallback'
  AND p.status = 'published' AND p.deleted_at IS NULL;

ALTER TABLE category_translations
    ADD COLUMN published_at timestamptz,
    ADD COLUMN reviewed_at  timestamptz;
UPDATE category_translations t SET published_at = now(), reviewed_at = now()
FROM categories c, locales l
WHERE c.id = t.category_id AND l.code = t.locale AND l.publish_mode = 'fallback' AND c.is_active;

-- `content_changed_at`: last real change of the text (the editors rewrite every language on each
-- save, so `updated_at` moves even when nothing changed). A real change of a strict translation
-- also counts as reviewing it against the default locale.
CREATE FUNCTION translation_content_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    skip text[] := ARRAY['created_at', 'updated_at', 'published_at', 'reviewed_at', 'content_changed_at', 'search_vector'];
BEGIN
    IF TG_OP = 'INSERT' OR (to_jsonb(NEW) - skip) IS DISTINCT FROM (to_jsonb(OLD) - skip) THEN
        NEW.content_changed_at := now();
        IF TG_OP = 'UPDATE' AND locale_is_strict(NEW.locale) AND NEW.reviewed_at IS NOT DISTINCT FROM OLD.reviewed_at THEN
            NEW.reviewed_at := now();
        END IF;
    END IF;
    RETURN NEW;
END $$;

ALTER TABLE product_translations ADD COLUMN content_changed_at timestamptz;
ALTER TABLE page_translations ADD COLUMN content_changed_at timestamptz;
ALTER TABLE category_translations ADD COLUMN content_changed_at timestamptz;
UPDATE product_translations SET content_changed_at = updated_at;
UPDATE page_translations SET content_changed_at = updated_at;
UPDATE category_translations SET content_changed_at = updated_at;
ALTER TABLE product_translations ALTER COLUMN content_changed_at SET NOT NULL, ALTER COLUMN content_changed_at SET DEFAULT now();
ALTER TABLE page_translations ALTER COLUMN content_changed_at SET NOT NULL, ALTER COLUMN content_changed_at SET DEFAULT now();
ALTER TABLE category_translations ALTER COLUMN content_changed_at SET NOT NULL, ALTER COLUMN content_changed_at SET DEFAULT now();
CREATE TRIGGER product_translations_content_changed BEFORE INSERT OR UPDATE ON product_translations
    FOR EACH ROW EXECUTE FUNCTION translation_content_changed();
CREATE TRIGGER page_translations_content_changed BEFORE INSERT OR UPDATE ON page_translations
    FOR EACH ROW EXECUTE FUNCTION translation_content_changed();
CREATE TRIGGER category_translations_content_changed BEFORE INSERT OR UPDATE ON category_translations
    FOR EACH ROW EXECUTE FUNCTION translation_content_changed();

-- A published page revision is live in the fallback locales plus the strict locales listed here.
-- NULL on revisions published before this migration (no strict locale existed then).
ALTER TABLE page_revisions ADD COLUMN locales text[];

-- ---- Permission -------------------------------------------------------------------------------
INSERT INTO permissions (code, module, description) VALUES
    ('locales.manage', 'content', 'Manage languages: launch, withdraw, preview links');
INSERT INTO role_permissions (role_id, permission_code)
SELECT r.id, 'locales.manage' FROM roles r WHERE r.code IN ('super_admin', 'manager')
ON CONFLICT DO NOTHING;

-- ---- Reference labels (to be reviewed by a native speaker, docs/i18n/README.md) ----------------
INSERT INTO guest_category_translations (guest_category_id, locale, name, description)
SELECT g.id, v.locale, v.name, v.description
FROM guest_categories g
JOIN (VALUES
    ('adult',  'es', 'Adulto',      '12 años o más'),
    ('adult',  'de', 'Erwachsener', 'Ab 12 Jahren'),
    ('child',  'es', 'Niño',        'De 4 a 11 años'),
    ('child',  'de', 'Kind',        '4 bis 11 Jahre'),
    ('infant', 'es', 'Bebé',        'Menos de 4 años'),
    ('infant', 'de', 'Kleinkind',   'Unter 4 Jahren')
) AS v (code, locale, name, description) ON v.code = g.code::text
ON CONFLICT DO NOTHING;

-- URL segment of the shop (also defined in the Nuxt pages and the route registry) and the
-- mandatory payment-obligation button label.
UPDATE settings SET value = value || '{"es": "tienda", "de": "shop"}'::jsonb WHERE key = 'shop.route_prefix';
UPDATE settings SET value = value || '{"es": "Pedido con obligación de pago", "de": "Zahlungspflichtig bestellen"}'::jsonb
WHERE key = 'shop.checkout_button_label';
