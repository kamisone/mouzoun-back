# Statistiques: first-party, consent-aware audience measurement

Mouzoun measures its own site: which pages and products are seen, where visitors come from, and
where they leave the booking and shop funnels. Everything is first party: the browser sends
events to the API (`POST /v1/collect`), the API keeps them in its own database, and the back
office shows them under **Admin › Statistiques**. No third-party tracker runs without consent.
GA4 and Google Ads are optional. They load only after the visitor accepts them.

- Event list (generated, never edited by hand): [events.md](events.md)
- Event source: `back/analytics/events.json`, which generates `src/services/analytics/events_gen.rs`
  and `front/app/utils/analytics-events.ts`.
- Code: `back/src/services/analytics/*`, `back/src/modules/analytics/*`,
  `front/app/utils/analytics-client.ts`, `front/app/composables/useAnalytics.ts`,
  `front/app/utils/google-tags.ts`, `front/app/pages/admin/analytics/*`.

## 1. Privacy model

GDPR, the CNIL guidance on trackers and Moroccan law 09-08 are hard requirements. When a feature
and a privacy rule disagree, the privacy rule wins.

### Two levels

| | Level A: anonymous (no consent needed) | Level B: full measurement (consent) |
|---|---|---|
| When | `analytics.exempt_mode` on, and the visitor has not refused anonymous measurement | The visitor accepted "Mesure d'audience complète" in the banner |
| On the device | Nothing | `mz_vid` (random visitor id, 13 months, **never extended**) and `mz_sid` (session storage, the tab only) |
| Server key | `sha256(daily salt ‖ site ‖ IP ‖ user agent)`. The random salt lives only in Redis and expires at midnight Casablanca, so days cannot be linked | `sha256(pepper ‖ "s"/"v" ‖ id)` |
| What it can tell | Pages, funnels and sources for one day | Returning visitors, attribution of a booking or order to its source |

The CNIL exemption applies to Level A: one purpose (audience measurement), anonymous statistics,
no cross-site tracking, no linking with other processing, and the visitor can object. A visitor
objects by turning off "Mesure anonyme" in the banner's preferences. Global Privacy Control (GPC)
and Do Not Track keep a consenting visitor at Level A.

### Never stored, never logged

- IP addresses (used in memory for the Level A key, the country lookup and rate limiting, then
  forgotten).
- The full user agent. Only device class, browser family and OS family are kept, plus a bot flag.
- Personal data: names, emails, phone numbers. Search text that looks like an email, phone,
  booking reference or token is dropped (`clean.rs`). Query strings keep only `utm_*` and the
  presence of click ids (gclid, fbclid…), never their values.
- **No booking, order or customer id in the event store.** A purchase is recorded server-side
  from a Redis context (`analytics:checkout:{booking|order}:{id}`). The context is read and
  deleted in one step, and the event keeps only value, currency, item ids and the stay facts.
  The attribution snapshot (channel, source, campaign) is written on the booking or order
  itself, never the other way round.

### Consent

- Banner choices: "Tout accepter", "Tout refuser" (same size and style), and "Personnaliser"
  (anonymous measurement, full measurement, marketing when Google Ads is set).
- The choice is stored in `localStorage` (`mz-consent`, `mz-consent-at`) and mirrored in a strictly
  necessary cookie, `mz_consent` (version, choices, consent id, date). The server can then honour
  the choice on the very first request.
- Proof of consent goes to `consent_records`, **a new table** (migration 0051). It stores a
  random consent id, the policy version, the choices, the source (banner, preferences, gpc,
  withdrawal), the locale and the date. It never stores the IP or user agent, and is never
  linked to `mz_vid`. Rows are deleted 6 months after the consent expired.
- Consent lasts 6 months. After that the banner asks again.
- Withdrawing consent deletes `mz_vid` and `mz_sid`, downgrades events still queued to Level A,
  disables GA4 for the rest of the page (`ga-disable-<id>`) and deletes the `_ga*` / `_gcl_*`
  cookies.
