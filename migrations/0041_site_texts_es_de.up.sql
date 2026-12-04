-- 0041_site_texts_es_de: the site texts (`localized_text` settings) in Spanish and German, so the
-- launch checklist's "Site texts translated" passes: the tagline under the logo and the postal
-- address (site and email footers). Only fills a language that is empty: a value already set is
-- kept. To be read by a native speaker with the rest (back/docs/i18n/README.md).

UPDATE settings s
SET value = s.value || (
        SELECT COALESCE(jsonb_object_agg(v.locale, v.text), '{}'::jsonb)
        FROM (VALUES
            ('site.tagline',    'es', 'Camping en el corazón del desierto, en M''ssici'),
            ('site.tagline',    'de', 'Camping im Herzen der Wüste, in M''ssici'),
            ('contact.address', 'es', 'M''ssici, cerca de Alnif y Rissani, Marruecos'),
            ('contact.address', 'de', 'M''ssici, nahe Alnif und Rissani, Marokko')
        ) AS v (key, locale, text)
        WHERE v.key = s.key AND btrim(COALESCE(s.value->>v.locale, '')) = ''
    )
WHERE s.key IN ('site.tagline', 'contact.address') AND s.value_type = 'localized_text';
