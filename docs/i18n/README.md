# Languages: strict locales, per-language publication, Spanish and German

Code: `back/src/modules/i18n/` (locales, completeness, publication, Langues, Traductions, preview
links), `back/src/modules/emails/` (Admin › E-mails), `back/src/services/email/` (template choice,
formatting), `front/server/middleware/locale-gate.ts` (public languages, root `/`, preview,
withdrawal), `front/server/plugins/locale-preview.ts`, `front/app/plugins/public-locales.ts`,
`front/app/composables/usePublicLocales.ts` and `useAdminLocales.ts`.
Migrations `0037_locales_strict`, `0038_locale_preview_links`, `0039_email_locale_fallback`,
`0040_email_es_de`, `0041_site_texts_es_de` (tagline and address in es/de, only where empty).
Permissions: `locales.manage` (super_admin, manager) for Langues; `content.read` for Traductions
and E-mails (read); publishing a translation needs the entity's own publish permission
(`products.write`, `shop.catalog`, `content.publish`); editing emails needs `content.publish`.

## The locale model (`locales`)

| column | meaning |
|---|---|
| `is_active` | editable in the admin: translation tabs, completeness, Traductions |
| `is_public` | served on the public site: routes, switcher, sitemaps, hreflang, `/` negotiation |
| `publish_mode` | `fallback` (fr, en, ar: a missing field shows the default language's value, as before) or `strict` (es, de: content appears only once complete **and** published in that language, never mixed with another language) |
| `fallback_code` | language of what is **not** content when missing: an email template, a UI string. es → en, de → en, en → fr, ar → fr. Never used to fill a strict language's content |
| `hreflang` | value of `hreflang` and `<html lang>` (`es`, `de`: no region) |
| `intl_locale` | BCP 47 tag of number and date formats (`es-ES`, `de-DE`; fr-FR, en-GB, ar-MA) |
| `launched_at`, `launched_by` | first launch; a language with `launched_at` that is not public is **withdrawn** |

The default language (fr) is always active, public and in `fallback` mode (database constraint).
Changing the default language is not offered.

## The publish rule: complete before live

`modules/i18n/completeness.rs` is the single rule, used by the editors' tab markers, the publish
actions, the save guard, Traductions and the launch checklist.

A field is required in a language when it is always required (name, slug, short description,
title) or when the default language fills it (a description, a non-empty list, an itinerary
step's text, every text of a page section). Owned children count: itinerary steps, the product's
published FAQs, alt texts of the cover and gallery images, shop texts and the product's own
options, page-builder sections and items (unless hidden in that language with `hidden_locales`
or hidden altogether), gallery photos' alt texts. SEO title and description are warnings. A text
identical to the French one word for word is complete but listed as "Identique au français".

Shared data (rate plans, cancellation policies, guest categories, seasons, taxes, amenities, tags,
product categories, extras) is checked once per language by the launch checklist.

**Per-language publication** (strict languages only): products and categories
(`{product,category}_translations.published_at`), pages (the published revision's `locales`,
mirrored in `page_translations.published_at`). Rules, enforced by the API:

- publishing in a strict language needs the entity live in French and complete (422
  `translation_incomplete` with the missing paths, or `not_published_by_default`);
- a save that makes a published strict translation incomplete is refused (422
  `translation_would_be_incomplete`); `?unpublish_locale=de` saves and takes that language
  offline in the same transaction (the editors ask "Cette modification retire … Continuer ?");
- itinerary steps cannot be hidden per language: a new French step needs its translation or
  the language taken offline. Page sections can be hidden per language (`hidden_locales`);
- a page publication lists the strict languages it is live in (dialog with only complete ones
  tickable); a language left unticked leaves the site with that publication;
- unpublishing in French takes the entity off everywhere (its own status, as before);
- every per-language publish or unpublish writes an audit row, an outbox event and, on
  unpublish, an inactive redirect from that language's URL to the French one.

**"fr modifié"** (warning, never unpublishes): products and categories when the French
translation's text changed after the strict one was published or reviewed (`content_changed_at`
vs `reviewed_at`); pages when their French title, excerpt or SEO texts changed after the last
publication that included the language. Cleared by saving the strict translation, publishing a
page with that language, or "Marquer comme revu".

**Public side**: in a strict language the API serves only what is published in it (404
otherwise; absent from listings, search, related products, page-builder grids, shop sections,
links, hreflang and sitemaps), and never fills a field from another language. Reviews keep their
own language.

## Admin

- **Editors** read the active languages (`GET /v1/admin/locales`, `useAdminLocales`): catalog
  (stays, activities, packages, extras), shop products, product and shop categories, variations,
  shipping, promotions, shop and pricing settings, page builder, image alt texts, emails. Tabs show
  ✓, "N manquants" (red in strict languages), Publié / Non publié, "fr modifié"; the missing
  fields are listed under the tabs (a click focuses the field). In another language than French,
  the French text is shown above the fields ("Afficher le français", remembered) with "Copier".
  A **Publication par langue** block publishes, unpublishes or marks as reviewed.
- **Traductions** (`/admin/translations`): matrix per type and language ("publiés / complets /
  total" of the entities live in French, drafts apart); the list of what is left (Manquant,
  Incomplet, Complet non publié, fr modifié, Identique au français) filtered in the URL, each row
  opening the editor with `?locale=es&focus=translations.es.short_description`; "Publier tous les
  complets" for one language and one type; CSV export (`Accept: text/csv`). Built in one batch
  from `completeness()` and cached in Redis (`i18n:status:report`), dropped by every content
  event. Legal pages are left out of strict languages (see below).
- **E-mails** (`/admin/emails`): every template with its state per language; editor with one tab
  per language, its variables, preview and "Envoyer un test" (to yourself, subject `[TEST]`, and
  `[DE → EN]` while German is missing). Staff emails (`staff_*`) stay in French.

## Launching or withdrawing a language (Paramètres › Langues)

The screen lists every language: active in the admin, public, mode, fallback, formats, order,
launch date and how much is published. **Mettre en ligne** runs the checklist; blocking items:
shared data translated, every `localized_text` setting filled in French translated, customer
email templates complete (subject and HTML body), the home page published in that language.
Warnings: legal pages in that language or its fallback, content published compared with French,
translations to review, missing SEO texts. UI strings are always complete: the parity test
(`front/tests/unit/i18n-parity.spec.ts`) fails the build otherwise.

Launch and withdrawal are one transaction each, audited, with a `locales.changed` outbox event
(catalog, pages, menus, settings, translation status and sitemaps rebuilt). The site reads the
public languages from the API every 15 seconds: no deploy. **Retirer du site**: the language's
URLs answer 302 to the default home (not to the same content in French), it leaves the switcher,
hreflang and sitemaps; nothing is deleted.

## Preview links

Staff click **Prévisualiser** (a personal link valid one day, opened at once); reviewers without
an account get a link from **Liens d'aperçu** (label, 1–90 days, 14 by default, revocable; the
token is shown once, only its SHA-256 is stored). `/{lang}?mz_preview=<token>` checks the token
(`GET /v1/locales/preview/{token}`), keeps it in the `mz-locale-preview` cookie and opens that one
language: every API call of the page carries `X-Locale-Preview` (server side through Nitro's async
context, in the browser through `window.fetch`). Preview pages answer `X-Robots-Tag: noindex,
nofollow` and `Cache-Control: private, no-store` (Nitro never caches them) and show "Aperçu –
langue non publiée". Without a valid token, a language that is not public answers 404.

