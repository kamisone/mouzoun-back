//! Transactional emails end to end, against a real PostgreSQL: events → handlers → templates →
//! sender, with idempotency, retries, locales and scheduling.

use std::{sync::Arc, time::Duration as StdDuration};

use crate::common::{JWT_SECRET, fixtures::*, test_config};
use chrono::{Duration, Utc};
use mouzoun_api::{
    db::{bookings::CancelledBy, types::Locale},
    services::{
        booking::{self, AccommodationRequest, ActivityRequest, CustomerRef},
        email::{
            EmailSettings, Mailer, admin, handler::EmailHandler, samples::TEMPLATE_CODES,
            sender::RecordingSender, templates,
        },
        outbox::{self, Event},
    },
    worker::{self, Registry, process_batch, scheduler},
};
use serde_json::json;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const SITE: &str = "https://mouzoun.test";

fn mailer(db: &PgPool, sender: &Arc<RecordingSender>) -> Mailer {
    Mailer::new(
        db.clone(),
        sender.clone(),
        EmailSettings {
            public_site_url: SITE.into(),
            media_base_url: "https://cdn.test".into(),
            link_secret: JWT_SECRET.into(),
            reply_to: None,
            api_public_url: "https://api.mouzoun.test".into(),
        },
    )
}

fn registry(db: &PgPool, mailer: &Mailer) -> Registry {
    Registry::new().register(Arc::new(EmailHandler::new(db.clone(), mailer.clone())))
}

/// A booking (pending) for `email` in `locale`; its `booking.created` event is marked done.
async fn booked(db: &PgPool, locale: &str, email: &str, preferred: Option<&str>) -> Uuid {
    let guests = guest_ids(db).await;
    let tent = accommodation(db, "unit", 2).await;
    let mut meta = meta(email);
    meta.locale = Locale::new(locale);
    if let CustomerRef::New(customer) = &mut meta.customer {
        customer.preferred_locale = preferred.map(Locale::new);
    }
    let created = booking::book_accommodation(
        db,
        &AccommodationRequest {
            product_id: tent,
            arrival: d(2027, 1, 10),
            departure: d(2027, 1, 12),
            quantity: 1,
            guests: adults(&guests, 2),
            meta,
        },
        now(),
        today(),
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE outbox_events SET processed_at = now() WHERE event_type = 'booking.created'",
    )
    .execute(db)
    .await
    .unwrap();
    created.booking_id
}

