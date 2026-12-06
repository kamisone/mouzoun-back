# Guest reviews

Every guest is asked for a review by email after their stay. They fill in a form behind a personal link
(overall rating, sub-ratings, text, optional photos). Staff moderate the review in the admin and may reply.
The site then shows it with a rating summary and Schema.org markup, and points guests to the camp's
Google Business Profile.

- **Migrations:**
  - `0046_reviews` (schema, settings, templates)
  - `0047_review_requests_off`
  - `0048_review_form` (photo staging)
  - `0049_review_moderation`
  - `0050_review_launch` (go-live confirmations)

  0046 to 0049 are frozen: change the schema in a new migration.
- **Code:**
  - Back: `src/services/reviews` (domain) and `src/modules/reviews` (HTTP).
  - Front: `front/app/components/reviews`, `front/app/pages/reviews`, `front/app/pages/admin/reviews`,
    `front/app/pages/admin/settings/reviews.vue`.
- **Tests:**
  - `tests/it/reviews*.rs` (API and database)
  - `front/tests/components/Reviews.spec.ts` and `MzReviewRejectDialog.spec.ts`
  - `front/tests/fullstack/reviews.spec.ts` (Playwright, full stack)

## Ground rules

The code and the tests enforce these rules. Read them before changing anything.

| # | Rule | Source | Where it is enforced |
|---|------|--------|----------------------|
| 1 | **No review gating.** Every eligible guest gets the same request. After sending a review, every author sees the same thank-you screen and the same Google link, whatever the rating. | Google Business Profile policies (prohibited and restricted content: "review gating"). DGCCRF guidance on online reviews. | `form::thanks` takes no rating. The `review_published` email is the same for every rating. Test `a_one_star_and_a_five_star_reviewer_see_the_same_thank_you`. |
| 2 | **Moderation is about policy, never about the rating.** A review is rejected only for a reason from the fixed list, and the author is told why. | Code de la consommation art. L111-7-2 and D111-17 (the reason for a refusal must be given). | `RejectionReason` is a closed enum, and a reason is required (`reviews_rejected_needs_reason`). The `review_rejected` email carries the reason. The reject dialog repeats the rule. |
| 3 | **Say how reviews work.** The policy page "Comment nous recueillons les avis" covers who may review, the checks, moderation, the rejection reasons, retention, the absence of rewards and how to report a review. Each review shows its publication date and its experience date. "Vérifié" appears only when the review is linked to a booking or an order. | L111-7-2 III and D111-16 to D111-19 (information on how reviews are checked and processed). | `verified` is a generated column. See the "Policy page" section below. |
| 4 | **No incentives.** No code offers anything for a review. If the owner ever gives something, `incentive_disclosure` is filled in: the text is shown on the review, which is then left out of the summary and the JSON-LD. | DGCCRF guidance. Google review snippet guidelines. | `summary::rebuild` and `jsonld` skip such reviews. |
| 5 | **Never copy reviews from other sites.** Google and TripAdvisor reviews are never stored. The site links to the Google profile instead. | Google review snippet guidelines (no aggregation from other sites). Google Maps terms. | 0046 restricts `source` to `website` and `manual`, and refuses to run if any other source exists. |
| 6 | **Self-serving stars.** Google shows no stars for a `LocalBusiness` that collects its own reviews. Stars can only come from product-type pages. | developers.google.com/search/docs/appearance/structured-data/review-snippet ("self-serving reviews"). | See the "Structured data (JSON-LD)" section below. The admin help on Paramètres › Avis says the same. |

## Request lifecycle

The job `review requests` runs every 15 minutes (`services::reviews::requests::run_once`). Each run is
idempotent: rows are locked with `FOR UPDATE SKIP LOCKED`, and the status change and its outbox row are
written in the same transaction.

1. **Planned.** One request per completed booking, ever, and one per completed order when
   `reviews.request.shop_orders` is on. It is planned at the end of the experience plus
   `delay_hours`, moved into the send window (camp time, `Africa/Casablanca`). It is not planned when:
   - the guest was asked within the cooldown period;
   - the address is on the suppression list;
   - the guest opted out of review emails.
2. **`scheduled` → `sent`.** The email `review_request` goes out in the booking's language. It has five
   star links (`?rating=N`), a button, the unsubscribe link and the policy link. It never contains a
   Google link (rule 1).
3. **`reminded`.** One reminder at most, `reminder_days` later, with its own token. It is skipped if
   the guest answered or unsubscribed.
4. **`opened`.** The form was loaded.
5. **`completed`.** The guest submitted a review.
6. **Other ends:**
   - `expired` after `ttl_days`;
   - `cancelled` (full refund, erasure);
   - `suppressed` (unsubscribe);
   - `bounced`.

