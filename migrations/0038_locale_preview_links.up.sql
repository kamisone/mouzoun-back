-- 0038_locale_preview_links: read-only links to browse a language before it is public
-- (Admin › Paramètres › Langues, back/docs/i18n/README.md). The token is shown once; only its
-- SHA-256 is stored. A link is valid until `expires_at` unless revoked.

CREATE TABLE locale_preview_links (
    id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    locale     text NOT NULL REFERENCES locales (code) ON UPDATE CASCADE ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE,
    label      text,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    created_by uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);
CREATE INDEX locale_preview_links_locale_idx ON locale_preview_links (locale, expires_at);
