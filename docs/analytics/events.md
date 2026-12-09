<!-- @generated from analytics/events.json: do not edit. UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema -->
# Analytics events

Every event the site records, generated from `back/analytics/events.json` (the one source of the
TypeScript and Rust types). Names follow GA4's recommended events where one exists.

- **Level**: every browser event is recorded at Level A (anonymous, no identifier on the device)
  or Level B (analytics accepted); "server" events are written by the API only.
- **Funnel step**: `booking 2` = step 2 of the booking funnel; `booking` alone = part of the
  funnel's detail, not a step.
- Every event also has the page (`route_name`, cleaned `path`), locale, device class, browser
  and OS family, country, channel and UTM parameters, derived by the collector.

## Property types

| Type | Meaning |
|---|---|
| `bool` | true or false |
| `code` | Machine code: a-z, 0-9 and _, 48 characters at most (error codes, reasons, payment types) |
| `date` | Calendar date YYYY-MM-DD |
| `int` | Whole number, 0 to 1 000 000 000 |
| `label` | Short label (section analytics_label, list name): letters, digits, spaces, - and _, 64 characters at most |
| `route` | Nuxt route name: letters, digits, - and _, 80 characters at most |
| `text` | Visitor-typed text (search): lower-cased, trimmed, 64 characters at most, dropped when it looks like an email, a phone number, a booking reference or a token |
| `uuid` | UUID |
| `weekday` | 1 (Monday) to 7 (Sunday) |

## Group `booking_context`

`arrival_date` (date), `arrival_weekday` (weekday), `lead_time_days` (int), `nights` (int), `party_adults` (int), `party_children` (int), `party_size` (int), `rate_plan_code` (code)

## Events