## Public routes and the switcher

URL segments are translated in es and de only, **in the code** (pages' `definePageMeta` i18n
paths and `segment()` in `modules/seo/routes.rs`): `/es/alojamientos`, `/es/actividades`,
`/es/paquetes`, `/es/tienda`; `/de/unterkuenfte`, `/de/aktivitaeten`, `/de/pakete`, `/de/shop`.
fr, en and ar URLs are unchanged. Other pages (account, trip, checkout…) keep their segments.

`/` picks the visitor's language among the public ones: the switcher's cookie `mz-locale` wins,
then `Accept-Language`, else French (302, `Vary: Accept-Language, Cookie`). Localized URLs are
never redirected. The switcher lists the public languages (API order, native names, `lang`,
`aria-current`); each leads to the same content in that language (the registry's versions, as
hreflang) or to the listing of its kind, else the home, with a note.

Sitemaps: one file per public language and type, `/sitemaps/{lang}/{type}.xml`, listed in
`/sitemap.xml`, each URL with its alternates (docs/seo).

## Emails

The language of an email is the booking's, order's, inquiry's or subscriber's (stored at
creation), else the customer's preference. The template used is that language's when complete,
otherwise the next one of its `fallback_code` chain (es → en → fr), whole: never a mix.
`email_log.locale` is the language sent, `requested_locale` the one wanted when they differ.