Staff can ask one guest from the booking page ("Demander un avis", once the stay is over). Staff can
resend a request once from Avis clients › Demandes d'avis.

Tokens are 32 random bytes. Only their SHA-256 hash is stored. Request logs redact any path segment of
32 characters or more, so a token never reaches the logs.

### Review requests are off by default

`reviews.request.enabled` is `false` (migration 0047). It can be turned on only after the owner has
confirmed, in the go-live checklist, that the review email templates and the policy page were read in
every language (migration 0050, `reviews.launch_checks`). Turning it on is the last item of that list:

1. **Avis : e-mails vérifiés.** Every guest template (`review_request`, `review_reminder`,
   `review_published`, `review_rejected`, `review_reply`) must exist in every active language. Then the
   owner clicks "J'ai vérifié chaque langue".
2. **Avis : page de politique vérifiée.** The page must exist, be published and be translated into
   every active language. Then the owner confirms.
3. **Avis : demandes d'avis activées.** Turned on in Paramètres › Avis. The API refuses with `409
   review_launch_checks` until both confirmations exist. Withdrawing a confirmation turns requests off
   again.

These items are advice: they never block the opening of bookings.

### Bounces and complaints are not fed automatically yet

Emails go out over SMTP, which reports no bounce or spam complaint back to the API, and there is no
provider webhook. The suppression list (`review_email_suppressions`) therefore only fills itself with
one-click unsubscribes and erasures. **For now, add bounced or complaining addresses by hand**, in
either of these ways:

- Admin › Avis clients › Demandes d'avis › Liste de suppression;
- `suppressions::add(..., SuppressionReason::Bounced)`.

A provider webhook can call the same function later. Staff can never lift an `erasure` suppression.

### Settings (`settings` table, group `reviews`)

| Key | Default | Meaning |
|-----|---------|---------|
| `reviews.request.enabled` | `false` (0047) | Ask guests after their stay (see the go-live checklist above) |
| `reviews.request.delay_hours` | 20 | Hours after departure, or after the last activity |
| `reviews.request.send_window` | 09:00 to 20:00 | Camp time |
| `reviews.request.reminder_enabled` | true | Send one reminder |
| `reviews.request.reminder_days` | 5 | Days after the request |
| `reviews.request.ttl_days` | 60 | How long the link stays valid |
| `reviews.request.cooldown_days` | 180 | A returning guest is asked at most once per period |
| `reviews.request.shop_orders` | false | Also ask shop customers |
| `reviews.edit_hours` | 48 | Edit window for the author (until moderation). An edit sends the review back to moderation |
| `reviews.photos.enabled` / `reviews.photos.max` | true / 6 | Guest photos |
| `reviews.min_count_to_display` | 3 | Below this, a product shows the camp summary and has no `aggregateRating` |
| `reviews.min_count_for_criteria` | 3 | Answers needed before a sub-rating average is shown |
| `reviews.retention_years` | 5 | Published reviews are archived after this |
| `reviews.reply_email_enabled` | true | Tell the author (once) when the camp replies |
| `reviews.criteria` | see 0046 | Sub-ratings per subject (camp, accommodation, activity, package, shop product) |
| `reviews.policy_page_id` | the installed page | The policy page |
| `reviews.reply_templates` | `[]` | Reply starting points, never sent automatically |
| `reviews.launch_checks` | `{}` (0050) | Go-live confirmations (who, when) |
| `reviews.google.*` | empty | See the "Google Business Profile" section below |
| `privacy.data_retention.reviews_technical_days` | 365 | IP hashes and request addresses |

Staff edit the Google fields, the reply templates and the display options in Admin › Paramètres › Avis
(`/v1/admin/settings/reviews`: read with `reviews.moderate` or `settings.write`, write with
`settings.write`).

## Moderation

Admin › Avis clients. The default tab is "À modérer". Ratings of 1 or 2 are highlighted for attention,
not handled differently. Every action writes an audit row and an outbox event, and rebuilds the
summaries in the same transaction.

- **Publier.** The status becomes `approved`, and `published_at` is set the first time. Pending photos
  are approved unless one was hidden. The author receives `review_published` once, with the Google
  card.
- **Rejeter.** A reason from the list is required:
  - insults;
  - personal data;
  - off-topic;
  - spam;
  - conflict of interest;
  - not a real experience;
  - duplicate;
  - other.

  A note is prefilled per reason in the author's language and stays editable. The author receives
  `review_rejected`. The dialog repeats "On ne rejette jamais un avis parce qu'il est négatif".
- **Spam.** No email is sent.
- **Dépublier.** Same reason list, logged.
- **Répondre.** Only on published reviews. The reply is in the review's language by default. The
  author receives `review_reply` on the first reply.
- **Mettre en avant.** Approved reviews with a text only. Featured reviews feed the `testimonials`
  section.
- **Manual reviews ("Ajouter un avis").** Staff must tick the consent box. These reviews start as
  pending and are shown as "Avis recueilli sur place".
- **Supprimer définitivement.** Hard delete. Only `super_admin` can do it.
- **Signalements.** Visitors report a review from the public page (Turnstile and rate limit). Staff
  dismiss the report or unpublish the review.

Staff can never change a guest's text or rating: the API refuses those fields. A guest's edit sends
the review back to moderation.

Staff alerts: moderators who opted in receive `review_new_staff`. New reviews are batched in an hourly
digest; ratings of 2 stars or fewer are sent at once.

## Photos

- **Upload.** `POST /v1/public/reviews/{token}/uploads` is a multipart upload through the API, like
  every upload of this API. There are no signed upload URLs and no CORS on the buckets.
- **Checks.** The API checks the real type from the bytes and the size.
- **Storage.** The file is stored as a **private** media asset with origin `review`, in "Avis clients /
  En attente". It is tracked in `review_uploads` until the review is submitted.
- **Processing.** The media worker re-encodes the file to AVIF and WebP and strips all metadata,
  including EXIF GPS. It refuses decompression bombs.
- **Abandoned uploads.** A photo never attached to a submitted review is trashed after 24 hours (job
  `review photos`, hourly). The media cleanup then deletes its files.
- **Moderation.** Moderators see the photos through signed URLs.
- **Publication.** A photo becomes public (copied to the public bucket, moved to "Avis clients") only
  when the photo **and** its review are approved. The copy runs from the outbox event `review.photos`.
  Its handler re-reads the database, so a late event never publishes a photo that is no longer
  approved.
- **Withdrawal.** Rejecting, marking as spam, unpublishing, archiving, erasing or deleting a review
  sets its photos to rejected. They become private, are trashed and are deleted by the media cleanup.

### CDN and browser caches: up to one year

Public files are written with `Cache-Control: public, max-age=31536000, immutable`
(`media::policy::PUBLIC_CACHE_CONTROL`). The public bucket is served by Google Cloud Storage directly,
or through `GCS_PUBLIC_BASE_URL`. There is no CDN with a purge API in this setup:

- the code has no Cloud CDN, no load balancer and no invalidation call;
- the edge cache built into Cloud Storage cannot be purged.

When a photo is withdrawn, the object is deleted from the public bucket at once, and every API payload
and cached page stops linking to it. **Copies already held by Google's edge cache, a proxy or a
browser can stay reachable at the old URL until they expire**, which can take up to the max-age of one
year. Only someone who saved the exact URL can still open it. If a guest asks for urgent removal:

- the file is gone from storage, so check the public URL;
- if it still answers, the copy comes from a cache.

If a CDN with an invalidation API is added (Cloud CDN behind a load balancer), call its invalidation
for the asset's keys from `notify::ReviewPhotoHandler` after the file is made private.

## Public display

- **Public API:**
  - `GET /v1/public/reviews/summary`
  - `GET /v1/public/reviews` (approved only, 10 per page, sort and filters)
  - `POST /v1/public/reviews/{id}/report`

  Responses are cached in Redis under `REVIEWS_PREFIX`. The `review.*` events invalidate the cache.
- **Product payloads.** Booking products and shop products carry a `reviews` block (summary, first
  page, JSON-LD fragment). Below the threshold, that block falls back to the camp summary, labelled
  "Avis sur le camp".
- **Components:**
  - `ReviewSummary` (text equivalent "4,8 sur 5, 37 avis", histogram filter, Google line, policy link)
  - `ReviewList` and `ReviewCard` (language chip, "Lire la suite", reply, "Signaler")
  - `ReviewBadge` (cards)
  - `ProductReviews` (`#avis`)
  - the `/avis` page (footer link)
  - the page builder's `testimonials` section, which uses the same summary service