| Event | Level | Funnel step | Product | Properties | Emitted in | Meaning |
|---|---|---|---|---|---|---|
| `page_view` | A, B |  |  | `prev_route_name` (route) | plugins/analytics.client.ts (router.afterEach) | A page is shown: the first load (server-rendered) and every route change. |
| `search` | A, B |  |  | `results` (int), `search_term` (text) | pages/stays/index.vue (filters applied) | A search on the site (catalog search box). |
| `contact_submitted` | A, B |  |  | `form_fields` (int) | components/sections/Contact.vue | The contact form was sent successfully. |
| `newsletter_subscribed` | A, B |  |  |  | components/sections/Newsletter.vue | The newsletter form was sent successfully. |
| `whatsapp_click` | A, B |  |  | `placement` (label) | components/sections/Contact.vue, layout footer | A WhatsApp link was clicked. |
| `phone_click` | A, B |  |  | `placement` (label) | components/sections/Contact.vue, layout footer | A phone (tel:) link was clicked. |
| `email_click` | A, B |  |  | `placement` (label) | components/sections/Contact.vue, layout footer | An email (mailto:) link was clicked. |
| `map_directions_click` | A, B |  |  | `placement` (label) | components/marketing/MzMapEmbed.vue | A map or directions link was clicked. |
| `gallery_open` | A, B |  |  | `section` (label) | components/sections/Gallery.vue | A gallery section was opened in the lightbox. |
| `gallery_photo_view` | A, B |  |  | `media_id` (uuid), `section` (label) | components/gallery/GalleryLightbox.vue | A photo was shown in the gallery lightbox. |
| `gallery_album_view` | A, B |  |  | `album` (uuid), `section` (label) | components/gallery/GalleryViewer.vue | An album of the gallery viewer was opened. |
| `gallery_share` | A, B |  |  | `media_id` (uuid), `section` (label) | components/gallery/GalleryLightbox.vue, GalleryViewer.vue | A gallery photo or album link was shared or copied. |
| `review_section_view` | A, B |  | optional | `count` (int) | components/reviews/ProductReviews.vue | The reviews block of a product page came into view. |
| `review_form_view` | A, B |  |  | `rating_preselected` (bool) | pages/reviews/[token]/index.vue | A guest opened the review form from their email. |
| `review_submit` | A, B |  |  | `photos` (bool), `product_reviews` (int), `rating_bucket` (code) | pages/reviews/[token]/index.vue | A guest sent their review. |
| `review_google_click` | A, B |  |  | `place` (code) | components/reviews/ReviewSummary.vue, pages/reviews/[token]/index.vue | The Google reviews link was clicked. |
| `view_item_list` | A, B | booking, shop |  | `item_list_name` (label), `items_count` (int) | pages/stays/index.vue, pages/activities/index.vue, sections | A list of products was shown (catalog page, a page-builder section). |
| `select_item` | A, B | booking, shop | required | `index` (int), `item_list_name` (label) | pages/stays/index.vue, sections | A product was chosen from a list; item_list_name is the section's analytics_label on built pages. |
| `view_item` | A, B | booking 1, shop 1 | required | `price_eur_minor` (int) | components/booking/MzProductView.vue, pages/shop/[slug].vue | A product page was shown. Step 1 (Vue) of both funnels. |
| `select_dates` | A, B | booking | required | group `booking_context` | components/booking/MzBookingWidget.vue | Stay or package dates were chosen (before the availability answer). |
| `select_slot` | A, B | booking | required | group `booking_context` | components/booking/MzBookingWidget.vue | An activity departure was chosen. |
| `availability_result` | A, B | booking 2 | required | `available`* (bool), `reason` (code), group `booking_context`, step when available = true | components/booking/MzBookingWidget.vue (quote response) | The availability answer for the dates or slot. Step 2 (Dates) when available; otherwise the reason is the first drop-off reason. |
| `add_extra` | A, B | booking | required | `quantity` (int) | pages/trip.vue | An extra was added to the trip. |
| `remove_extra` | A, B | booking | required | `quantity` (int) | pages/trip.vue | An extra was removed from the trip. |
| `apply_promo` | A, B | booking, shop |  | `reason` (code), `valid`* (bool) | pages/trip.vue, pages/shop/checkout.vue | A promo code was tried (never the code itself). |
| `begin_checkout` | A, B | booking 3, shop 3 | optional | `items_count` (int), group `booking_context` | pages/checkout.vue, pages/shop/checkout.vue | The guest reached the details and payment step with a valid quote (or the request form of an on-request product). Step 3 (Paiement). |
| `add_guest_details` | A, B | booking |  |  | pages/checkout.vue | The guest details were filled in and accepted. |
| `add_shipping_info` | A, B | shop |  | `shipping_tier` (code) | pages/shop/checkout.vue | A delivery method was chosen. |
| `add_payment_info` | A, B | booking, shop |  | `payment_type` (code) | pages/checkout.vue, pages/shop/checkout.vue | A payment method was chosen and the payment started. |
| `hold_expired` | A, B | booking |  |  | pages/checkout.vue | The hold on the dates expired before payment. |
| `payment_failed` | A, B | booking, shop |  | `error_code` (code), `payment_type` (code) | pages/checkout.vue, pages/booking/[reference], pages/shop/checkout.vue | The payment provider declined or failed (its error code, never card details). |
| `checkout_error` | A, B | booking, shop |  | `error_code`* (code), `stage` (code) | components/booking/MzBookingWidget.vue, pages/trip.vue, pages/checkout.vue, shop cart and checkout | An error the guest saw in the funnel (the API error code). |
| `purchase` | server | booking 4, shop 4 | optional | `deposit_minor` (int), `item_kinds` (label), `items_count` (int), `payment_type` (code), group `booking_context` | server: services/analytics/conversions.rs (payment confirmed) | A booking or an order was paid (deposit included). Written by the server when the payment is confirmed. Step 4 (Payé). |
| `booking_request_submitted` | server | booking 4 | optional | `item_kinds` (label), `items_count` (int), group `booking_context` | server: services/analytics/conversions.rs (booking created as a request) | A request for an on-request product was sent (no payment). Step 4, "demande envoyée". |
| `view_cart` | A, B | shop |  | `items_count` (int) | components/shop cart drawer | The shop cart was opened. |
| `add_to_cart` | A, B | booking, shop 2 | required | `quantity` (int), group `booking_context` | shop product page and cards, components/booking/MzBookingWidget.vue | A product was added to the cart (shop) or to the trip (booking). Step 2 (Panier) of the shop funnel. |
| `remove_from_cart` | A, B | booking, shop | required | `quantity` (int) | shop cart drawer, pages/trip.vue | A product was removed from the cart or the trip. |
| `order_placed` | server | shop 4 |  | `items_count` (int), `payment_type` (code) | server: services/analytics/conversions.rs (order placed) | A shop order was placed without online payment (cash on delivery, pay at pickup, bank transfer). Step 4, "commande passée". |

`*` = required. Unknown events and properties are dropped by the collector and counted.
