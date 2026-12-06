//! Transactional outbox.
//!
//! State changes write an `outbox_events` row **in their own transaction**, so an event exists
//! if and only if the change committed. The dispatcher (`crate::worker`) then hands each event
//! to its handlers (emails, cache invalidation...), with retries. Delivery is at-least-once:
//! handlers must be idempotent (the event id identifies the event).
//!
//! Events are produced only through [`Event`]: payloads carry **ids, never rendered data**;
//! handlers load the current state when they run. The one exception is `secret`: a raw token
//! that exists nowhere else (the database stores only its hash). The dispatcher deletes it from
//! the payload as soon as the event is processed or dead.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Payload key removed by the dispatcher once the event is finished.
pub const SECRET_KEY: &str = "secret";

/// Every event the application produces. `event_type` is `<aggregate>.<verb_past>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    BookingCreated {
        booking_id: Uuid,
    },
    BookingConfirmed {
        booking_id: Uuid,
    },
    BookingModified {
        booking_id: Uuid,
    },
    BookingCancelled {
        booking_id: Uuid,
    },
    /// A pending hold ran out (background job).
    BookingExpired {
        booking_id: Uuid,
    },
    /// Scheduled: N days before arrival.
    BookingPreArrivalDue {
        booking_id: Uuid,
    },
    /// Former review request (before 0046): no longer produced; events already queued are
    /// skipped by the email handler (`services::reviews` sends requests now).
    BookingReviewDue {
        booking_id: Uuid,
    },
    PaymentSucceeded {
        payment_id: Uuid,
        booking_id: Uuid,
    },
    /// A payment attempt failed (off-session balance charge, declined card after 3DS...).
    PaymentFailed {
        payment_id: Uuid,
        booking_id: Uuid,
    },
    RefundSucceeded {
        refund_id: Uuid,
        booking_id: Uuid,
    },
    /// The camp declined a booking request.
    BookingDeclined {
        booking_id: Uuid,
    },
    /// The camp accepted a request that needs a payment: the guest gets the payment link.
    BookingRequestAccepted {
        booking_id: Uuid,
    },
    /// Scheduled: the balance is due soon (payment link) or will be charged.
    BookingBalanceDue {
        booking_id: Uuid,
    },
    /// The saved card was declined for the balance (guest + staff).
    BookingBalanceFailed {
        booking_id: Uuid,
    },
    /// Scheduled: pre-check-in (guest register) reminder.
    BookingPrecheckinDue {
        booking_id: Uuid,
    },
    /// "Find my booking": a magic link to email (raw token under `secret`).
    BookingAccessRequested {
        booking_id: Uuid,
        token: String,
    },
    /// The guest asked to change dates / guests (staff decision needed).
    BookingChangeRequested {
        booking_id: Uuid,
        change_request_id: Uuid,
    },
    /// Expired checkout of a guest who accepted marketing emails (at most one email).
    CartAbandoned {
        booking_id: Uuid,
    },
    InquiryCreated {
        inquiry_id: Uuid,
    },
    /// Sign-in code + magic link. The address may have no account yet: everything is secret.
    AuthLoginCode {
        email: String,
        locale: String,
        code: String,
        token: String,
        return_to: Option<String>,
    },
    AccountCreated {
        user_id: Uuid,
    },
    AuthNewDevice {
        user_id: Uuid,
        session_id: Uuid,
    },
    /// `change`: `added`, `changed` or `removed`.
    AuthPasswordChanged {
        user_id: Uuid,
        change: String,
    },
    /// Code sent to the new address, notice to the current one.
    AuthEmailChangeRequested {
        user_id: Uuid,
        new_email: String,
        code: String,
    },
    AuthEmailChanged {
        user_id: Uuid,
        old_email: String,
    },
    AuthPasskeyAdded {
        user_id: Uuid,
    },
    AuthIdentityLinked {
        user_id: Uuid,
        provider: String,
    },
    BookingClaimRequested {
        booking_id: Uuid,
        user_id: Uuid,
        token: String,
    },
    BookingClaimed {
        booking_id: Uuid,
        user_id: Uuid,
    },
    AccountExportReady {
        user_id: Uuid,
        export_id: Uuid,
        token: String,
    },
    AccountDeletionScheduled {
        user_id: Uuid,
        request_id: Uuid,
        token: String,
    },
    /// Sent after the account is gone: the address only travels as a secret.
    AccountDeleted {
        email: String,
        locale: String,
    },
    NewsletterSubscribed {
        subscriber_id: Uuid,
        token: String,
    },
    PasswordResetRequested {
        user_id: Uuid,
        auth_token_id: Uuid,
        token: String,
    },
    EmailVerificationRequested {
        user_id: Uuid,
        auth_token_id: Uuid,
        token: String,
    },
    StaffInvited {
        user_id: Uuid,
        auth_token_id: Uuid,
        token: String,
        invited_by: Option<Uuid>,
    },
    ProductUpdated {
        product_id: Uuid,
    },
    SettingsUpdated {
        key: String,
    },
    MenuUpdated {
        menu_id: Uuid,
    },
    PageUpdated {
        page_id: Uuid,
    },
    /// Something a page section can show changed (media, review, FAQ, promotion, category,
    /// place, crop, amenity, gallery): cached pages that use it are invalidated.
    ContentChanged {
        ref_type: String,
        ref_id: Uuid,
    },
    /// URLs moved or changed indexability: the redirect map version is bumped (`redirects`) and
    /// the listed sitemap files are rebuilt on their next request (see `modules::seo`).
    SeoChanged {
        redirects: bool,
        sitemaps: Vec<String>,
    },
    /// A language was launched, withdrawn or reconfigured (`modules::i18n`): every cache built
    /// per language (catalog, pages, menus, settings, sitemaps, translation status) is dropped.
    LocalesChanged {
        code: String,
    },
    /// A media file finished processing (new upload or replaced file): `media::runner`.
    MediaReady {
        media_id: Uuid,
    },
    /// A media file's variants or texts changed: caches showing it are dropped.
    MediaUpdated {
        media_id: Uuid,
    },
    /// Weekly: licences of media files end within 30 days (`week` = `2026-W49`, the dedupe key).
    MediaLicencesExpiring {
        week: String,
    },
    /// Shop events (orders, stock, carts, provider webhooks): see [`crate::services::shop::events`].
    Shop(crate::services::shop::events::ShopEvent),
    Review(crate::services::reviews::events::ReviewEvent),
}