- **"Ne pas me compter"** (Statistiques › Réglages) sets `mz_noanalytics=1` on the staff member's
  browser for 395 days, so their visits are not measured at all. Signed-in staff are already
  excluded when `analytics.exclude_admins` is on.

### Retention

| Data | Default | Maximum (DB constraint) |
|---|---|---|
| Raw events and sessions (`analytics_events`, `analytics_sessions`, monthly partitions) | 13 months | 13 |
| Daily statistics (`analytics_daily_*`) | 25 months | 25 |
| Consent proofs | 6 months after expiry | — |
| Checkout contexts in Redis | hold + 24 h | — |

The nightly job drops expired partitions whole and deletes old aggregates and consent rows.

### Country

The country comes from **DB-IP Lite Country** (CC BY 4.0). It is refreshed monthly by the nightly
job into `ANALYTICS_GEOIP_DIR`. When that folder is empty, no country is recorded. Only the
country code is kept. The privacy page credits DB-IP. Country and campaign breakdowns show
`"<5"` for any cell under 5 sessions.

### Bots

Bots are flagged, not deleted. Their sessions are kept but never counted in reports. A visit is
flagged as a bot when any of these is true:

- the user agent matches the [`isbot`](https://crates.io/crates/isbot) list (a Rust port of
  omrilotan/isbot, MIT), plus `headlesschrome`, `phantomjs`, `electron/`, `lighthouse` and
  `pagespeed`;
- the user agent is empty;
- `navigator.webdriver` is true;
- the request has the header `x-mouzoun-test: bot`;
- the session sends more than 20 events in one second.

A checkout from a bot session is also a bot conversion.

### Points for the lawyer / DPO

These are not legal advice. They are the points a lawyer or DPO should confirm before launch:

1. **Level A exemption.** Check that the anonymous measurement still fits the CNIL conditions as
   the site evolves:
   [Cookies : solutions pour les outils de mesure d'audience](https://www.cnil.fr/fr/cookies-et-autres-traceurs/regles/cookies-solutions-pour-les-outils-de-mesure-daudience).
   The exemption rests on a single purpose, no identifier on the device, no cross-site tracking
   and a right to object.
2. **Banner and consent proof.** Check that the first layer is clear enough, that refusing is as
   easy as accepting, that 6 months is the right lifetime, and that `consent_records` is
   sufficient proof:
   [CNIL, cookies et autres traceurs](https://www.cnil.fr/fr/cookies-et-autres-traceurs).
3. **Google Analytics 4 / Google Ads.** Google is a recipient outside the EU. Before entering an
   id, confirm the transfer basis (EU–US Data Privacy Framework), sign Google's data processing
   terms, and check that the privacy and cookie pages (filled in automatically when an id is
   set) are accurate. GA4 runs only after consent, with Consent Mode v2. Ads runs only after
   marketing consent.
4. **Morocco (law 09-08, CNDP).** The privacy policy states that audience measurement is part of
   the processing declared to the CNDP. Confirm the declaration covers it, and check whether
   storing data on EU servers is a transfer that needs an authorisation:
   [cndp.ma](https://www.cndp.ma).
5. **Retention.** 13 months for raw data and 25 months for statistics are the CNIL reference
   maximums. Confirm them, or choose shorter.
6. **Attribution on bookings and orders.** The channel, source and campaign stored on a booking
   or order (Level B only) must be mentioned in the privacy policy as part of the booking file.
   The `{{analytics.privacy}}` text does this.
7. **Records of processing (RGPD art. 30).** Add "mesure d'audience" with its two levels, its
   recipients (none, or Google when an id is set) and its retention periods.

## 2. Funnels

Steps (from `events.json`):

| Step | Booking | Shop |
|---|---|---|
| 1 Vue | `view_item` (product page) | `view_item` |
| 2 Dates / Panier | `availability_result` with `available: true` | `add_to_cart` |
| 3 Paiement | `begin_checkout` | `begin_checkout` |
| 4 Payé | `purchase` or `booking_request_submitted` (server) | `purchase` or `order_placed` (server) |

- **Closed funnel** (default). A session counts at step *n* only if it reached steps 1 … *n*
  in order on the same day. Conversion = step 4 / step 1.
- **Open funnel** (`mode=open`). A session counts at every step it reached, whatever came
  before. Use it for paths that skip the product page, such as booking straight from the
  search results, which go from the results list to the trip page.
- Step rate = step *n* / step *n−1*. Drop-off = step *n−1* − step *n*. The drop-off reasons
  between two steps come from the last relevant event of the sessions that stopped:
  - step 1→2: the `availability_result` reason (`sold_out`, `min_nights`, `too_far_ahead`…);
  - step 3→4: `payment_failed:<code>`, `hold_expired`;
  - otherwise "Sans action".
- Paid vs request: booking requests (pay at the camp, `booking_request_submitted`) count as step 4
  but not as revenue.
- Shop cart abandonment = 1 − orders / sessions with a cart.
- Grains: session (`item_id` NULL, `item_kind` ''), product kind, product. An event without a
  product, such as checkout, applies to every product of the session. The conversion value goes
  only to the product named on the event.
- Comparison: the previous period of the same length, or the same dates one year earlier.

## 3. Channels

Computed when an event is collected (`channel.rs`), first match wins:

1. `utm_medium` qr / flyer → **qr**.
2. Paid social: `utm_medium` paid_social, or a paid medium (cpc, ppc, paid, cpm, ads) with a
   social `utm_source`, or a Meta click id (fbclid) with a paid medium.
3. Paid search: any other paid medium, or a Google / Microsoft click id (gclid, msclkid).
4. `utm_medium` email / newsletter → **email**. Social → **social**. Organic → **organic_search**.
5. The referrer against `analytics.channel_rules` (Statistiques › Réglages; host and optional
   path). The default rules cover search engines, social networks, OTAs (Booking, Airbnb,
   Expedia…) and maps.
6. Other UTM-tagged visits: a social or search `utm_source` → **social** or
   **organic_search**; referral, partner or affiliate → **referral**; anything else → **other**.
7. A referrer that matches no rule → **referral**. No referrer → **direct**.

The campaign builder (Statistiques › Acquisition › "Créer un lien de campagne") normalises the
values (lower case, no accents) so reports group them, and gives a QR code (SVG) for printed
material: `utm_medium=qr`.

## 4. Server-side conversions

The browser cannot be trusted for step 4, so purchases are written by the API:

1. The checkout body carries `analytics {level, sid, locale}`, from `checkout()` in the client.
   The API stores a Visit in Redis (`analytics:checkout:{booking|order}:{id}`), or `-` when the
   visitor is not measured.
2. When the booking is confirmed or the order placed, the outbox handler schedules the conversion
   at +60 s in `analytics:conversions:due`. The delay lets the browser's last batch arrive first.
3. The job "analytics conversions" (every 15 s) claims due entries and reads and deletes the
   context. It writes `purchase` or `booking_request_submitted` / `order_placed` with value and
   items, and at Level B writes the attribution on the booking or order.

The browser also sends `purchase` once to GA4 (when consented) and to Google Ads (marketing
consent), without the booking reference.

## 5. Jobs

All jobs run in-process in the API (`src/jobs/mod.rs`):

| Job | Cadence | Does |
|---|---|---|
| ingest | continuous | Redis stream → `analytics_events` (batched, at-least-once, duplicates ignored) and the live counters |
| analytics salt | every minute | Rotates the Level A salt at midnight Casablanca |
| analytics roll-up | every 5 min | Rebuilds today's statistics (and yesterday's before 03:00) |
| analytics nightly | checked each minute, runs once after 03:00 Casablanca | Final roll-up of yesterday, partitions (create ahead, drop expired), aggregates and consent retention, orphaned checkout contexts, monthly GeoIP refresh |
| analytics conversions | every 15 s | Server-side step 4 (see above) |

When Redis is down, the collector answers 204 within 800 ms and counts the lost events. The rest
of the site does not depend on analytics.

To see figures at once instead of at the next job (support, demos):

```sh
cargo run --bin mouzoun-cli -- analytics refresh               # write queued events, rebuild today, clear the reports cache
cargo run --bin mouzoun-cli -- analytics refresh --conversions-now   # also record pending purchases now (refused in production)
```

## 6. Adding an event

1. Add it to `back/analytics/events.json`: name (GA4 name when one exists), levels, funnels and
   step, properties with their types, required properties, and the files that send it.
2. Regenerate: `UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema`. This rewrites
   `events_gen.rs`, `front/app/utils/analytics-events.ts` and [events.md](events.md). Commit all
   three.
3. Send it from the front with `useAnalytics().track('name', { … })`. TypeScript checks the
   properties. Never pass free text that could hold personal data: use a `code`, or a `text`
   property, which the server cleans.
4. If it is a funnel step or a drop-off reason, update `rollup.rs` and its tests, and add the
   reason's label under `admin.analytics.reasons` (fr, en, ar).

The collector drops unknown events and properties, and counts them in Réglages › Vérifications.

## 7. Permissions

| Permission | super_admin | manager | Gives |
|---|---|---|---|
| `analytics.read` | ✓ | ✓ | Statistiques pages, admin home tiles, live view |
| `analytics.export` | ✓ | ✓ | CSV export of every report |
| `analytics.manage` | ✓ | — | Réglages: switches, retention, channel rules, GA4 / Google Ads ids |

## 8. GA4 and Google Ads (optional)

Set the ids in Statistiques › Réglages (`analytics.ga4_measurement_id` `G-…`,
`analytics.google_ads_conversion` `AW-…/label`). The page warns that Google becomes a recipient.

- `gtag.js` is requested only after consent: analytics for GA4, marketing for Ads. Consent Mode
  v2 defaults are all `denied` and are updated from the choice. `send_page_view: false` is set,
  because page views are forwarded from the first-party tracker.
- With Ads set, the banner shows a "Publicité" switch, and "Tout accepter" includes it. Without
  Ads, there is no marketing choice.
- The privacy and cookie pages gain their Google paragraphs automatically, through the
  `{{analytics.privacy}}` and `{{analytics.cookies}}` tokens. Pages installed before these tokens
  existed need `mouzoun-cli legal-pages install --force`, or the tokens added in the page builder.

## 9. Demo data (`seed_analytics`)

```sh
cargo run --bin seed_analytics -- --days 60 --seed 7 [--force]
```

This generates synthetic visits over the last N days, then rolls each day up:

- sources weighted towards Instagram and Google;
- countries FR, ES and MA first;
- 68 % mobile, 45 % Level B, 4 % bots;
- a sold-out weekend, a hold-expired spike and card payments failing at 22 %.

It refuses to run with `APP_ENV=production`. It also refuses when events already exist, unless
`--force`, which **empties the analytics tables**. It never touches bookings or orders.

## 10. Tests

- Back: `tests/it/analytics.rs` (collector, consent, keys, Redis down),
  `tests/it/analytics_reports.rs` (roll-ups and reports), and unit tests in `services/analytics/*`.
- Front: `tests/unit/analytics-client.spec.ts` (batching, levels, consent),
  `tests/unit/analytics-admin.spec.ts` (charts, UTM, Google consent rules),
  `tests/components/Analytics.spec.ts` (funnel chart incl. RTL, filters, UTM builder, gtag
  loading).
- Full stack: `tests/fullstack/analytics.spec.ts` (Playwright project `analytics`):
  - without consent: Level A only, no cookie, no third party;
  - a paid booking reaches step 4;
  - refused dates appear in the drop-off panel and on the heatmap;
  - GA4 loads only after consent.

  The project launches Chromium without `navigator.webdriver`. Visitor contexts use a desktop
  Chrome user agent, because Playwright's default one says HeadlessChrome. Do not rely on the
  batch sent while a page unloads: that request goes out without the user-agent override.