### Policy page

"Comment nous recueillons les avis" is a CMS page of type `legal`. Its templates are
`legal/pages/reviews.{fr,en,ar,es,de}.html`. `mouzoun-cli reviews policy-page [--force]` installs it
in every active language, publishes it and points `reviews.policy_page_id` at it. `seed_dev` installs
it too.

The page's numbers are `{{reviews.*}}` tokens filled from the settings when the page is served:

- delay, reminder and link lifetime;
- edit window and photo count;
- retention and technical retention;
- the rejection reasons.

So the page never disagrees with how the site works. Every `ReviewSummary`, the form and the emails
link to the page. The owner edits the wording in the builder.

## Structured data (JSON-LD)

There is one generator, `services::reviews::jsonld`, written in Rust, from the data the page shows.

- **What counts.** Only approved `website` and `manual` reviews without an incentive disclosure.
  Below `reviews.min_count_to_display` there is no `aggregateRating` and no `review`.
- **Product-type pages** (stays, activities, packages, shop products). The `Product` node built by the
  page gets `aggregateRating` (1 decimal, `reviewCount`, best 5, worst 1) and up to 5 `review` items:
  the first ones rendered server-side, with author display name, dates, body, title, rating and
  language. These pages are the only ones that can show stars in Google.
- **Camp level** (home page, `/avis`, page-builder pages). Each page has one `Campground` node with the
  camp's `aggregateRating` and `sameAs` (the Google profile and the social profiles). **Google will not
  show stars for it**: this is the self-serving review rule (rule 6). The node stays because it is
  valid Schema.org and other consumers read it.