/// Payload of every `booking.*` event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookingPayload {
    pub booking_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentPayload {
    pub payment_id: Uuid,
    pub booking_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefundPayload {
    pub refund_id: Uuid,
    pub booking_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookingAccessPayload {
    pub booking_id: Uuid,
    #[serde(default)]
    pub secret: Option<TokenSecret>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeRequestPayload {
    pub booking_id: Uuid,
    pub change_request_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InquiryPayload {
    pub inquiry_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsletterPayload {
    pub subscriber_id: Uuid,
    #[serde(default)]
    pub secret: Option<TokenSecret>,
}

/// `auth.password_reset_requested`, `auth.email_verification_requested`, `auth.staff_invited`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthTokenPayload {
    pub user_id: Uuid,
    pub auth_token_id: Uuid,
    #[serde(default)]
    pub invited_by: Option<Uuid>,
    #[serde(default)]
    pub secret: Option<TokenSecret>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenSecret {
    pub token: String,
}

pub mod types {
    pub const BOOKING_CREATED: &str = "booking.created";
    pub const BOOKING_CONFIRMED: &str = "booking.confirmed";
    pub const BOOKING_MODIFIED: &str = "booking.modified";
    pub const BOOKING_CANCELLED: &str = "booking.cancelled";
    pub const BOOKING_EXPIRED: &str = "booking.expired";
    pub const BOOKING_PRE_ARRIVAL_DUE: &str = "booking.pre_arrival_due";
    pub const BOOKING_REVIEW_DUE: &str = "booking.review_due";
    pub const PAYMENT_SUCCEEDED: &str = "payment.succeeded";
    pub const PAYMENT_FAILED: &str = "payment.failed";
    pub const REFUND_SUCCEEDED: &str = "refund.succeeded";
    pub const BOOKING_DECLINED: &str = "booking.declined";
    pub const BOOKING_REQUEST_ACCEPTED: &str = "booking.request_accepted";
    pub const BOOKING_BALANCE_DUE: &str = "booking.balance_due";
    pub const BOOKING_BALANCE_FAILED: &str = "booking.balance_failed";
    pub const BOOKING_PRECHECKIN_DUE: &str = "booking.precheckin_due";
    pub const BOOKING_ACCESS_REQUESTED: &str = "booking.access_requested";
    pub const BOOKING_CHANGE_REQUESTED: &str = "booking.change_requested";
    pub const CART_ABANDONED: &str = "cart.abandoned";
    pub const INQUIRY_CREATED: &str = "inquiry.created";
    pub const AUTH_LOGIN_CODE: &str = "auth.login_code";
    pub const ACCOUNT_CREATED: &str = "account.created";
    pub const AUTH_NEW_DEVICE: &str = "auth.new_device";
    pub const AUTH_PASSWORD_CHANGED: &str = "auth.password_changed";
    pub const AUTH_EMAIL_CHANGE_REQUESTED: &str = "auth.email_change_requested";
    pub const AUTH_EMAIL_CHANGED: &str = "auth.email_changed";
    pub const AUTH_PASSKEY_ADDED: &str = "auth.passkey_added";
    pub const AUTH_IDENTITY_LINKED: &str = "auth.identity_linked";
    pub const BOOKING_CLAIM_REQUESTED: &str = "booking.claim_requested";
    pub const BOOKING_CLAIMED: &str = "booking.claimed";
    pub const ACCOUNT_EXPORT_READY: &str = "account.export_ready";
    pub const ACCOUNT_DELETION_SCHEDULED: &str = "account.deletion_scheduled";
    pub const ACCOUNT_DELETED: &str = "account.deleted";
    pub const NEWSLETTER_SUBSCRIBED: &str = "newsletter.subscribed";
    pub const PASSWORD_RESET_REQUESTED: &str = "auth.password_reset_requested";
    pub const EMAIL_VERIFICATION_REQUESTED: &str = "auth.email_verification_requested";
    pub const STAFF_INVITED: &str = "auth.staff_invited";
    pub const PRODUCT_UPDATED: &str = "product.updated";
    pub const SETTINGS_UPDATED: &str = "settings.updated";
    pub const MENU_UPDATED: &str = "menu.updated";
    pub const PAGE_UPDATED: &str = "page.updated";
    pub const CONTENT_CHANGED: &str = "content.changed";
    pub const SEO_CHANGED: &str = "seo.changed";
    pub const LOCALES_CHANGED: &str = "locales.changed";
    pub const MEDIA_READY: &str = "media.ready";
    pub const MEDIA_UPDATED: &str = "media.updated";
    pub const MEDIA_LICENCES_EXPIRING: &str = "media.licences_expiring";
}

impl Event {
    pub fn event_type(&self) -> &'static str {
        use types::*;
        match self {
            Self::BookingCreated { .. } => BOOKING_CREATED,
            Self::BookingConfirmed { .. } => BOOKING_CONFIRMED,
            Self::BookingModified { .. } => BOOKING_MODIFIED,
            Self::BookingCancelled { .. } => BOOKING_CANCELLED,
            Self::BookingExpired { .. } => BOOKING_EXPIRED,
            Self::BookingPreArrivalDue { .. } => BOOKING_PRE_ARRIVAL_DUE,
            Self::BookingReviewDue { .. } => BOOKING_REVIEW_DUE,
            Self::PaymentSucceeded { .. } => PAYMENT_SUCCEEDED,
            Self::PaymentFailed { .. } => PAYMENT_FAILED,
            Self::RefundSucceeded { .. } => REFUND_SUCCEEDED,
            Self::BookingDeclined { .. } => BOOKING_DECLINED,
            Self::BookingRequestAccepted { .. } => BOOKING_REQUEST_ACCEPTED,
            Self::BookingBalanceDue { .. } => BOOKING_BALANCE_DUE,
            Self::BookingBalanceFailed { .. } => BOOKING_BALANCE_FAILED,
            Self::BookingPrecheckinDue { .. } => BOOKING_PRECHECKIN_DUE,
            Self::BookingAccessRequested { .. } => BOOKING_ACCESS_REQUESTED,
            Self::BookingChangeRequested { .. } => BOOKING_CHANGE_REQUESTED,
            Self::CartAbandoned { .. } => CART_ABANDONED,
            Self::InquiryCreated { .. } => INQUIRY_CREATED,
            Self::AuthLoginCode { .. } => AUTH_LOGIN_CODE,
            Self::AccountCreated { .. } => ACCOUNT_CREATED,
            Self::AuthNewDevice { .. } => AUTH_NEW_DEVICE,
            Self::AuthPasswordChanged { .. } => AUTH_PASSWORD_CHANGED,
            Self::AuthEmailChangeRequested { .. } => AUTH_EMAIL_CHANGE_REQUESTED,
            Self::AuthEmailChanged { .. } => AUTH_EMAIL_CHANGED,
            Self::AuthPasskeyAdded { .. } => AUTH_PASSKEY_ADDED,
            Self::AuthIdentityLinked { .. } => AUTH_IDENTITY_LINKED,
            Self::BookingClaimRequested { .. } => BOOKING_CLAIM_REQUESTED,
            Self::BookingClaimed { .. } => BOOKING_CLAIMED,
            Self::AccountExportReady { .. } => ACCOUNT_EXPORT_READY,
            Self::AccountDeletionScheduled { .. } => ACCOUNT_DELETION_SCHEDULED,
            Self::AccountDeleted { .. } => ACCOUNT_DELETED,
            Self::NewsletterSubscribed { .. } => NEWSLETTER_SUBSCRIBED,
            Self::PasswordResetRequested { .. } => PASSWORD_RESET_REQUESTED,
            Self::EmailVerificationRequested { .. } => EMAIL_VERIFICATION_REQUESTED,
            Self::StaffInvited { .. } => STAFF_INVITED,
            Self::ProductUpdated { .. } => PRODUCT_UPDATED,
            Self::SettingsUpdated { .. } => SETTINGS_UPDATED,
            Self::MenuUpdated { .. } => MENU_UPDATED,
            Self::PageUpdated { .. } => PAGE_UPDATED,
            Self::ContentChanged { .. } => CONTENT_CHANGED,
            Self::SeoChanged { .. } => SEO_CHANGED,
            Self::LocalesChanged { .. } => LOCALES_CHANGED,
            Self::MediaReady { .. } => MEDIA_READY,
            Self::MediaUpdated { .. } => MEDIA_UPDATED,
            Self::MediaLicencesExpiring { .. } => MEDIA_LICENCES_EXPIRING,
            Self::Shop(e) => e.event_type(),
            Self::Review(e) => e.event_type(),
        }
    }

    /// `(aggregate_type, aggregate_id, payload)`.
    pub fn parts(&self) -> (&'static str, String, Value) {
        let secret = |token: &str| json!({ "token": token });
        match self {
            Self::BookingCreated { booking_id }
            | Self::BookingConfirmed { booking_id }
            | Self::BookingModified { booking_id }
            | Self::BookingCancelled { booking_id }
            | Self::BookingExpired { booking_id }
            | Self::BookingPreArrivalDue { booking_id }
            | Self::BookingReviewDue { booking_id }
            | Self::BookingDeclined { booking_id }
            | Self::BookingRequestAccepted { booking_id }
            | Self::BookingBalanceDue { booking_id }
            | Self::BookingBalanceFailed { booking_id }
            | Self::BookingPrecheckinDue { booking_id }
            | Self::CartAbandoned { booking_id } => (
                "booking",
                booking_id.to_string(),
                json!({ "booking_id": booking_id }),
            ),
            Self::PaymentSucceeded {
                payment_id,
                booking_id,
            }
            | Self::PaymentFailed {
                payment_id,
                booking_id,
            } => (
                "payment",
                payment_id.to_string(),
                json!({ "payment_id": payment_id, "booking_id": booking_id }),
            ),
            Self::RefundSucceeded {
                refund_id,
                booking_id,
            } => (
                "refund",
                refund_id.to_string(),
                json!({ "refund_id": refund_id, "booking_id": booking_id }),
            ),
            Self::BookingAccessRequested { booking_id, token } => (
                "booking",
                booking_id.to_string(),
                json!({ "booking_id": booking_id, SECRET_KEY: secret(token) }),
            ),
            Self::BookingChangeRequested {
                booking_id,
                change_request_id,
            } => (
                "booking",
                booking_id.to_string(),
                json!({ "booking_id": booking_id, "change_request_id": change_request_id }),
            ),
            Self::AuthLoginCode {
                email,
                locale,
                code,
                token,
                return_to,
            } => (
                "email",
                super::accounts::tokens::sha256_hex(email),
                json!({ "locale": locale, SECRET_KEY: { "email": email, "code": code, "token": token, "return_to": return_to } }),
            ),
            Self::AccountCreated { user_id } | Self::AuthPasskeyAdded { user_id } => {
                ("user", user_id.to_string(), json!({ "user_id": user_id }))
            }
            Self::AuthNewDevice {
                user_id,
                session_id,
            } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, "session_id": session_id }),
            ),
            Self::AuthPasswordChanged { user_id, change } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, "change": change }),
            ),
            Self::AuthEmailChangeRequested {
                user_id,
                new_email,
                code,
            } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, SECRET_KEY: { "new_email": new_email, "code": code } }),
            ),
            Self::AuthEmailChanged { user_id, old_email } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, SECRET_KEY: { "old_email": old_email } }),
            ),
            Self::AuthIdentityLinked { user_id, provider } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, "provider": provider }),
            ),
            Self::BookingClaimRequested {
                booking_id,
                user_id,
                token,
            } => (
                "booking",
                booking_id.to_string(),
                json!({ "booking_id": booking_id, "user_id": user_id, SECRET_KEY: secret(token) }),
            ),
            Self::BookingClaimed {
                booking_id,
                user_id,
            } => (
                "booking",
                booking_id.to_string(),
                json!({ "booking_id": booking_id, "user_id": user_id }),
            ),
            Self::AccountExportReady {
                user_id,
                export_id,
                token,
            } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, "export_id": export_id, SECRET_KEY: secret(token) }),
            ),
            Self::AccountDeletionScheduled {
                user_id,
                request_id,
                token,
            } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, "request_id": request_id, SECRET_KEY: secret(token) }),
            ),
            Self::AccountDeleted { email, locale } => (
                "email",
                super::accounts::tokens::sha256_hex(email),
                json!({ "locale": locale, SECRET_KEY: { "email": email } }),
            ),
            Self::InquiryCreated { inquiry_id } => (
                "inquiry",
                inquiry_id.to_string(),
                json!({ "inquiry_id": inquiry_id }),
            ),
            Self::NewsletterSubscribed {
                subscriber_id,
                token,
            } => (
                "newsletter_subscriber",
                subscriber_id.to_string(),
                json!({ "subscriber_id": subscriber_id, SECRET_KEY: secret(token) }),
            ),
            Self::PasswordResetRequested {
                user_id,
                auth_token_id,
                token,
            }
            | Self::EmailVerificationRequested {
                user_id,
                auth_token_id,
                token,
            } => (
                "user",
                user_id.to_string(),
                json!({ "user_id": user_id, "auth_token_id": auth_token_id, SECRET_KEY: secret(token) }),
            ),
            Self::StaffInvited {
                user_id,
                auth_token_id,
                token,
                invited_by,
            } => (
                "user",
                user_id.to_string(),
                json!({
                    "user_id": user_id, "auth_token_id": auth_token_id, "invited_by": invited_by,
                    SECRET_KEY: secret(token),
                }),
            ),
            Self::ProductUpdated { product_id } => (
                "product",
                product_id.to_string(),
                json!({ "product_id": product_id }),
            ),
            Self::SettingsUpdated { key } => ("setting", key.clone(), json!({ "key": key })),
            Self::MenuUpdated { menu_id } => (
                "nav_menu",
                menu_id.to_string(),
                json!({ "menu_id": menu_id }),
            ),
            Self::PageUpdated { page_id } => {
                ("page", page_id.to_string(), json!({ "page_id": page_id }))
            }
            Self::ContentChanged { ref_type, ref_id } => (
                "content",
                format!("{ref_type}:{ref_id}"),
                json!({ "ref_type": ref_type, "ref_id": ref_id }),
            ),
            Self::SeoChanged {
                redirects,
                sitemaps,
            } => (
                "seo",
                "site".into(),
                json!({ "redirects": redirects, "sitemaps": sitemaps }),
            ),
            Self::LocalesChanged { code } => ("locale", code.clone(), json!({ "code": code })),
            Self::MediaReady { media_id } | Self::MediaUpdated { media_id } => (
                "media_asset",
                media_id.to_string(),
                json!({ "media_id": media_id }),
            ),
            Self::MediaLicencesExpiring { week } => {
                ("media_licences", week.clone(), json!({ "week": week }))
            }
            Self::Shop(e) => e.parts(),
            Self::Review(e) => e.parts(),
        }
    }
}

