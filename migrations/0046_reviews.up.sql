-- 0046_reviews: guest reviews end to end (back/docs/reviews/README.md).
--
-- review_requests (one per booking or order, ever), the reviews columns the moderation needs
-- (subject, publication and moderation dates, rejection reason, reply language, consent),
-- photos (review_media), visitor reports, the review email suppression list, the summary read
-- model, settings, permissions and the six email templates.
--
-- Reviews copied from other sites are never stored (Google review policies): the `source` list
-- keeps only `website` and `manual`. The migration refuses to run if other sources exist.

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM reviews WHERE source NOT IN ('website', 'manual')) THEN
        RAISE EXCEPTION 'reviews from other sites (google, tripadvisor...) exist: remove them before 0046 (they must never be stored)';
    END IF;
END $$;

-- ---- Requests ----------------------------------------------------------------------------------
CREATE TABLE review_requests (
    id                  uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    booking_id          uuid REFERENCES bookings (id) ON DELETE SET NULL,
    order_id            uuid REFERENCES orders (id) ON DELETE SET NULL,
    customer_id         uuid REFERENCES customers (id) ON DELETE SET NULL,
    email               citext NOT NULL,
    locale              text NOT NULL REFERENCES locales (code) ON UPDATE CASCADE,
    -- SHA-256 of a 32-byte random token; the raw token exists only in the email.
    token_hash          bytea NOT NULL UNIQUE,
    -- The reminder carries its own token (the first one stays valid): the raw token of the first
    -- email is not kept anywhere, so it cannot be sent again.
    reminder_token_hash bytea UNIQUE,
    -- What the guest can rate, frozen at creation (the stay, the activities, the package).
    product_ids         uuid[] NOT NULL DEFAULT '{}',
    status              text NOT NULL DEFAULT 'scheduled' CHECK (status IN ('scheduled', 'sent', 'reminded',
                            'opened', 'completed', 'expired', 'cancelled', 'suppressed', 'bounced')),
    scheduled_for       timestamptz NOT NULL,
    sent_at             timestamptz,
    reminder_due_at     timestamptz,
    reminded_at         timestamptz,
    opened_at           timestamptz,
    completed_at        timestamptz,
    expires_at          timestamptz NOT NULL,
    cancel_reason       text,
    -- `now() - experience end` is how late the request was planned: shown in the admin.
    experience_ended_at timestamptz,
    created_at          timestamptz NOT NULL DEFAULT now(),
    updated_at          timestamptz NOT NULL DEFAULT now(),
    -- The booking or order may later be deleted (SET NULL): both NULL is then allowed.
    CHECK (num_nonnulls(booking_id, order_id) <= 1)
);
CREATE UNIQUE INDEX review_requests_booking_uniq ON review_requests (booking_id) WHERE booking_id IS NOT NULL;
CREATE UNIQUE INDEX review_requests_order_uniq ON review_requests (order_id) WHERE order_id IS NOT NULL;
CREATE INDEX review_requests_due_idx ON review_requests (scheduled_for) WHERE status = 'scheduled';
CREATE INDEX review_requests_reminder_idx ON review_requests (reminder_due_at)
    WHERE status IN ('sent', 'opened') AND reminded_at IS NULL;
CREATE INDEX review_requests_open_idx ON review_requests (expires_at)
    WHERE status IN ('scheduled', 'sent', 'reminded', 'opened');
CREATE INDEX review_requests_email_idx ON review_requests (email, created_at DESC);
CREATE INDEX review_requests_customer_idx ON review_requests (customer_id, created_at DESC);
CREATE TRIGGER review_requests_set_updated_at BEFORE UPDATE ON review_requests
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---- Reviews -----------------------------------------------------------------------------------
ALTER TABLE reviews DROP CONSTRAINT reviews_source_check;
ALTER TABLE reviews ADD CONSTRAINT reviews_source_check CHECK (source IN ('website', 'manual'));

-- `archived`: taken offline at the end of the retention period (reviews.retention_years), not
-- for a policy reason.
ALTER TABLE reviews DROP CONSTRAINT reviews_status_check;
ALTER TABLE reviews ADD CONSTRAINT reviews_status_check
    CHECK (status IN ('pending', 'approved', 'rejected', 'spam', 'archived'));

