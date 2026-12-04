-- 0039_email_locale_fallback: an email sent in another language than its recipient's (the
-- template is not translated yet: the language's `fallback_code` chain was used, es → en → fr)
-- keeps the language that was wanted, so the email log shows it (back/docs/i18n/README.md).
ALTER TABLE email_log ADD COLUMN requested_locale text;
COMMENT ON COLUMN email_log.requested_locale IS
    'Language wanted when the template was missing in it (NULL: sent in the language wanted)';
