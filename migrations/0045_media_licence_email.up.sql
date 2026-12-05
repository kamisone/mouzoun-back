-- 0045_media_licence_email: the weekly staff email listing the media files whose licence ends
-- within 30 days (sent by the media worker to the users who manage media: media.write).
WITH t AS (
    INSERT INTO email_templates (code, variables) VALUES ('staff_media_licences', ARRAY['site', 'files', 'admin_url'])
    ON CONFLICT (code) DO NOTHING RETURNING id
)
INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
SELECT t.id, v.locale, v.subject, v.body_html, ''
FROM t, (VALUES
    ('fr', $tpl$Licences de photos à renouveler ({{ files | length }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-size:20px;">Licences bientôt expirées</h1>
<p>La licence de ces fichiers de la médiathèque se termine dans les 30 jours. Renouvelez-la, ou remplacez le fichier là où il est utilisé.</p>
<ul>{% for f in files %}<li>{{ f.name }} — {{ date(f.expires_on) }}{% if f.credit %} ({{ f.credit }}){% endif %}</li>{% endfor %}</ul>
{{ button(admin_url, "Ouvrir la médiathèque") }}$tpl$),
    ('en', $tpl$Photo licences to renew ({{ files | length }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-size:20px;">Licences ending soon</h1>
<p>The licence of these media library files ends within 30 days. Renew it, or replace the file where it is used.</p>
<ul>{% for f in files %}<li>{{ f.name }} — {{ date(f.expires_on) }}{% if f.credit %} ({{ f.credit }}){% endif %}</li>{% endfor %}</ul>
{{ button(admin_url, "Open the media library") }}$tpl$),
    ('ar', $tpl$تراخيص صور يجب تجديدها ({{ files | length }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-size:20px;">تراخيص تنتهي قريبًا</h1>
<p>ينتهي ترخيص هذه الملفات من مكتبة الوسائط خلال 30 يومًا. جدّده أو استبدل الملف حيث يُستخدم.</p>
<ul>{% for f in files %}<li>{{ f.name }} — {{ date(f.expires_on) }}{% if f.credit %} ({{ f.credit }}){% endif %}</li>{% endfor %}</ul>
{{ button(admin_url, "فتح مكتبة الوسائط") }}$tpl$)
) AS v (locale, subject, body_html);