ALTER TABLE reviews
    ADD COLUMN subject_type         text NOT NULL DEFAULT 'camp' CHECK (subject_type IN ('camp', 'product')),
    ADD COLUMN request_id           uuid REFERENCES review_requests (id) ON DELETE SET NULL,
    ADD COLUMN display_name         text,
    ADD COLUMN traveller_type       text CHECK (traveller_type IN ('solo', 'couple', 'family', 'friends', 'group', 'business')),
    ADD COLUMN published_at         timestamptz,
    ADD COLUMN moderated_at         timestamptz,
    ADD COLUMN moderated_by         uuid REFERENCES users (id) ON DELETE SET NULL,
    ADD COLUMN rejection_reason     text CHECK (rejection_reason IN ('insult', 'personal_data', 'off_topic', 'spam',
                                        'conflict_of_interest', 'not_genuine', 'duplicate', 'other')),
    ADD COLUMN rejection_note       text,
    ADD COLUMN moderation_note      text,
    ADD COLUMN reply_locale         text REFERENCES locales (code) ON UPDATE CASCADE,
    ADD COLUMN reply_updated_at     timestamptz,
    ADD COLUMN reply_notified_at    timestamptz,
    ADD COLUMN published_notified_at timestamptz,
    ADD COLUMN incentive_disclosure text,
    ADD COLUMN consent_publish_at   timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN ip_hash              bytea,
    ADD COLUMN edit_token_hash      bytea,
    ADD COLUMN edit_until           timestamptz;

-- Backfill: the camp review is the one without a product; the public name is "First L.".
UPDATE reviews SET subject_type = CASE WHEN product_id IS NULL THEN 'camp' ELSE 'product' END;
UPDATE reviews SET display_name = CASE
        WHEN position(' ' IN btrim(author_name)) = 0 THEN btrim(author_name)
        ELSE split_part(btrim(author_name), ' ', 1) || ' '
             || upper(left(regexp_replace(btrim(author_name), '^.*\s', ''), 1)) || '.'
    END;
UPDATE reviews SET published_at = created_at WHERE status = 'approved';
UPDATE reviews SET moderated_at = updated_at WHERE status <> 'pending';
UPDATE reviews SET rejection_reason = 'other' WHERE status = 'rejected';
UPDATE reviews SET reply_locale = locale WHERE reply_body IS NOT NULL;
UPDATE reviews SET is_featured = false WHERE is_featured AND NOT (status = 'approved' AND body IS NOT NULL);

ALTER TABLE reviews
    ALTER COLUMN display_name SET NOT NULL,
    ADD CONSTRAINT reviews_display_name_check CHECK (btrim(display_name) <> ''),
    ADD COLUMN verified boolean GENERATED ALWAYS AS (booking_id IS NOT NULL OR order_id IS NOT NULL) STORED,
    ADD CONSTRAINT reviews_subject_product_check CHECK ((subject_type = 'product') = (product_id IS NOT NULL)),
    ADD CONSTRAINT reviews_rejected_needs_reason CHECK (status <> 'rejected' OR rejection_reason IS NOT NULL),
    ADD CONSTRAINT reviews_published_check CHECK (status <> 'approved' OR published_at IS NOT NULL),
    ADD CONSTRAINT reviews_featured_check CHECK (NOT is_featured OR (status = 'approved' AND body IS NOT NULL)),
    ADD CONSTRAINT reviews_reply_check CHECK (reply_body IS NULL OR reply_locale IS NOT NULL);

-- One review per request and subject (manual reviews have no request: not concerned).
CREATE UNIQUE INDEX reviews_request_subject_uniq ON reviews (request_id, subject_type, product_id)
    NULLS NOT DISTINCT WHERE request_id IS NOT NULL;
DROP INDEX reviews_product_idx;
DROP INDEX reviews_status_idx;
CREATE INDEX reviews_public_idx ON reviews (subject_type, product_id, status, published_at DESC);
CREATE INDEX reviews_queue_idx ON reviews (status, created_at);
CREATE INDEX reviews_booking_idx ON reviews (booking_id) WHERE booking_id IS NOT NULL;
CREATE INDEX reviews_customer_idx ON reviews (customer_id) WHERE customer_id IS NOT NULL;
CREATE INDEX reviews_ip_hash_idx ON reviews (ip_hash) WHERE ip_hash IS NOT NULL;

