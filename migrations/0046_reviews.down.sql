-- Reverts 0046_reviews. Request, photo, report and suppression rows are lost; reviews keep their
-- text, rating and status (archived reviews become rejected).

-- media_usages back to 0043 (before review_media is dropped).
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
             OR EXISTS (SELECT 1 FROM content_blocks b WHERE b.id::text = r.entity_id AND b.deleted_at IS NULL);

DELETE FROM email_templates WHERE code IN ('review_reminder', 'review_published', 'review_rejected',
    'review_reply', 'review_new_staff');
-- review_request goes back to the booking link variables (texts from 0014 / 0040 are restored
-- only where the 0046 texts are still in place).
DELETE FROM email_template_translations t USING email_templates e
WHERE e.id = t.email_template_id AND e.code = 'review_request' AND t.body_html LIKE '%review_stars.html%';
UPDATE email_templates SET variables = ARRAY['site', 'guest', 'booking'] WHERE code = 'review_request';
INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
SELECT e.id, v.locale, v.subject, v.body_html, ''
FROM (VALUES
    ('fr', $tpl$Comment s'est passé votre séjour à M'ssici ?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Merci pour votre visite, {{ guest.first_name }} !</h1>
<p>Nous espérons que vous gardez un beau souvenir de vos nuits sous les étoiles de M'ssici. Votre avis compte beaucoup pour notre petite équipe et aide d'autres voyageurs à nous découvrir.</p>
{{ button(booking.review_url, "Donner mon avis") }}
<p>Cela ne prend que deux minutes. Merci d'avance, et au plaisir de vous revoir !</p>
<p>L'équipe {{ site.name }}</p>$tpl$),
    ('en', $tpl$How was your stay in M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Thank you for visiting, {{ guest.first_name }}!</h1>
<p>We hope you keep fond memories of your nights under the stars in M'ssici. Your review means a lot to our small team and helps other travellers discover us.</p>
{{ button(booking.review_url, "Leave a review") }}
<p>It only takes two minutes. Thank you, and we hope to see you again!</p>
<p>The {{ site.name }} team</p>$tpl$),
    ('ar', $tpl$كيف كانت إقامتك في مسيسي؟$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">شكرًا على زيارتك يا {{ guest.first_name }}!</h1>
<p>نأمل أن تحتفظ بذكريات جميلة عن لياليك تحت نجوم مسيسي. رأيك يهم فريقنا الصغير كثيرًا ويساعد مسافرين آخرين على اكتشافنا.</p>
{{ button(booking.review_url, "شارك رأيك") }}
<p>لن يستغرق ذلك سوى دقيقتين. شكرًا مسبقًا، ونتمنى أن نراك مجددًا!</p>
<p>فريق {{ site.name }}</p>$tpl$),
    ('es', $tpl$¿Qué tal tu estancia en M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Gracias por tu visita, {{ guest.first_name }}!</h1>
<p>Esperamos que guardes un bonito recuerdo de tus noches bajo las estrellas de M'ssici. Tu opinión es muy importante para nuestro pequeño equipo y ayuda a otros viajeros a descubrirnos.</p>
{{ button(booking.review_url, "Dar mi opinión") }}
<p>Solo te llevará dos minutos. ¡Gracias de antemano, y esperamos volver a verte!</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
    ('de', $tpl$Wie war Ihr Aufenthalt in M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Danke für Ihren Besuch, {{ guest.first_name }}!</h1>
<p>Wir hoffen, Sie behalten Ihre Nächte unter dem Sternenhimmel von M'ssici in schöner Erinnerung. Ihre Meinung bedeutet unserem kleinen Team sehr viel und hilft anderen Reisenden, uns zu entdecken.</p>
{{ button(booking.review_url, "Bewertung abgeben") }}
<p>Es dauert nur zwei Minuten. Vielen Dank im Voraus, und wir freuen uns auf ein Wiedersehen!</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$)
) AS v (locale, subject, body_html)
JOIN email_templates e ON e.code = 'review_request'
JOIN locales l ON l.code = v.locale
ON CONFLICT (email_template_id, locale) DO NOTHING;

UPDATE settings SET value = value - 'reviews_technical_days' WHERE key = 'privacy.data_retention';
DELETE FROM settings WHERE key LIKE 'reviews.%';
INSERT INTO settings (key, group_name, value_type, value, is_public, description) VALUES
    ('email.review_request_days', 'email', 'number', '2', false, 'Days after the stay the review request is sent'),
    ('account.review_edit_days', 'account', 'number', '30', true, 'Days a guest can edit their review')
ON CONFLICT (key) DO NOTHING;

DELETE FROM notification_preferences WHERE category = 'review_alerts';
ALTER TABLE notification_preferences DROP CONSTRAINT notification_preferences_category_check;
ALTER TABLE notification_preferences ADD CONSTRAINT notification_preferences_category_check
    CHECK (category IN ('reminders', 'offers', 'reviews'));

DROP TABLE review_summaries;
DROP TABLE review_email_suppressions;
DROP TABLE review_reports;
DROP TABLE review_media;

DROP INDEX reviews_request_subject_uniq;
DROP INDEX reviews_public_idx;
DROP INDEX reviews_queue_idx;
DROP INDEX reviews_booking_idx;
DROP INDEX reviews_customer_idx;
DROP INDEX reviews_ip_hash_idx;
UPDATE reviews SET status = 'rejected' WHERE status = 'archived';
ALTER TABLE reviews
    DROP CONSTRAINT reviews_display_name_check,
    DROP CONSTRAINT reviews_subject_product_check,
    DROP CONSTRAINT reviews_rejected_needs_reason,
    DROP CONSTRAINT reviews_published_check,
    DROP CONSTRAINT reviews_featured_check,
    DROP CONSTRAINT reviews_reply_check,
    DROP COLUMN verified,
    DROP COLUMN subject_type,
    DROP COLUMN request_id,
    DROP COLUMN display_name,
    DROP COLUMN traveller_type,
    DROP COLUMN published_at,
    DROP COLUMN moderated_at,
    DROP COLUMN moderated_by,
    DROP COLUMN rejection_reason,
    DROP COLUMN rejection_note,
    DROP COLUMN moderation_note,
    DROP COLUMN reply_locale,
    DROP COLUMN reply_updated_at,
    DROP COLUMN reply_notified_at,
    DROP COLUMN published_notified_at,
    DROP COLUMN incentive_disclosure,
    DROP COLUMN consent_publish_at,
    DROP COLUMN ip_hash,
    DROP COLUMN edit_token_hash,
    DROP COLUMN edit_until;
ALTER TABLE reviews DROP CONSTRAINT reviews_status_check;
ALTER TABLE reviews ADD CONSTRAINT reviews_status_check CHECK (status IN ('pending', 'approved', 'rejected', 'spam'));
ALTER TABLE reviews DROP CONSTRAINT reviews_source_check;
ALTER TABLE reviews ADD CONSTRAINT reviews_source_check CHECK (source IN ('website', 'google', 'tripadvisor',
    'booking_com', 'airbnb', 'manual'));
CREATE INDEX reviews_product_idx ON reviews (product_id, status);
CREATE INDEX reviews_status_idx ON reviews (status, created_at DESC);

DROP TABLE review_requests;