/// Writes `event` in the caller's transaction, available immediately.
pub async fn enqueue(conn: &mut PgConnection, event: &Event) -> sqlx::Result<i64> {
    let (aggregate_type, aggregate_id, payload) = event.parts();
    sqlx::query_scalar!(
        "INSERT INTO outbox_events (aggregate_type, aggregate_id, event_type, payload)
         VALUES ($1, $2, $3, $4) RETURNING id",
        aggregate_type,
        aggregate_id,
        event.event_type(),
        payload
    )
    .fetch_one(conn)
    .await
}

/// Writes `event` to be handled at `available_at`, at most once per `dedupe_key`. Returns
/// `None` when an event with that key already exists.
pub async fn enqueue_scheduled(
    conn: &mut PgConnection,
    event: &Event,
    available_at: DateTime<Utc>,
    dedupe_key: &str,
) -> sqlx::Result<Option<i64>> {
    let (aggregate_type, aggregate_id, payload) = event.parts();
    sqlx::query_scalar!(
        "INSERT INTO outbox_events (aggregate_type, aggregate_id, event_type, payload, available_at, dedupe_key)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (dedupe_key) DO NOTHING
         RETURNING id",
        aggregate_type,
        aggregate_id,
        event.event_type(),
        payload,
        available_at,
        dedupe_key
    )
    .fetch_optional(conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_carry_ids_and_secrets_are_isolated() {
        let id = Uuid::nil();
        let (aggregate, aggregate_id, payload) = Event::BookingCreated { booking_id: id }.parts();
        assert_eq!(
            (aggregate, aggregate_id.as_str()),
            ("booking", id.to_string().as_str())
        );
        assert_eq!(payload, json!({ "booking_id": id }));

        let (_, _, payload) = Event::PasswordResetRequested {
            user_id: id,
            auth_token_id: id,
            token: "raw".into(),
        }
        .parts();
        assert_eq!(payload[SECRET_KEY]["token"], "raw");
        let parsed: AuthTokenPayload = serde_json::from_value(payload).unwrap();
        assert_eq!(parsed.secret.unwrap().token, "raw");
    }

    #[test]
    fn every_event_type_matches_the_database_check() {
        let id = Uuid::nil();
        for event in [
            Event::BookingPreArrivalDue { booking_id: id },
            Event::PaymentSucceeded {
                payment_id: id,
                booking_id: id,
            },
            Event::EmailVerificationRequested {
                user_id: id,
                auth_token_id: id,
                token: String::new(),
            },
            Event::SettingsUpdated {
                key: "site.name".into(),
            },
        ] {
            let t = event.event_type();
            let (aggregate, verb) = t.split_once('.').unwrap();
            assert!(
                [aggregate, verb].iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c == '_')),
                "{t}"
            );
        }
    }
}