- **No markup** on the review form or the policy page.

After each deployment, the owner should test a few product URLs (a stay, an activity, a shop product)
in Google's [Rich Results Test](https://search.google.com/test/rich-results).

## Google Business Profile (owner set-up)

1. In the Google Business Profile manager, open "Demander des avis" and copy the short link
   (`g.page/r/…/review`). Paste it in Paramètres › Avis › Lien « Demander des avis ». It wins over the
   Place ID link.
2. Find the Place ID with Google's Place ID Finder (`ChIJ…`) and paste it. Use "Tester le lien".
3. Paste the public Google Maps link of the camp (profile URL). It is used for "Voir nos avis sur
   Google", `sameAs` and the footer.
4. Optionally, copy Google's rating, count and date by hand. They are shown apart, labelled as
   Google's, never merged with our numbers and never put in JSON-LD. A warning appears after 90 days.
5. Reply to Google reviews in the Google Business Profile manager, not here. Never offer rewards for
   reviews, and ask everyone the same way.

The app never calls the Google Places API and never stores Google reviews.

## Privacy and retention

- **Erasure.** When a customer's account is erased (`accounts::privacy::anonymize`,
  `reviews::privacy::anonymize_customers`), their reviews stay, because the author consented to
  publication. The rating and the text are kept. Everything else is cleared:
  - `display_name` becomes "Voyageur" in the review's language ("Traveller", "مسافر", "Viajero",
    "Reisender");
  - `author_name` is emptied;
  - `customer_id`, `ip_hash` and the edit token are set to null;
  - photos are withdrawn (private, trashed, deleted);
  - open requests are cancelled, and their addresses are replaced;
  - every known address of the person goes on the suppression list with reason `erasure`.

  Deleting the text too is the admin action "Supprimer définitivement".
- **Daily job `review retention`** (`reviews::privacy::retention`):
  - `ip_hash` (reviews, reports), reporter emails and the address of closed requests are purged after
    `privacy.data_retention.reviews_technical_days` (365). Open requests keep their address for the
    reminder.
  - Published reviews older than `reviews.retention_years` (5) are **archived**: status `archived`,
    taken offline, photos withdrawn, summaries rebuilt, audit row `review.archived`.

  The job runs daily rather than monthly, so a review never stays online past its date. It is
  idempotent.
- **Tokens.** The admin never sees a review token; only `token_hash` is stored.

## Permissions

| Action | super_admin | manager | editor | reception | guide |
|--------|:-:|:-:|:-:|:-:|:-:|
| Moderate, reply, feature, manual review, reports, requests (`reviews.moderate`) | ✓ | ✓ | ✓ | – | – |
| See the booking linked to a review (`bookings.read`) | ✓ | ✓ | – | ✓ | ✓ |
| Read Paramètres › Avis | ✓ | ✓ | ✓ | – | – |
| Change Paramètres › Avis, go-live confirmations (`settings.write`) | ✓ | ✓ | – | – | – |
| See the go-live checklist (`dashboard.read`) | ✓ | ✓ | ✓ | ✓ | – |
| Hard delete a review | ✓ | – | – | – | – |
| Edit the policy page (`content.write` / `content.publish`) | as for any CMS page |

Staff alerts (`review_alerts` notification category) are on by default for `super_admin` and `manager`.

## Demo data (`seed_dev`)

`seed_dev` (or `seed_dev reviews` on a database seeded earlier) adds:

- **Reviews.** 27 reviews over 18 months, on the camp, the Khaïma nomade, the quad ride, the M'ssici
  village visit and the Medjool dates:
  - texts in fr, en, ar, es and de;
  - some with sub-ratings, replies, or placeholder photos (the site's own pictures);
  - 4 pending, 2 rejected, 1 collected at the camp, 1 open report.
- **Bookings and requests.** Each verified review has its completed booking (or order) and its
  request. 8 more finished stays carry requests in every other status.
- **Authors.** "Exemple A.", "Exemple B."..., with `exemple.N@example.com` addresses.

The reviews seed refuses to run with `APP_ENV=production`.