-- ---- Photos (moderated one by one) -------------------------------------------------------------
CREATE TABLE review_media (
    review_id  uuid NOT NULL REFERENCES reviews (id) ON DELETE CASCADE,
    media_id   uuid NOT NULL REFERENCES media_assets (id) ON DELETE RESTRICT,
    sort_order integer NOT NULL DEFAULT 0,
    status     text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (review_id, media_id)
);
CREATE UNIQUE INDEX review_media_media_uniq ON review_media (media_id);
CREATE TRIGGER review_media_set_updated_at BEFORE UPDATE ON review_media
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---- Media usages: guest photos are uses of their file (media library guard) ------------------
-- 0043's view plus review_media (the rest is unchanged).
CREATE OR REPLACE VIEW media_usages AS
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
             OR EXISTS (SELECT 1 FROM content_blocks b WHERE b.id::text = r.entity_id AND b.deleted_at IS NULL)
UNION ALL SELECT m.media_id, 'review', m.review_id::text, 'photo', NULL
          FROM review_media m;

-- ---- Reports (L111-7-2: anyone can flag a published review as doubtful) ----------------------
CREATE TABLE review_reports (
    id             uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    review_id      uuid NOT NULL REFERENCES reviews (id) ON DELETE CASCADE,
    reason         text NOT NULL CHECK (reason IN ('fake', 'offensive', 'personal_data', 'other')),
    details        text NOT NULL DEFAULT '' CHECK (char_length(details) <= 2000),
    reporter_email citext,
    ip_hash        bytea,
    status         text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'dismissed', 'actioned')),
    handled_by     uuid REFERENCES users (id) ON DELETE SET NULL,
    handled_at     timestamptz,
    handling_note  text,
    created_at     timestamptz NOT NULL DEFAULT now(),
    CHECK ((status = 'open') = (handled_at IS NULL))
);
CREATE INDEX review_reports_open_idx ON review_reports (created_at) WHERE status = 'open';
CREATE INDEX review_reports_review_idx ON review_reports (review_id);

-- ---- Suppression list of review emails (no global list exists) ---------------------------------
CREATE TABLE review_email_suppressions (
    email      citext PRIMARY KEY,
    reason     text NOT NULL CHECK (reason IN ('unsubscribed', 'bounced', 'complaint', 'erasure')),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- ---- Summary read model (rebuilt with every status change, same transaction) -------------------
CREATE TABLE review_summaries (
    subject_type      text NOT NULL CHECK (subject_type IN ('camp', 'product')),
    product_id        uuid REFERENCES products (id) ON DELETE CASCADE,
    review_count      integer NOT NULL DEFAULT 0 CHECK (review_count >= 0),
    rating_avg        numeric(3, 2),
    -- Count of 1★ … 5★, in that order.
    rating_histogram  integer[] NOT NULL DEFAULT '{0,0,0,0,0}' CHECK (cardinality(rating_histogram) = 5),
    -- {"cleanliness": {"avg": 4.8, "count": 12}, ...}
    sub_rating_avgs   jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(sub_rating_avgs) = 'object'),
    photo_count       integer NOT NULL DEFAULT 0 CHECK (photo_count >= 0),
    last_published_at timestamptz,
    updated_at        timestamptz NOT NULL DEFAULT now(),
    CHECK ((subject_type = 'product') = (product_id IS NOT NULL))
);
-- A primary key cannot hold the camp's NULL product: unique NULLS NOT DISTINCT instead.
CREATE UNIQUE INDEX review_summaries_subject_uniq ON review_summaries (subject_type, product_id) NULLS NOT DISTINCT;
CREATE TRIGGER review_summaries_set_updated_at BEFORE UPDATE ON review_summaries
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---- Staff alerts: who gets the "new review" email (user preference) --------------------------
ALTER TABLE notification_preferences DROP CONSTRAINT notification_preferences_category_check;
ALTER TABLE notification_preferences ADD CONSTRAINT notification_preferences_category_check
    CHECK (category IN ('reminders', 'offers', 'reviews', 'review_alerts'));

-- ---- Settings ---------------------------------------------------------------------------------
DELETE FROM settings WHERE key IN ('email.review_request_days', 'account.review_edit_days');