Migration `0040_email_es_de` writes every customer template in Spanish ("tú") and German ("Sie"),
translated from the French with the same layout and variables (a test checks both). It never
overwrites a translation saved in the admin (only the old dev seed's `[seed]` placeholders), and
its down migration removes only its rows nobody edited since (fixed `created_at`/`updated_at`;
saving in the admin sets `updated_at`). Corrections are made in Admin › E-mails, not in a new
migration. The legal footer of the order confirmation (`templates/order_legal.html`) has its own
Spanish and German text.
Dates, amounts, guest counts and cancellation wording follow the language sent
(`services/email/format.rs`, `labels.rs`; German and Spanish added there).

## Slugs

`slugify_in(text, locale)` (Rust, `modules/shop/admin/catalog.rs`) and `slugify(text, locale)`
(`front/app/utils/slug.ts`), same tests: lowercase, then German `ä ö ü` → `ae oe ue`, `ß ẞ` → `ss`;
Spanish `ñ` → `n`; accents removed; anything else than a letter or digit → one hyphen; Arabic
letters kept. Slugs are unique per language and locked after the first publication, as before.

## Adding a language (e.g. Italian)

1. A row in `locales` (`is_active = true`, `is_public = false`, `publish_mode = 'strict'`,
   `fallback_code = 'en'`, `hreflang`, `intl_locale`, `sort_order`).
2. `front/i18n/locales/it.json` with every public key of `fr.json` and its `locale` block (`name`,
   `language`, `dir`, `order`); the parity test checks it. Build and deploy.
3. Optional, in the code: the URL segments (pages' i18n paths and `segment()`), and the email
   formatting words (`services/email/format.rs`, `labels.rs`, shop email labels), which otherwise
   use English wording.
4. Translate in the admin, preview, then **Mettre en ligne**.

No other code lists languages: `tests/it/locale_lists.rs` and
`front/tests/unit/locale-lists.spec.ts` fail on a fixed list outside `locale-lists.allow`.

## Development seed

`cargo run --bin seed_dev -- languages` (also part of the full seed): Spanish public (home, two
activities, one stay and site texts; the emails come from `0040`; the village visit complete but not
published, the "Week-end dans le désert" package incomplete, the "À propos" page "fr modifié"),
German prepared (the farm visit published in German, one preview link printed once). Every text
is a `[seed]` placeholder in the language, never for production.

## To review before launch

**By a native speaker** (the owner organises it):

- `front/i18n/locales/es.json` (informal "tú") and `de.json` (formal "Sie");
- reference labels seeded by `0037`: guest categories (Adulto, Niño, Bebé; Erwachsener, Kind,
  Kleinkind and their age ranges), the shop route prefixes (`tienda`, `shop`);
- the checkout button labels: "Pedido con obligación de pago", "Zahlungspflichtig bestellen";
- the URL segments above;
- email wording in code: `services/email/labels.rs`, `format.rs` (dates), shop email labels and
  return statuses (`services/shop/emails.rs`);
- the 45 customer email templates of `0040_email_es_de` (Admin › E-mails, "Envoyer un test" to
  see each one), and the order legal footer `services/email/templates/order_legal.html`.
- the tagline and address of `0041_site_texts_es_de` (no admin screen yet for site texts).

**With the company's lawyer**: selling to consumers on a Spanish or German page while the terms of
sale and legal notices exist in French and English only (today the shop ships to France only;
the es/de footer and checkout link to the English pages, marked "Disponible en inglés" / "auf
Englisch verfügbar"), and whether the CGV must be translated before shipping to Spain or Germany
is switched on; and the Spanish and German legal footer of the order confirmation (seller,
withdrawal right, guarantee, mediator), which says the withdrawal form and the terms are attached.

## Known limits

- The builder preview of a strict language shows empty texts where a translation is missing (no
  dashed "manquant" placeholder).
- Structured data (`inLanguage`) is set on shop category pages only.
- The optional banner "Diese Seite gibt es auch auf Deutsch" is not built.
- Traductions has 8 rows (stays, activities, packages, extras, pages, product and shop
  categories, shop products); shared data and emails are checked by the launch checklist.
