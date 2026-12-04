DELETE FROM email_template_translations
WHERE locale IN ('es', 'de')
  AND created_at = TIMESTAMPTZ '2026-12-04 00:00:00+00'
  AND updated_at = TIMESTAMPTZ '2026-12-04 00:00:00+00';