INSERT INTO settings (key, group_name, value_type, value, is_public, description) VALUES
    ('reviews.request.enabled',        'reviews', 'boolean', 'true',  false, 'Ask every guest for a review after the stay'),
    ('reviews.request.delay_hours',    'reviews', 'number',  '20',    false, 'Hours after departure (or the last activity) the request is sent'),
    ('reviews.request.send_window',    'reviews', 'json',    '{"start": "09:00", "end": "20:00"}', false, 'Requests are sent between these camp times (Africa/Casablanca)'),
    ('reviews.request.reminder_enabled', 'reviews', 'boolean', 'true', false, 'Send one reminder when the guest has not answered'),
    ('reviews.request.reminder_days',  'reviews', 'number',  '5',     false, 'Days after the request the reminder is sent'),
    ('reviews.request.ttl_days',       'reviews', 'number',  '60',    false, 'Days the review link stays valid'),
    ('reviews.request.cooldown_days',  'reviews', 'number',  '180',   false, 'A returning guest is asked at most once per period'),
    ('reviews.request.shop_orders',    'reviews', 'boolean', 'false', false, 'Also ask shop customers once their order is delivered or picked up'),
    ('reviews.edit_hours',             'reviews', 'number',  '48',    true,  'Hours the author can edit a review after sending it (or until moderation)'),
    ('reviews.photos.enabled',         'reviews', 'boolean', 'true',  true,  'Guests can add photos to their review'),
    ('reviews.photos.max',             'reviews', 'number',  '6',     true,  'Photos per review request'),
    ('reviews.min_count_to_display',   'reviews', 'number',  '3',     true,  'Reviews needed before a product shows its own stars (else the camp summary)'),
    ('reviews.min_count_for_criteria', 'reviews', 'number',  '3',     true,  'Answers needed before a sub-rating average is shown'),
    ('reviews.retention_years',        'reviews', 'number',  '5',     true,  'Years a published review stays online'),
    ('reviews.reply_email_enabled',    'reviews', 'boolean', 'true',  false, 'Tell the author when the camp replies to their review (once)'),
    ('reviews.criteria',               'reviews', 'json', $json$[
        {"code": "cleanliness",  "applies_to": "camp",          "sort_order": 10},
        {"code": "welcome",      "applies_to": "camp",          "sort_order": 20},
        {"code": "location",     "applies_to": "camp",          "sort_order": 30},
        {"code": "comfort",      "applies_to": "camp",          "sort_order": 40},
        {"code": "food",         "applies_to": "camp",          "sort_order": 50},
        {"code": "value",        "applies_to": "camp",          "sort_order": 60},
        {"code": "comfort",      "applies_to": "accommodation", "sort_order": 10},
        {"code": "cleanliness",  "applies_to": "accommodation", "sort_order": 20},
        {"code": "value",        "applies_to": "accommodation", "sort_order": 30},
        {"code": "guide",        "applies_to": "activity",      "sort_order": 10},
        {"code": "organisation", "applies_to": "activity",      "sort_order": 20},
        {"code": "value",        "applies_to": "activity",      "sort_order": 30},
        {"code": "organisation", "applies_to": "package",       "sort_order": 10},
        {"code": "value",        "applies_to": "package",       "sort_order": 20},
        {"code": "quality",      "applies_to": "shop_product",  "sort_order": 10},
        {"code": "value",        "applies_to": "shop_product",  "sort_order": 20}
    ]$json$, true, 'Sub-rating criteria per subject (labels in the UI strings: reviews.criteria.<code>)'),
    ('reviews.policy_page_id',         'reviews', 'json', 'null', true, 'The CMS page "Comment nous recueillons les avis" (linked from every review block, form and email)'),
    ('reviews.reply_templates',        'reviews', 'json', '[]', false, 'Reply starting points shown to moderators ([{label, locale, body}]), never sent automatically'),
    ('reviews.google.place_id',        'reviews', 'string',  '""',    false, 'Google Place ID of the camp (Place ID Finder)'),
    ('reviews.google.profile_url',     'reviews', 'string',  '""',    true,  'Public Google Maps link of the camp'),
    ('reviews.google.review_url',      'reviews', 'string',  '""',    false, 'Short "ask for reviews" link from the Google Business Profile manager (g.page/r/...); wins over the Place ID link'),
    ('reviews.google.show_link',       'reviews', 'boolean', 'true',  true,  'Show "See our Google reviews" and the share card after a review'),
    ('reviews.google.rating',          'reviews', 'json',    'null',  true,  'Google rating typed by hand (never merged with ours, never in JSON-LD)'),
    ('reviews.google.count',           'reviews', 'json',    'null',  true,  'Number of Google reviews typed by hand'),
    ('reviews.google.updated_on',      'reviews', 'json',    'null',  true,  'Date the Google rating above was copied')
ON CONFLICT (key) DO NOTHING;