async fn event(db: &PgPool, event_type: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT id FROM outbox_events WHERE event_type = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(event_type)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn drain(db: &PgPool, registry: &Registry) {
    while process_batch(db, registry, 20, 8, now())
        .await
        .unwrap()
        .claimed
        > 0
    {}
}

#[sqlx::test(migrations = "./migrations")]
async fn confirming_a_booking_emails_the_guest_in_their_language_within_two_seconds(db: PgPool) {
    let booking_id = booked(&db, "ar", "amina@example.com", None).await;
    let sender = Arc::new(RecordingSender::default());
    let mut config = test_config().worker;
    config.poll_interval = StdDuration::from_secs(60); // only NOTIFY can wake it in time
    let shutdown = CancellationToken::new();
    let tasks = worker::spawn(
        db.clone(),
        registry(&db, &mailer(&db, &sender)),
        config,
        shutdown.clone(),
    );
    // No wait for LISTEN: the dispatcher listens first, then drains what is already due.
    let started = std::time::Instant::now();
    booking::confirm_booking(&db, booking_id, None, now())
        .await
        .unwrap();
    sender.wait_for(1, StdDuration::from_secs(2)).await;
    let elapsed = started.elapsed();
    shutdown.cancel();
    for t in tasks {
        t.await.unwrap();
    }

    let sent = sender.sent();
    assert_eq!(sent.len(), 1, "sent within {elapsed:?}");
    assert!(elapsed < StdDuration::from_secs(2), "{elapsed:?}");
    let email = &sent[0];
    assert_eq!(email.to_email, "amina@example.com");
    assert!(
        email.subject.starts_with("تم تأكيد إقامتك"),
        "{}",
        email.subject
    );
    assert!(email.html.contains(r#"dir="rtl""#) && email.html.contains(r#"lang="ar""#));
    assert!(email.text.contains("MZ-"), "text version present");
    let status: String = sqlx::query_scalar("SELECT status FROM email_log WHERE booking_id = $1")
        .bind(booking_id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "sent");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_sender_failing_twice_retries_with_backoff_and_sends_once(db: PgPool) {
    let booking_id = booked(&db, "fr", "retry@example.com", None).await;
    booking::confirm_booking(&db, booking_id, None, now())
        .await
        .unwrap();
    let id = event(&db, "booking.confirmed").await;
    let sender = Arc::new(RecordingSender::failing(2));
    let registry = registry(&db, &mailer(&db, &sender));

    let mut t = now();
    for (attempt, nominal) in [(1, 30.0), (2, 120.0)] {
        assert_eq!(
            process_batch(&db, &registry, 10, 8, t)
                .await
                .unwrap()
                .retried,
            1
        );
        let (attempts, available_at): (i32, chrono::DateTime<Utc>) =
            sqlx::query_as("SELECT attempts, available_at FROM outbox_events WHERE id = $1")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(attempts, attempt);
        let delay = (available_at - t).num_milliseconds() as f64 / 1000.0;
        assert!(
            (nominal * 0.9 - 0.01..=nominal * 1.1 + 0.01).contains(&delay),
            "delay {delay}"
        );
        t = available_at;
    }
    assert_eq!(
        process_batch(&db, &registry, 10, 8, t)
            .await
            .unwrap()
            .processed,
        1
    );

    let (attempts, processed): (i32, bool) = sqlx::query_as(
        "SELECT attempts, processed_at IS NOT NULL FROM outbox_events WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((attempts, processed), (2, true));
    assert_eq!(sender.attempts(), 3);
    assert_eq!(sender.sent().len(), 1, "exactly one email");
    let (status, log_attempts): (String, i32) =
        sqlx::query_as("SELECT status, attempts FROM email_log WHERE outbox_event_id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), log_attempts), ("sent", 3));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_retried_event_never_emails_twice(db: PgPool) {
    let booking_id = booked(&db, "fr", "crash@example.com", None).await;
    booking::confirm_booking(&db, booking_id, None, now())
        .await
        .unwrap();
    let id = event(&db, "booking.confirmed").await;
    let sender = Arc::new(RecordingSender::default());
    let registry = registry(&db, &mailer(&db, &sender));

    // Crash after the provider accepted the email, before the event was committed: the log says
    // `sent`, the event is still pending.
    sqlx::query(
        "INSERT INTO email_log (template_code, to_email, booking_id, outbox_event_id, status, sent_at)
         VALUES ('booking_confirmation', 'crash@example.com', $1, $2, 'sent', now())",
    )
    .bind(booking_id)
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    drain(&db, &registry).await;
    assert!(sender.sent().is_empty(), "already sent: not sent again");

    // Crash *during* the send (status `sending`): delivery unknown, still not resent.
    let other = booked(&db, "fr", "unsure@example.com", None).await;
    booking::confirm_booking(&db, other, None, now())
        .await
        .unwrap();
    let id = event(&db, "booking.confirmed").await;
    sqlx::query(
        "INSERT INTO email_log (template_code, to_email, booking_id, outbox_event_id, status)
         VALUES ('booking_confirmation', 'unsure@example.com', $1, $2, 'sending')",
    )
    .bind(other)
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    drain(&db, &registry).await;
    assert!(
        sender.sent().is_empty(),
        "uncertain delivery is never retried automatically"
    );
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, error FROM email_log WHERE outbox_event_id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(status, "sending");
    assert!(error.unwrap().contains("delivery unknown"));
}

#[sqlx::test(migrations = "./migrations")]
async fn every_seeded_template_renders_in_french_english_and_arabic(db: PgPool) {
    let sender = Arc::new(RecordingSender::default());
    let mailer = mailer(&db, &sender);
    for code in TEMPLATE_CODES {
        for locale in ["fr", "en", "ar"] {
            let out = admin::render_preview(&mailer, code, locale, None)
                .await
                .unwrap_or_else(|e| panic!("{code} [{locale}]: {e}"));
            assert!(!out.subject.is_empty(), "{code} [{locale}]");
            assert!(
                out.html.contains(&format!(r#"lang="{locale}""#)),
                "{code} [{locale}]"
            );
            assert_eq!(
                out.html.contains(r#"dir="rtl""#),
                locale == "ar",
                "{code} [{locale}]"
            );
            for rendered in [&out.subject, &out.html, &out.text] {
                assert!(
                    !rendered.contains("{{") && !rendered.contains("{%"),
                    "{code} [{locale}] left a tag"
                );
            }
            assert!(
                out.text.len() > 80,
                "{code} [{locale}]: text version generated"
            );
        }
    }
}

/// Migration `0040_email_es_de`: every customer template exists in Spanish and German, renders
/// in that language (not through the fallback) and uses exactly the French version's variables.
#[sqlx::test(migrations = "./migrations")]
async fn every_customer_template_is_translated_into_spanish_and_german(db: PgPool) {
    let sender = Arc::new(RecordingSender::default());
    let mailer = mailer(&db, &sender);
    let variables = |source: &str| {
        let env = minijinja::Environment::new();
        let mut used: Vec<String> = env
            .template_from_str(source)
            .unwrap_or_else(|e| panic!("{e}: {source}"))
            .undeclared_variables(true)
            .into_iter()
            .collect();
        used.sort();
        used
    };
    let customer = TEMPLATE_CODES.iter().filter(|c| !c.starts_with("staff_"));
    assert_eq!(customer.clone().count(), 50);
    for code in customer {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT t.locale, t.subject, t.body_html FROM email_template_translations t
             JOIN email_templates e ON e.id = t.email_template_id
             WHERE e.code = $1 AND t.locale IN ('fr', 'es', 'de') ORDER BY t.locale",
        )
        .bind(code)
        .fetch_all(&db)
        .await
        .unwrap();
        let fr = rows.iter().find(|r| r.0 == "fr").expect("French");
        for locale in ["es", "de"] {
            let row = rows
                .iter()
                .find(|r| r.0 == locale)
                .unwrap_or_else(|| panic!("{code} [{locale}] missing"));
            assert_eq!(
                variables(&row.1),
                variables(&fr.1),
                "{code} [{locale}] subject"
            );
            assert_eq!(
                variables(&row.2),
                variables(&fr.2),
                "{code} [{locale}] body"
            );
            let out = admin::render_preview(&mailer, code, locale, None)
                .await
                .unwrap_or_else(|e| panic!("{code} [{locale}]: {e}"));
            assert!(
                out.html.contains(&format!(r#"lang="{locale}""#)),
                "{code} [{locale}] sent in its own language"
            );
            for rendered in [&out.subject, &out.html, &out.text] {
                assert!(
                    !rendered.contains("{{") && !rendered.contains("{%"),
                    "{code} [{locale}] left a tag"
                );
                for french in ["L'équipe", "Voir ma", "Vendeur :", "Une question"] {
                    assert!(!rendered.contains(french), "{code} [{locale}]: {french}");
                }
            }
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn locales_follow_the_booking_then_customer_then_fall_back(db: PgPool) {
    let sender = Arc::new(RecordingSender::default());
    let registry = registry(&db, &mailer(&db, &sender));

    // English deactivated: booking.locale (en) is skipped, the customer's preference (ar) wins.
    sqlx::query("UPDATE locales SET is_active = false WHERE code = 'en'")
        .execute(&db)
        .await
        .unwrap();
    let b = booked(&db, "en", "pref@example.com", Some("ar")).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    drain(&db, &registry).await;
    assert!(sender.sent()[0].html.contains(r#"lang="ar""#));

    // The Arabic translation is missing: the default locale (fr) is used.
    sqlx::query(
        "DELETE FROM email_template_translations WHERE locale = 'ar' AND email_template_id =
           (SELECT id FROM email_templates WHERE code = 'booking_confirmation')",
    )
    .execute(&db)
    .await
    .unwrap();
    let b = booked(&db, "ar", "fallback@example.com", None).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    drain(&db, &registry).await;
    let email = &sender.sent()[1];
    assert!(
        email.html.contains(r#"lang="fr""#)
            && email.subject.starts_with("Votre séjour est confirmé")
    );
    let locale: String =
        sqlx::query_scalar("SELECT locale FROM email_log WHERE to_email = 'fallback@example.com'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(locale, "fr");
}

#[sqlx::test(migrations = "./migrations")]
async fn templates_with_unknown_variables_are_rejected_on_save_and_at_send_time(db: PgPool) {
    let err = templates::save_translation(
        &db,
        "booking_confirmation",
        "fr",
        "Hi",
        "<p>{{ guest.password }} {{ card_number }}</p>",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("card_number"), "{err}");
    templates::save_translation(
        &db,
        "booking_confirmation",
        "fr",
        "Hi {{ guest.first_name }}",
        "<p>{{ booking.reference }}</p>",
        "",
    )
    .await
    .unwrap();

    // A template broken behind the validator's back: the event dies at once, nothing is sent.
    sqlx::query(
        "UPDATE email_template_translations SET body_html = '<p>{{ card_number }}</p>'
         WHERE email_template_id = (SELECT id FROM email_templates WHERE code = 'booking_confirmation')",
    )
    .execute(&db)
    .await
    .unwrap();
    let b = booked(&db, "fr", "broken@example.com", None).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    let sender = Arc::new(RecordingSender::default());
    let report = process_batch(&db, &registry(&db, &mailer(&db, &sender)), 10, 8, now())
        .await
        .unwrap();
    assert_eq!(report.dead, 1, "render errors are permanent, not retried");
    assert!(sender.sent().is_empty());
    let (status, error): (String, String) =
        sqlx::query_as("SELECT status, error FROM email_log WHERE to_email = 'broken@example.com'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert!(error.contains("card_number"), "{error}");
}

#[sqlx::test(migrations = "./migrations")]
async fn new_bookings_notify_guest_and_staff_each_in_their_language(db: PgPool) {
    sqlx::query("UPDATE settings SET value = '\"ops@mouzoun.test\"' WHERE key = 'notifications.staff_email'")
        .execute(&db)
        .await
        .unwrap();
    booked(&db, "en", "guest@example.com", None).await;
    sqlx::query(
        "UPDATE outbox_events SET processed_at = NULL WHERE event_type = 'booking.created'",
    )
    .execute(&db)
    .await
    .unwrap();
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &registry(&db, &mailer(&db, &sender))).await;

    let sent = sender.sent();
    assert_eq!(sent.len(), 2);
    let guest = sent
        .iter()
        .find(|e| e.to_email == "guest@example.com")
        .unwrap();
    assert!(
        guest
            .subject
            .starts_with("We have received your booking request"),
        "{}",
        guest.subject
    );
    let staff = sent
        .iter()
        .find(|e| e.to_email == "ops@mouzoun.test")
        .unwrap();
    assert!(
        staff.subject.starts_with("Nouvelle réservation"),
        "staff emails use the default locale"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn expired_holds_emit_booking_expired_and_tell_the_guest(db: PgPool) {
    let b = booked(&db, "fr", "late@example.com", None).await;
    let expired = booking::expire_holds(&db, now() + Duration::hours(1), 10)
        .await
        .unwrap();
    assert_eq!(expired, 1);
    event(&db, "booking.expired").await;
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &registry(&db, &mailer(&db, &sender))).await;
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].subject.contains("a expiré"), "{}", sent[0].subject);

    // A guest cancellation is a different email.
    let b2 = booked(&db, "fr", "cancel@example.com", None).await;
    let cancellation = booking::Cancellation {
        by: CancelledBy::Customer,
        reason: None,
        changed_by: None,
    };
    booking::cancel_booking(&db, b2, &cancellation, now())
        .await
        .unwrap();
    drain(&db, &registry(&db, &mailer(&db, &sender))).await;
    assert!(
        sender.sent()[1]
            .subject
            .starts_with("Annulation de votre réservation")
    );
    let _ = b;
}

#[sqlx::test(migrations = "./migrations")]
async fn pre_arrival_emails_are_planned_once_and_sent_on_time(db: PgPool) {
    let b = booked(&db, "fr", "soon@example.com", None).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    sqlx::query(
        "UPDATE outbox_events SET processed_at = now() WHERE event_type = 'booking.confirmed'",
    )
    .execute(&db)
    .await
    .unwrap();
    // Only the pre-arrival email here (the pre-check-in reminder has its own test).
    sqlx::query("UPDATE bookings SET precheckin_completed_at = now() WHERE id = $1")
        .bind(b)
        .execute(&db)
        .await
        .unwrap();

    let planned = scheduler::plan(&db, now()).await.unwrap();
    assert_eq!(planned.pre_arrival, 1);
    assert_eq!(planned.precheckin_reminder, 0);
    assert_eq!(
        scheduler::plan(&db, now()).await.unwrap().pre_arrival,
        0,
        "planning is idempotent"
    );
    let (count, available_at): (i64, chrono::DateTime<Utc>) = sqlx::query_as(
        "SELECT count(*), max(available_at) FROM outbox_events WHERE event_type = 'booking.pre_arrival_due'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(count, 1);
    // Arrival 10 Jan, 3 days before at 09:00 Casablanca (UTC+0 since September 2026).
    assert_eq!(
        available_at,
        "2027-01-07T09:00:00Z"
            .parse::<chrono::DateTime<Utc>>()
            .unwrap()
    );

    let sender = Arc::new(RecordingSender::default());
    let registry = registry(&db, &mailer(&db, &sender));
    assert_eq!(
        process_batch(&db, &registry, 10, 8, now())
            .await
            .unwrap()
            .claimed,
        0,
        "not before it is due"
    );
    assert_eq!(
        process_batch(&db, &registry, 10, 8, available_at)
            .await
            .unwrap()
            .processed,
        1
    );
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].subject.contains("M'ssici approche"));
    assert!(sent[0].text.contains("Rissani"));

    // Re-planning after it was sent never creates a second one.
    scheduler::plan(&db, now()).await.unwrap();
    assert!(
        process_batch(&db, &registry, 10, 8, available_at + Duration::days(1))
            .await
            .unwrap()
            .claimed
            == 0
    );
    assert_eq!(sender.sent().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn account_emails_carry_the_one_time_token_which_is_then_scrubbed(db: PgPool) {
    let user_id =
        crate::common::create_user(&db, "staff@mouzoun.test", "x", true, Some("manager")).await;
    let token_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth_tokens (id, user_id, purpose, token_hash, expires_at)
         VALUES ($1, $2, 'password_reset', '\\x01', now() + interval '1 hour')",
    )
    .bind(token_id)
    .bind(user_id)
    .execute(&db)
    .await
    .unwrap();
    let mut conn = db.acquire().await.unwrap();
    let id = outbox::enqueue(
        &mut conn,
        &Event::PasswordResetRequested {
            user_id,
            auth_token_id: token_id,
            token: "raw-token-123".into(),
        },
    )
    .await
    .unwrap();
    drop(conn);

    let sender = Arc::new(RecordingSender::default());
    drain(&db, &registry(&db, &mailer(&db, &sender))).await;
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .text
            .contains(&format!("{SITE}/admin/reset-password?token=raw-token-123")),
        "{}",
        sent[0].text
    );
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM outbox_events WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        payload,
        json!({ "user_id": user_id, "auth_token_id": token_id })
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn inquiries_get_an_auto_reply_and_notify_the_team(db: PgPool) {
    sqlx::query("UPDATE settings SET value = '\"ops@mouzoun.test\"' WHERE key = 'notifications.staff_email'")
        .execute(&db)
        .await
        .unwrap();
    let inquiry_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO inquiries (id, kind, name, email, locale, subject, message, group_size)
         VALUES ($1, 'group', 'Lucas', 'lucas@example.com', 'en', 'Group of 12', 'Hello <b>there</b>', 12)",
    )
    .bind(inquiry_id)
    .execute(&db)
    .await
    .unwrap();
    let mut conn = db.acquire().await.unwrap();
    outbox::enqueue(&mut conn, &Event::InquiryCreated { inquiry_id })
        .await
        .unwrap();
    drop(conn);

    let sender = Arc::new(RecordingSender::default());
    drain(&db, &registry(&db, &mailer(&db, &sender))).await;
    let sent = sender.sent();
    let reply = sent
        .iter()
        .find(|e| e.to_email == "lucas@example.com")
        .unwrap();
    assert_eq!(reply.subject, "We have received your message");
    assert!(
        reply.html.contains("Hello &lt;b&gt;there"),
        "guest input is escaped"
    );
    assert!(!reply.html.contains("<b>there"), "never injected as markup");
    let staff = sent
        .iter()
        .find(|e| e.to_email == "ops@mouzoun.test")
        .unwrap();
    assert!(staff.subject.starts_with("Nouvelle demande"));
}

#[sqlx::test(migrations = "./migrations")]
async fn precheckin_reminders_are_planned_until_the_register_is_complete(db: PgPool) {
    let b = booked(&db, "en", "register@example.com", None).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    sqlx::query("UPDATE outbox_events SET processed_at = now()")
        .execute(&db)
        .await
        .unwrap();
    let planned = scheduler::plan(&db, now()).await.unwrap();
    assert_eq!(planned.precheckin_reminder, 1);
    let available_at: chrono::DateTime<Utc> = sqlx::query_scalar(
        "SELECT available_at FROM outbox_events WHERE event_type = 'booking.precheckin_due'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    // Arrival 10 January, 5 days before at 10:00 camp time.
    assert_eq!(
        available_at,
        "2027-01-05T10:00:00Z"
            .parse::<chrono::DateTime<Utc>>()
            .unwrap()
    );

    // Completed meanwhile: the reminder is skipped when it becomes due.
    sqlx::query("UPDATE bookings SET precheckin_completed_at = now() WHERE id = $1")
        .bind(b)
        .execute(&db)
        .await
        .unwrap();
    let sender = Arc::new(RecordingSender::default());
    let registry = registry(&db, &mailer(&db, &sender));
    process_batch(&db, &registry, 10, 8, available_at)
        .await
        .unwrap();
    assert!(
        sender
            .sent()
            .iter()
            .all(|e| !e.subject.contains("register"))
    );
}

/// An activity on its own has an arrival day but no departure: every booking email still renders
/// (the summary used to format the missing departure and the event went dead).
#[sqlx::test(migrations = "./migrations")]
async fn an_activity_booked_alone_gets_its_emails(db: PgPool) {
    let sender = Arc::new(RecordingSender::default());
    let registry = registry(&db, &mailer(&db, &sender));
    sqlx::query("UPDATE settings SET value = '\"ops@mouzoun.test\"' WHERE key = 'notifications.staff_email'")
        .execute(&db)
        .await
        .unwrap();
    let guests = guest_ids(&db).await;
    let tour = quad_tour(&db, 8, 4).await;
    let created = booking::book_activity(
        &db,
        &ActivityRequest {
            slot_id: tour.slot_id,
            guests: adults(&guests, 2),
            quantity: 1,
            meta: meta("quad@example.com"),
        },
        now(),
        today(),
    )
    .await
    .unwrap();
    booking::confirm_booking(&db, created.booking_id, None, now())
        .await
        .unwrap();
    drain(&db, &registry).await;

    let dead: Vec<String> = sqlx::query_scalar(
        "SELECT event_type || ': ' || COALESCE(last_error, '') FROM outbox_events WHERE failed_at IS NOT NULL",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert!(dead.is_empty(), "{dead:?}");
    let sent = sender.sent();
    let to_guest: Vec<&str> = sent
        .iter()
        .filter(|e| e.to_email == "quad@example.com")
        .map(|e| e.subject.as_str())
        .collect();
    assert!(!to_guest.is_empty(), "the guest is told");
    assert!(
        sent.iter().any(|e| e.to_email == "ops@mouzoun.test"),
        "the staff is told"
    );
    for email in &sent {
        assert!(!email.html.contains("None"), "{}", email.subject);
    }
}

/// es and de are strict languages: an email goes out in the booking's language when its template
/// is translated, otherwise in the language's fallback (`fallback_code`: de → en), whole, with
/// the wanted language kept in the email log. Dates and amounts follow the language used.
#[sqlx::test(migrations = "./migrations")]
async fn emails_follow_the_booking_language_then_its_fallback_never_mixed(db: PgPool) {
    let sender = Arc::new(RecordingSender::default());
    let registry = registry(&db, &mailer(&db, &sender));
    // The owner's own Spanish text; no German template at all (0040's rows removed).
    sqlx::query(
        "DELETE FROM email_template_translations WHERE locale IN ('es', 'de')
           AND email_template_id = (SELECT id FROM email_templates WHERE code = 'booking_confirmation')",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
         SELECT email_template_id, 'es', 'Tu estancia está confirmada', body_html, body_text
         FROM email_template_translations WHERE locale = 'fr'
           AND email_template_id = (SELECT id FROM email_templates WHERE code = 'booking_confirmation')",
    )
    .execute(&db)
    .await
    .unwrap();

    let b = booked(&db, "es", "ana@example.com", None).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    drain(&db, &registry).await;
    let es = &sender.sent()[0];
    assert!(
        es.subject.starts_with("Tu estancia está confirmada"),
        "{}",
        es.subject
    );
    assert!(es.html.contains(r#"lang="es""#));
    assert!(
        es.html.contains("de enero de 2027"),
        "Spanish dates: {}",
        es.html
    );
    let (locale, requested): (String, Option<String>) = sqlx::query_as(
        "SELECT locale, requested_locale FROM email_log WHERE to_email = 'ana@example.com'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((locale.as_str(), requested), ("es", None));

    // No German template: the English one, whole; the log says German was wanted.
    let b = booked(&db, "de", "jonas@example.com", None).await;
    booking::confirm_booking(&db, b, None, now()).await.unwrap();
    drain(&db, &registry).await;
    let de = &sender.sent()[1];
    assert!(de.html.contains(r#"lang="en""#), "sent in English");
    assert!(
        de.html.contains("January 2027")
            && !de.html.contains("Januar 2027")
            && !de.html.contains("janvier"),
        "never mixed"
    );
    let (locale, requested): (String, Option<String>) = sqlx::query_as(
        "SELECT locale, requested_locale FROM email_log WHERE to_email = 'jonas@example.com'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((locale.as_str(), requested.as_deref()), ("en", Some("de")));

    // An empty translation counts as missing.
    sqlx::query(
        "INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
         SELECT id, 'de', '', '', '' FROM email_templates WHERE code = 'booking_confirmation'",
    )
    .execute(&db)
    .await
    .unwrap();
    let t = templates::load(&db, "booking_confirmation", "de")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((t.locale.as_str(), t.requested.as_str()), ("en", "de"));
}

/// The weekly licence check: one email per ISO week to the staff who manage media, listing the
/// licences that end within 30 days, in their language.
#[sqlx::test(migrations = "./migrations")]
async fn expiring_media_licences_are_emailed_to_media_managers_once_a_week(db: PgPool) {
    use mouzoun_api::modules::media::licences::{self, LicenceEmailHandler};
    let sender = Arc::new(RecordingSender::default());
    let mailer = mailer(&db, &sender);
    let registry = Registry::new().register(Arc::new(LicenceEmailHandler::new(
        db.clone(),
        mailer.clone(),
        SITE.into(),
    )));
    // Nothing expires: nothing queued.
    assert!(!licences::schedule(&db, now()).await.unwrap());
    sqlx::query(
        "INSERT INTO media_assets (bucket, object_key, original_filename, mime_type, kind, size_bytes, license,
                                   license_expires_at, credit)
         VALUES ('b', 'media/x.jpg', 'dunes-agence.jpg', 'image/jpeg', 'image', 1, 'stock', current_date + 12, 'Agence Sahara')",
    )
    .execute(&db)
    .await
    .unwrap();
    let editor =
        crate::common::create_user(&db, "editrice@test.ma", "x", true, Some("editor")).await;
    sqlx::query("UPDATE users SET status = 'active', preferred_locale = 'en' WHERE id = $1")
        .bind(editor)
        .execute(&db)
        .await
        .unwrap();
    crate::common::create_user(&db, "accueil@test.ma", "x", true, Some("reception")).await;
    assert!(licences::schedule(&db, now()).await.unwrap());
    assert!(
        !licences::schedule(&db, now()).await.unwrap(),
        "once a week"
    );
    drain(&db, &registry).await;
    let sent = sender.sent();
    let to_editor = sent
        .iter()
        .find(|m| m.to_email == "editrice@test.ma")
        .expect("the editor manages media");
    assert!(
        to_editor.subject.starts_with("Photo licences to renew"),
        "{}",
        to_editor.subject
    );
    assert!(
        to_editor.html.contains("dunes-agence.jpg") && to_editor.html.contains("Agence Sahara")
    );
    assert!(to_editor.html.contains("/admin/media?licence=expiring"));
    assert!(
        sent.iter().all(|m| m.to_email != "accueil@test.ma"),
        "reception does not manage media"
    );
}