UPDATE settings SET value = value || '{"reviews_technical_days": 365}'::jsonb
WHERE key = 'privacy.data_retention' AND NOT value ? 'reviews_technical_days';

-- ---- Email templates --------------------------------------------------------------------------
-- review_request existed (0014, 0040) with a link to a page that was never built: its texts are
-- replaced wherever they still use that link; edited texts without it are kept.
UPDATE email_templates SET variables = ARRAY['site', 'guest', 'review'] WHERE code = 'review_request';
DELETE FROM email_template_translations t USING email_templates e
WHERE e.id = t.email_template_id AND e.code = 'review_request' AND t.body_html LIKE '%booking.review_url%';

INSERT INTO email_templates (code, variables) VALUES
    ('review_request',   ARRAY['site', 'guest', 'review']),
    ('review_reminder',  ARRAY['site', 'guest', 'review']),
    ('review_published', ARRAY['site', 'guest', 'review']),
    ('review_rejected',  ARRAY['site', 'guest', 'review']),
    ('review_reply',     ARRAY['site', 'guest', 'review']),
    ('review_new_staff', ARRAY['site', 'reviews', 'admin_url'])
ON CONFLICT (code) DO NOTHING;

INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
SELECT e.id, v.locale, v.subject, v.body_html, ''
FROM (VALUES
-- review_request ---------------------------------------------------------------------------------
    ('review_request', 'fr', $tpl$Comment s'est passé votre séjour à M'ssici ?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Merci pour votre visite, {{ guest.first_name }} !</h1>
<p>Vous avez séjourné chez nous {{ review.experience_label }}. Quelle note donneriez-vous à votre séjour ?</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Donner mon avis") }}
<p>Cela prend environ 2 minutes. Votre avis aide d'autres voyageurs et notre petite équipe.</p>
<p>L'équipe {{ site.name }}</p>
{% include "review_footer.html" %}$tpl$),
    ('review_request', 'en', $tpl$How was your stay in M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Thank you for visiting, {{ guest.first_name }}!</h1>
<p>You stayed with us {{ review.experience_label }}. How would you rate your stay?</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Leave a review") }}
<p>It takes about 2 minutes. Your review helps other travellers and our small team.</p>
<p>The {{ site.name }} team</p>
{% include "review_footer.html" %}$tpl$),
    ('review_request', 'ar', $tpl$كيف كانت إقامتك في مسيسي؟$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">شكرًا على زيارتك يا {{ guest.first_name }}!</h1>
<p>أقمت عندنا {{ review.experience_label }}. كيف تقيّم إقامتك؟</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "شارك رأيك") }}
<p>لن يستغرق ذلك سوى دقيقتين تقريبًا. رأيك يساعد مسافرين آخرين وفريقنا الصغير.</p>
<p>فريق {{ site.name }}</p>
{% include "review_footer.html" %}$tpl$),
    ('review_request', 'es', $tpl$¿Qué tal tu estancia en M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Gracias por tu visita, {{ guest.first_name }}!</h1>
<p>Te alojaste con nosotros {{ review.experience_label }}. ¿Qué nota le darías a tu estancia?</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Dar mi opinión") }}
<p>Solo te llevará unos 2 minutos. Tu opinión ayuda a otros viajeros y a nuestro pequeño equipo.</p>
<p>El equipo de {{ site.name }}</p>
{% include "review_footer.html" %}$tpl$),
    ('review_request', 'de', $tpl$Wie war Ihr Aufenthalt in M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Danke für Ihren Besuch, {{ guest.first_name }}!</h1>
<p>Sie waren {{ review.experience_label }} bei uns. Wie bewerten Sie Ihren Aufenthalt?</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Bewertung abgeben") }}
<p>Das dauert etwa 2 Minuten. Ihre Bewertung hilft anderen Reisenden und unserem kleinen Team.</p>
<p>Ihr {{ site.name }}-Team</p>
{% include "review_footer.html" %}$tpl$),
-- review_reminder --------------------------------------------------------------------------------
    ('review_reminder', 'fr', $tpl$Un mot sur votre séjour à M'ssici ?$tpl$, $tpl$<p>Bonjour {{ guest.first_name }},</p>
<p>Il y a quelques jours, nous vous demandions votre avis sur votre séjour {{ review.experience_label }}. Si vous avez deux minutes, nous serions heureux de le lire, qu'il soit enthousiaste ou critique.</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Donner mon avis") }}
<p>Ce sera notre seul rappel. Merci !</p>
<p>L'équipe {{ site.name }}</p>
{% include "review_footer.html" %}$tpl$),
    ('review_reminder', 'en', $tpl$A word about your stay in M'ssici?$tpl$, $tpl$<p>Hello {{ guest.first_name }},</p>
<p>A few days ago we asked for your opinion on your stay {{ review.experience_label }}. If you have two minutes, we would be glad to read it, whether it is enthusiastic or critical.</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Leave a review") }}
<p>This is our only reminder. Thank you!</p>
<p>The {{ site.name }} team</p>
{% include "review_footer.html" %}$tpl$),
    ('review_reminder', 'ar', $tpl$كلمة عن إقامتك في مسيسي؟$tpl$, $tpl$<p>مرحبًا {{ guest.first_name }}،</p>
<p>طلبنا منك قبل أيام رأيك في إقامتك {{ review.experience_label }}. إن كانت لديك دقيقتان، يسعدنا أن نقرأه، سواء كان إيجابيًا أو نقديًا.</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "شارك رأيك") }}
<p>هذا تذكيرنا الوحيد. شكرًا لك!</p>
<p>فريق {{ site.name }}</p>
{% include "review_footer.html" %}$tpl$),
    ('review_reminder', 'es', $tpl$¿Unas palabras sobre tu estancia en M'ssici?$tpl$, $tpl$<p>Hola, {{ guest.first_name }}:</p>
<p>Hace unos días te pedimos tu opinión sobre tu estancia {{ review.experience_label }}. Si tienes dos minutos, nos encantará leerla, tanto si es entusiasta como crítica.</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Dar mi opinión") }}
<p>Es nuestro único recordatorio. ¡Gracias!</p>
<p>El equipo de {{ site.name }}</p>
{% include "review_footer.html" %}$tpl$),
    ('review_reminder', 'de', $tpl$Ein paar Worte zu Ihrem Aufenthalt in M'ssici?$tpl$, $tpl$<p>Hallo {{ guest.first_name }},</p>
<p>vor einigen Tagen haben wir Sie um Ihre Meinung zu Ihrem Aufenthalt {{ review.experience_label }} gebeten. Wenn Sie zwei Minuten haben, lesen wir sie gern, ob begeistert oder kritisch.</p>
{% include "review_stars.html" %}
{{ button(review.form_url, "Bewertung abgeben") }}
<p>Dies ist unsere einzige Erinnerung. Vielen Dank!</p>
<p>Ihr {{ site.name }}-Team</p>
{% include "review_footer.html" %}$tpl$),
-- review_published -------------------------------------------------------------------------------
    ('review_published', 'fr', $tpl$Votre avis est en ligne$tpl$, $tpl$<p>Bonjour {{ guest.first_name }},</p>
<p>Merci encore : votre avis est maintenant publié sur notre site.</p>
{{ button(review.url, "Voir mon avis") }}
{% include "review_google.html" %}
<p>L'équipe {{ site.name }}</p>$tpl$),
    ('review_published', 'en', $tpl$Your review is online$tpl$, $tpl$<p>Hello {{ guest.first_name }},</p>
<p>Thank you again: your review is now published on our website.</p>
{{ button(review.url, "See my review") }}
{% include "review_google.html" %}
<p>The {{ site.name }} team</p>$tpl$),
    ('review_published', 'ar', $tpl$رأيك منشور الآن$tpl$, $tpl$<p>مرحبًا {{ guest.first_name }}،</p>
<p>شكرًا مرة أخرى: رأيك منشور الآن على موقعنا.</p>
{{ button(review.url, "عرض رأيي") }}
{% include "review_google.html" %}
<p>فريق {{ site.name }}</p>$tpl$),
    ('review_published', 'es', $tpl$Tu opinión ya está publicada$tpl$, $tpl$<p>Hola, {{ guest.first_name }}:</p>
<p>Gracias de nuevo: tu opinión ya está publicada en nuestra web.</p>
{{ button(review.url, "Ver mi opinión") }}
{% include "review_google.html" %}
<p>El equipo de {{ site.name }}</p>$tpl$),
    ('review_published', 'de', $tpl$Ihre Bewertung ist online$tpl$, $tpl$<p>Hallo {{ guest.first_name }},</p>
<p>nochmals vielen Dank: Ihre Bewertung ist jetzt auf unserer Website veröffentlicht.</p>
{{ button(review.url, "Meine Bewertung ansehen") }}
{% include "review_google.html" %}
<p>Ihr {{ site.name }}-Team</p>$tpl$),
-- review_rejected --------------------------------------------------------------------------------
    ('review_rejected', 'fr', $tpl$Votre avis n'a pas pu être publié$tpl$, $tpl$<p>Bonjour {{ guest.first_name }},</p>
<p>Merci d'avoir pris le temps de nous écrire. Votre avis n'a pas pu être publié pour la raison suivante : <strong>{{ review.reason_label }}</strong>.</p>
{% if review.note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.note }}</p>{% endif %}
{% if review.edit_url %}{{ button(review.edit_url, "Modifier mon avis") }}{% endif %}
<p>Nous ne refusons jamais un avis parce qu'il est négatif. <a href="{{ review.policy_url }}" style="color:#a3461f;">Comment nous recueillons les avis</a></p>
<p>L'équipe {{ site.name }}</p>$tpl$),
    ('review_rejected', 'en', $tpl$Your review could not be published$tpl$, $tpl$<p>Hello {{ guest.first_name }},</p>
<p>Thank you for taking the time to write to us. Your review could not be published for the following reason: <strong>{{ review.reason_label }}</strong>.</p>
{% if review.note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.note }}</p>{% endif %}
{% if review.edit_url %}{{ button(review.edit_url, "Edit my review") }}{% endif %}
<p>We never refuse a review because it is negative. <a href="{{ review.policy_url }}" style="color:#a3461f;">How we collect reviews</a></p>
<p>The {{ site.name }} team</p>$tpl$),
    ('review_rejected', 'ar', $tpl$تعذّر نشر رأيك$tpl$, $tpl$<p>مرحبًا {{ guest.first_name }}،</p>
<p>شكرًا لأنك خصصت وقتًا للكتابة إلينا. تعذّر نشر رأيك للسبب التالي: <strong>{{ review.reason_label }}</strong>.</p>
{% if review.note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.note }}</p>{% endif %}
{% if review.edit_url %}{{ button(review.edit_url, "تعديل رأيي") }}{% endif %}
<p>لا نرفض أي رأي لأنه سلبي. <a href="{{ review.policy_url }}" style="color:#a3461f;">كيف نجمع الآراء</a></p>
<p>فريق {{ site.name }}</p>$tpl$),
    ('review_rejected', 'es', $tpl$No hemos podido publicar tu opinión$tpl$, $tpl$<p>Hola, {{ guest.first_name }}:</p>
<p>Gracias por dedicar tiempo a escribirnos. No hemos podido publicar tu opinión por el siguiente motivo: <strong>{{ review.reason_label }}</strong>.</p>
{% if review.note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.note }}</p>{% endif %}
{% if review.edit_url %}{{ button(review.edit_url, "Modificar mi opinión") }}{% endif %}
<p>Nunca rechazamos una opinión por ser negativa. <a href="{{ review.policy_url }}" style="color:#a3461f;">Cómo recogemos las opiniones</a></p>
<p>El equipo de {{ site.name }}</p>$tpl$),
    ('review_rejected', 'de', $tpl$Ihre Bewertung konnte nicht veröffentlicht werden$tpl$, $tpl$<p>Hallo {{ guest.first_name }},</p>
<p>danke, dass Sie sich die Zeit genommen haben. Ihre Bewertung konnte aus folgendem Grund nicht veröffentlicht werden: <strong>{{ review.reason_label }}</strong>.</p>
{% if review.note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.note }}</p>{% endif %}
{% if review.edit_url %}{{ button(review.edit_url, "Bewertung ändern") }}{% endif %}
<p>Wir lehnen nie eine Bewertung ab, weil sie negativ ist. <a href="{{ review.policy_url }}" style="color:#a3461f;">Wie wir Bewertungen sammeln</a></p>
<p>Ihr {{ site.name }}-Team</p>$tpl$),
-- review_reply -----------------------------------------------------------------------------------
    ('review_reply', 'fr', $tpl${{ site.name }} a répondu à votre avis$tpl$, $tpl$<p>Bonjour {{ guest.first_name }},</p>
<p>Nous avons répondu à votre avis :</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.reply }}</p>
{{ button(review.url, "Voir l'avis et la réponse") }}
<p>L'équipe {{ site.name }}</p>$tpl$),
    ('review_reply', 'en', $tpl${{ site.name }} replied to your review$tpl$, $tpl$<p>Hello {{ guest.first_name }},</p>
<p>We have replied to your review:</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.reply }}</p>
{{ button(review.url, "See the review and the reply") }}
<p>The {{ site.name }} team</p>$tpl$),
    ('review_reply', 'ar', $tpl$ردّ {{ site.name }} على رأيك$tpl$, $tpl$<p>مرحبًا {{ guest.first_name }}،</p>
<p>لقد رددنا على رأيك:</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.reply }}</p>
{{ button(review.url, "عرض الرأي والرد") }}
<p>فريق {{ site.name }}</p>$tpl$),
    ('review_reply', 'es', $tpl${{ site.name }} ha respondido a tu opinión$tpl$, $tpl$<p>Hola, {{ guest.first_name }}:</p>
<p>Hemos respondido a tu opinión:</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.reply }}</p>
{{ button(review.url, "Ver la opinión y la respuesta") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
    ('review_reply', 'de', $tpl${{ site.name }} hat auf Ihre Bewertung geantwortet$tpl$, $tpl$<p>Hallo {{ guest.first_name }},</p>
<p>wir haben auf Ihre Bewertung geantwortet:</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ review.reply }}</p>
{{ button(review.url, "Bewertung und Antwort ansehen") }}
<p>Ihr {{ site.name }}-Team</p>$tpl$),
-- review_new_staff (to moderators) ---------------------------------------------------------------
    ('review_new_staff', 'fr', $tpl${{ reviews.count }} nouvel(s) avis à modérer$tpl$, $tpl$<p>{{ reviews.count }} avis attend(ent) votre modération :</p>
<ul>{% for r in reviews.items %}<li><strong>{{ r.rating }}/5</strong> · {{ r.subject }} · {{ r.display_name }} : {{ r.excerpt }}</li>{% endfor %}</ul>
{{ button(admin_url, "Ouvrir la modération") }}
<p>Rappel : on ne rejette jamais un avis parce qu'il est négatif.</p>$tpl$),
    ('review_new_staff', 'en', $tpl${{ reviews.count }} new review(s) to moderate$tpl$, $tpl$<p>{{ reviews.count }} review(s) waiting for moderation:</p>
<ul>{% for r in reviews.items %}<li><strong>{{ r.rating }}/5</strong> · {{ r.subject }} · {{ r.display_name }}: {{ r.excerpt }}</li>{% endfor %}</ul>
{{ button(admin_url, "Open moderation") }}
<p>Reminder: a review is never rejected because it is negative.</p>$tpl$),
    ('review_new_staff', 'ar', $tpl${{ reviews.count }} رأي جديد بانتظار المراجعة$tpl$, $tpl$<p>{{ reviews.count }} رأي بانتظار مراجعتك:</p>
<ul>{% for r in reviews.items %}<li><strong>{{ r.rating }}/5</strong> · {{ r.subject }} · {{ r.display_name }}: {{ r.excerpt }}</li>{% endfor %}</ul>
{{ button(admin_url, "فتح المراجعة") }}
<p>تذكير: لا يُرفض أي رأي لأنه سلبي.</p>$tpl$),
    ('review_new_staff', 'es', $tpl${{ reviews.count }} opinión(es) nueva(s) por moderar$tpl$, $tpl$<p>{{ reviews.count }} opinión(es) esperan tu moderación:</p>
<ul>{% for r in reviews.items %}<li><strong>{{ r.rating }}/5</strong> · {{ r.subject }} · {{ r.display_name }}: {{ r.excerpt }}</li>{% endfor %}</ul>
{{ button(admin_url, "Abrir la moderación") }}
<p>Recordatorio: nunca se rechaza una opinión por ser negativa.</p>$tpl$),
    ('review_new_staff', 'de', $tpl${{ reviews.count }} neue Bewertung(en) zu prüfen$tpl$, $tpl$<p>{{ reviews.count }} Bewertung(en) warten auf Ihre Prüfung:</p>
<ul>{% for r in reviews.items %}<li><strong>{{ r.rating }}/5</strong> · {{ r.subject }} · {{ r.display_name }}: {{ r.excerpt }}</li>{% endfor %}</ul>
{{ button(admin_url, "Moderation öffnen") }}
<p>Zur Erinnerung: Eine Bewertung wird nie abgelehnt, weil sie negativ ist.</p>$tpl$)
) AS v (code, locale, subject, body_html)
JOIN email_templates e ON e.code = v.code
JOIN locales l ON l.code = v.locale
ON CONFLICT (email_template_id, locale) DO NOTHING;
