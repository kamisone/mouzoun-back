//! Strict languages (es, de) and per-locale publication (back/docs/i18n/README.md):
//! completeness, publish and unpublish rules, the save guard, the "fr modifié" flag, the public
//! API in a strict language (no other language anywhere), fallback languages unchanged, the
//! route registry and the per-language sitemaps.

use std::collections::BTreeMap;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::TestApp;

const API: &str = "/v1/admin/catalog";
/// Text only the French version contains: must never appear in a strict-locale response.
const FR_MARK: &str = "Uniquement-en-français";

fn tr(name: &str, slug: &str, short: &str) -> Value {
    json!({ "name": name, "slug": slug, "short_description": short, "highlights": ["Dunes"] })
}

fn fr() -> Value {
    tr(
        &format!("Khaïma {FR_MARK}"),
        "khaima",
        &format!("Bref {FR_MARK}"),
    )
}

fn es_full() -> Value {
    tr("Jaima nómada", "jaima", "Una jaima en las dunas")
}

async fn stay(app: &TestApp, translations: Value) -> Uuid {
    let (st, p) = app
        .admin(
            Method::POST,
            &format!("{API}/stays"),
            Some(json!({
                "booking_mode": "instant",
                "translations": translations,
                "details": { "accommodation_kind": "nomad_tent", "inventory_mode": "unit", "max_guests": 4,
                             "standard_occupancy": 2, "bed_configuration": [{ "type": "double", "count": 1 }],
                             "min_nights": 1, "max_nights": 14 },
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{p}");
    p["id"].as_str().unwrap().parse().unwrap()
}

/// Live in the default locale (the editors' checklist is tested elsewhere).
async fn go_live(db: &PgPool, id: Uuid) {
    sqlx::query("UPDATE products SET status = 'published', published_at = now() - interval '1 minute' WHERE id = $1")
        .bind(id)
        .execute(db)
        .await
        .unwrap();
}

async fn make_public(db: &PgPool, code: &str, public: bool) {
    sqlx::query("UPDATE locales SET is_public = $2 WHERE code = $1")
        .bind(code)
        .bind(public)
        .execute(db)
        .await
        .unwrap();
}

/// PATCH the stay with its current state plus `translations`.
async fn save_translations(
    app: &TestApp,
    id: Uuid,
    translations: Value,
    query: &str,
) -> (StatusCode, Value) {
    let (st, p) = app
        .admin(Method::GET, &format!("{API}/stays/{id}"), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let body = json!({
        "updated_at": p["updated_at"], "booking_mode": p["booking_mode"], "translations": translations,
        "details": p["details"], "cover_media_id": p["cover_media_id"], "gallery_media_ids": p["gallery_media_ids"],
        "category_ids": p["category_ids"],
    });
    app.admin(
        Method::PATCH,
        &format!("{API}/stays/{id}{query}"),
        Some(body),
    )
    .await
}

async fn status_of(app: &TestApp, entity: &str, id: Uuid, locale: &str) -> Value {
    let (st, body) = app
        .admin(
            Method::GET,
            &format!("/v1/admin/i18n/{entity}/{id}/status"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["locale"] == locale)
        .cloned()
        .unwrap_or_else(|| panic!("no {locale} in {body}"))
}

fn missing_paths(v: &Value) -> Vec<String> {
    v["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect()
}

async fn locale_action(
    app: &TestApp,
    entity: &str,
    id: Uuid,
    code: &str,
    action: &str,
) -> (StatusCode, Value) {
    app.admin(
        Method::POST,
        &format!("/v1/admin/i18n/{entity}/{id}/locales/{code}/{action}"),
        None,
    )
    .await
}

async fn public(app: &TestApp, uri: &str) -> (StatusCode, Value) {
    app.request(Method::GET, uri, None, None).await
}

/// Fails with the JSON path of any string containing `needle`.
fn assert_absent(v: &Value, needle: &str, at: &str) {
    match v {
        Value::String(s) => assert!(!s.contains(needle), "`{needle}` found at {at}: {s}"),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .for_each(|(i, x)| assert_absent(x, needle, &format!("{at}[{i}]"))),
        Value::Object(o) => o
            .iter()
            .for_each(|(k, x)| assert_absent(x, needle, &format!("{at}.{k}"))),
        _ => {}
    }
}

// ---- Locales ----------------------------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn es_and_de_are_editable_strict_and_not_public(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let rows: Vec<(String, bool, bool, String, Option<String>, String)> = sqlx::query_as(
        "SELECT code, is_active, is_public, publish_mode, fallback_code, intl_locale FROM locales ORDER BY sort_order",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    let get = |c: &str| rows.iter().find(|r| r.0 == c).unwrap().clone();
    assert_eq!(
        get("fr"),
        (
            "fr".into(),
            true,
            true,
            "fallback".into(),
            None,
            "fr-FR".into()
        )
    );
    assert_eq!(get("en").4.as_deref(), Some("fr"));
    assert_eq!(
        get("es"),
        (
            "es".into(),
            true,
            false,
            "strict".into(),
            Some("en".into()),
            "es-ES".into()
        )
    );
    assert_eq!(
        get("de"),
        (
            "de".into(),
            true,
            false,
            "strict".into(),
            Some("en".into()),
            "de-DE".into()
        )
    );
    // The default locale can't be made strict or private.
    assert!(
        sqlx::query("UPDATE locales SET publish_mode = 'strict' WHERE is_default")
            .execute(&db)
            .await
            .is_err()
    );
    // GET /locales lists public languages only.
    let (st, body) = public(&app, "/v1/locales").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let codes: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["fr", "en", "ar"]);
    make_public(&db, "es", true).await;
    let (_, body) = public(&app, "/v1/locales").await;
    let es = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["code"] == "es")
        .cloned()
        .unwrap();
    assert_eq!(es["native_name"], "Español");
    assert_eq!(es["intl_locale"], "es-ES");
}

// ---- Products: completeness and publication ----------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn a_product_is_published_in_a_strict_locale_only_when_complete_and_live_in_fr(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = stay(
        &app,
        json!({ "fr": fr(), "es": { "name": "Jaima", "slug": "jaima" } }),
    )
    .await;

    // Not live in fr yet: refused whatever the translation.
    let (st, body) = locale_action(&app, "product", id, "es", "publish").await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "not_published_by_default", "{body}");

    go_live(&db, id).await;
    let es = status_of(&app, "product", id, "es").await;
    assert_eq!(es["complete"], false);
    let paths = missing_paths(&es);
    assert!(
        paths.contains(&"translations.es.short_description".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"translations.es.highlights".to_string()),
        "a list filled in fr is required: {paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p.contains("subtitle")),
        "empty in fr: not required: {paths:?}"
    );
    assert!(
        es["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["path"] == "translations.es.seo_title")
    );

    let (st, body) = locale_action(&app, "product", id, "es", "publish").await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "translation_incomplete");
    let refused: Vec<&str> = body["error"]["details"]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap())
        .collect();
    assert!(
        refused.contains(&"translations.es.short_description"),
        "{body}"
    );

    // Fallback locales have no per-locale publication.
    let (st, body) = locale_action(&app, "product", id, "en", "publish").await;
    assert_eq!(
        (st, body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_strict_locale"))
    );

    let (st, body) = save_translations(&app, id, json!({ "fr": fr(), "es": es_full() }), "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(status_of(&app, "product", id, "es").await["complete"], true);
    let (st, body) = locale_action(&app, "product", id, "es", "publish").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let es = status_of(&app, "product", id, "es").await;
    assert_eq!(
        (es["published"].as_bool(), es["source_changed"].as_bool()),
        (Some(true), Some(false))
    );
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_logs WHERE action = 'product.locale_published' AND entity_id = $1")
        .bind(id.to_string())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(audit, 1);

    // Per-locale unpublish; publishing again; unpublishing fr takes everything down.
    let (st, _) = locale_action(&app, "product", id, "es", "unpublish").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        status_of(&app, "product", id, "es").await["published"],
        false
    );
    let (st, _) = locale_action(&app, "product", id, "es", "publish").await;
    assert_eq!(st, StatusCode::OK);
    sqlx::query("UPDATE products SET status = 'draft' WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        status_of(&app, "product", id, "es").await["published"],
        false
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn an_edit_breaking_a_published_translation_needs_unpublishing_it(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = stay(&app, json!({ "fr": fr(), "es": es_full() })).await;
    go_live(&db, id).await;
    let (st, body) = locale_action(&app, "product", id, "es", "publish").await;
    assert_eq!(st, StatusCode::OK, "{body}");

    // A new fr field (a description) makes es incomplete: refused, nothing saved.
    let mut with_desc = fr();
    with_desc["description"] = json!("<p>Une longue description</p>");
    let (st, body) =
        save_translations(&app, id, json!({ "fr": with_desc, "es": es_full() }), "").await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "translation_would_be_incomplete");
    assert_eq!(body["error"]["details"]["locales"][0]["locale"], "es");
    assert_eq!(
        body["error"]["details"]["locales"][0]["missing"][0]["path"],
        "translations.es.description"
    );
    let desc: Option<String> = sqlx::query_scalar(
        "SELECT description FROM product_translations WHERE product_id = $1 AND locale = 'fr'",
    )
    .bind(id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(desc.is_none(), "the refused save changed nothing");

    // Confirmed: saved, and es taken offline in the same transaction.
    let (st, body) = save_translations(
        &app,
        id,
        json!({ "fr": with_desc, "es": es_full() }),
        "?unpublish_locale=es",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let es = status_of(&app, "product", id, "es").await;
    assert_eq!(
        (es["published"].as_bool(), es["complete"].as_bool()),
        (Some(false), Some(false))
    );
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_logs WHERE action = 'product.locale_unpublished' AND entity_id = $1")
        .bind(id.to_string())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(audit, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_fr_change_flags_the_strict_translation_until_reviewed(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = stay(&app, json!({ "fr": fr(), "es": es_full() })).await;
    go_live(&db, id).await;
    locale_action(&app, "product", id, "es", "publish").await;
    // Saving without a real change does not flag it.
    let (st, body) = save_translations(&app, id, json!({ "fr": fr(), "es": es_full() }), "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        status_of(&app, "product", id, "es").await["source_changed"],
        false
    );

    let mut changed = fr();
    changed["short_description"] = json!(format!("Nouveau bref {FR_MARK}"));
    let (st, body) = save_translations(
        &app,
        id,
        json!({ "fr": changed.clone(), "es": es_full() }),
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let es = status_of(&app, "product", id, "es").await;
    assert_eq!(
        (es["source_changed"].as_bool(), es["published"].as_bool()),
        (Some(true), Some(true)),
        "a warning only"
    );

    let (st, _) = locale_action(&app, "product", id, "es", "mark-reviewed").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        status_of(&app, "product", id, "es").await["source_changed"],
        false
    );

    // Saving a real change of the es text also clears it.
    let mut changed2 = changed.clone();
    changed2["short_description"] = json!(format!("Otro bref {FR_MARK}"));
    save_translations(
        &app,
        id,
        json!({ "fr": changed2.clone(), "es": es_full() }),
        "",
    )
    .await;
    assert_eq!(
        status_of(&app, "product", id, "es").await["source_changed"],
        true
    );
    let mut es_new = es_full();
    es_new["short_description"] = json!("Una jaima renovada");
    let (st, body) = save_translations(&app, id, json!({ "fr": changed2, "es": es_new }), "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        status_of(&app, "product", id, "es").await["source_changed"],
        false
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn itinerary_steps_and_faqs_are_required_in_the_strict_locale(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = stay(&app, json!({ "fr": fr(), "es": es_full() })).await;
    let step = Uuid::now_v7();
    sqlx::query("INSERT INTO itinerary_steps (id, product_id, day_number, sort_order) VALUES ($1, $2, 1, 0)")
        .bind(step)
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO itinerary_step_translations (itinerary_step_id, locale, title, description) VALUES ($1, 'fr', 'Arrivée', 'Thé')")
        .bind(step)
        .execute(&db)
        .await
        .unwrap();
    let paths = missing_paths(&status_of(&app, "product", id, "es").await);
    assert!(
        paths.contains(&"itinerary[0].es.title".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"itinerary[0].es.description".to_string()),
        "{paths:?}"
    );
    sqlx::query("INSERT INTO itinerary_step_translations (itinerary_step_id, locale, title) VALUES ($1, 'es', 'Llegada')")
        .bind(step)
        .execute(&db)
        .await
        .unwrap();
    let paths = missing_paths(&status_of(&app, "product", id, "es").await);
    assert_eq!(paths, ["itinerary[0].es.description"]);
}

// ---- Public API in a strict locale -------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn the_public_api_in_es_serves_published_translations_only_and_never_french(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    make_public(&db, "es", true).await;
    let live = stay(&app, json!({ "fr": fr(), "es": es_full() })).await;
    go_live(&db, live).await;
    let (st, body) = locale_action(&app, "product", live, "es", "publish").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // Complete in es but not published there; and one with no es row at all.
    let ready = stay(&app, json!({ "fr": tr("Tente prête", "tente-prete", "Bref"), "es": tr("Tienda lista", "tienda-lista", "Breve") })).await;
    go_live(&db, ready).await;
    let fr_only = stay(&app, json!({ "fr": tr("Tente fr", "tente-fr", "Bref fr") })).await;
    go_live(&db, fr_only).await;

    let (st, page) = public(&app, "/v1/catalog/products/jaima?locale=es").await;
    assert_eq!(st, StatusCode::OK, "{page}");
    assert_eq!(page["name"], "Jaima nómada", "{page}");
    assert_absent(&page, FR_MARK, "$");
    for uri in [
        "/v1/catalog/products/tienda-lista?locale=es",
        "/v1/catalog/products/tente-prete?locale=es",
        "/v1/catalog/products/tente-fr?locale=es",
    ] {
        let (st, body) = public(&app, uri).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    // The French slug finds the same product, served in Spanish.
    let (st, via_fr) = public(&app, "/v1/catalog/products/khaima?locale=es").await;
    assert_eq!(
        (st, via_fr["slug"].as_str()),
        (StatusCode::OK, Some("jaima"))
    );
    assert_absent(&via_fr, FR_MARK, "$");
    let (st, list) = public(&app, "/v1/catalog/products?locale=es").await;
    assert_eq!(st, StatusCode::OK, "{list}");
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    assert_eq!(names, ["Jaima nómada"], "{list}");
    assert_absent(&list, FR_MARK, "$");

    // en keeps the field-by-field fallback to fr (regression).
    let (st, en) = public(&app, "/v1/catalog/products/tente-fr?locale=en").await;
    assert_eq!(st, StatusCode::OK, "{en}");
    assert_eq!(en["name"], "Tente fr");
    let (_, list) = public(&app, "/v1/catalog/products?locale=en").await;
    assert_eq!(list.as_array().unwrap().len(), 3, "{list}");

    // A language that is not public is never served: ?locale=de falls back to negotiation.
    sqlx::query("UPDATE product_translations SET published_at = now() WHERE product_id = $1 AND locale = 'es'")
        .bind(ready)
        .execute(&db)
        .await
        .unwrap();
    let (st, de) = public(&app, "/v1/catalog/products/khaima?locale=de").await;
    assert_eq!(st, StatusCode::OK, "{de}");
    assert_eq!(
        de["name"],
        format!("Khaïma {FR_MARK}"),
        "served in the default language"
    );
}

// ---- Pages -------------------------------------------------------------------------------------

fn rich(fr_body: &str, es_body: Option<&str>) -> Value {
    let mut content = json!({ "fr": { "body": format!("<p>{fr_body} {FR_MARK}</p>") } });
    if let Some(t) = es_body {
        content["es"] = json!({ "body": format!("<p>{t}</p>") });
    }
    json!({ "id": Uuid::now_v7(), "type": "rich_text", "settings": { "max_width": "normal" }, "content": content })
}

async fn save_blocks(app: &TestApp, page: Uuid, blocks: Value) {
    let (_, tree) = app
        .admin(
            Method::GET,
            &format!("/v1/admin/pages/{page}/builder"),
            None,
        )
        .await;
    let (st, _, body) = app
        .send(
            Method::PUT,
            &format!("/v1/admin/pages/{page}/builder"),
            Some(json!({ "blocks": blocks })),
            &[
                ("authorization", format!("Bearer {}", app.admin_token)),
                ("if-match", format!("\"{}\"", tree["draft_version"])),
            ],
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

async fn publish_page(app: &TestApp, page: Uuid, locales: Value) -> (StatusCode, Value) {
    app.admin(
        Method::POST,
        &format!("/v1/admin/pages/{page}/publish"),
        Some(json!({ "locales": locales })),
    )
    .await
}

#[sqlx::test(migrations = "./migrations")]
async fn a_page_goes_live_in_es_with_its_sections_and_a_new_fr_section_must_be_hidden(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    make_public(&db, "es", true).await;
    let (st, body) = app
        .admin(
            Method::POST,
            "/v1/admin/pages",
            Some(json!({ "page_type": "page", "translations": {
                "fr": { "title": "À propos", "slug": "a-propos" },
                "es": { "title": "Sobre nosotros", "slug": "sobre-nosotros" } } })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let page: Uuid = body["id"].as_str().unwrap().parse().unwrap();
    let first = rich("Notre histoire", None);
    save_blocks(&app, page, json!([first.clone()])).await;

    // es is missing the section's text.
    let (st, body) = publish_page(&app, page, json!(["es"])).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "translation_incomplete");
    assert!(
        body["error"]["details"]["locales"][0]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["path"]
                .as_str()
                .unwrap()
                .starts_with("/blocks/0/content/es")),
        "{body}"
    );
    // Published in fr only: es answers 404.
    let (st, body) = publish_page(&app, page, json!([])).await;
    assert!(st.is_success(), "{body}");
    let (st, _) = public(&app, "/v1/pages/by-slug/sobre-nosotros?locale=es").await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let mut first_es = first.clone();
    first_es["content"]["es"] = json!({ "body": "<p>Nuestra historia</p>" });
    save_blocks(&app, page, json!([first_es.clone()])).await;
    let (st, body) = publish_page(&app, page, json!(["es"])).await;
    assert!(st.is_success(), "{body}");
    let (st, live) = public(&app, "/v1/pages/by-slug/sobre-nosotros?locale=es").await;
    assert_eq!(st, StatusCode::OK, "{live}");
    assert_absent(&live, FR_MARK, "$");
    assert_eq!(status_of(&app, "page", page, "es").await["published"], true);
    // Published together: not "fr modifié" (the application and database clocks may differ).
    assert_eq!(
        status_of(&app, "page", page, "es").await["source_changed"],
        false
    );
    // The French title changes afterwards: flagged, still live.
    sqlx::query("UPDATE page_translations SET title = 'À propos de nous' WHERE page_id = $1 AND locale = 'fr'")
        .bind(page)
        .execute(&db)
        .await
        .unwrap();
    let es = status_of(&app, "page", page, "es").await;
    assert_eq!(
        (es["source_changed"].as_bool(), es["published"].as_bool()),
        (Some(true), Some(true))
    );

    // A new fr section: the next publish keeps es only if the section is hidden in es.
    let second = rich("Nouveauté", None);
    save_blocks(&app, page, json!([first_es.clone(), second.clone()])).await;
    let (st, body) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/pages/{page}/publish"),
            Some(json!({})),
        )
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["details"]["locales"][0]["was_live"], true,
        "{body}"
    );
    let mut hidden = second.clone();
    hidden["hidden_locales"] = json!(["es"]);
    save_blocks(&app, page, json!([first_es, hidden])).await;
    let (st, body) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/pages/{page}/publish"),
            Some(json!({})),
        )
        .await;
    assert!(st.is_success(), "{body}");
    let (st, live) = public(&app, "/v1/pages/by-slug/sobre-nosotros?locale=es").await;
    assert_eq!(st, StatusCode::OK);
    assert_absent(&live, FR_MARK, "$");
    assert_eq!(live["sections"].as_array().unwrap().len(), 1, "{live}");

    // Per-locale unpublish of a page.
    let (st, _) = locale_action(&app, "page", page, "es", "unpublish").await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = public(&app, "/v1/pages/by-slug/sobre-nosotros?locale=es").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

// ---- Registry and sitemaps ---------------------------------------------------------------------

async fn text(app: &TestApp, uri: &str) -> (StatusCode, String) {
    use tower::ServiceExt;
    let res = app
        .router
        .clone()
        .oneshot(
            axum::http::Request::get(uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let st = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (st, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn drop_sitemaps(app: &TestApp) {
    let (st, body) = app
        .admin(Method::POST, "/v1/admin/seo/sitemap/rebuild", None)
        .await;
    assert!(st.is_success(), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn sitemaps_list_strict_versions_once_published_and_public(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    make_public(&db, "es", true).await;
    let id = stay(
        &app,
        json!({ "fr": fr(), "es": es_full(), "de": tr("Nomadenzelt", "nomadenzelt", "Ein Zelt") }),
    )
    .await;
    go_live(&db, id).await;
    drop_sitemaps(&app).await;

    // Not published in es: no es URL, no es alternate.
    let (_, fr_xml) = text(&app, "/v1/seo/sitemaps/fr/accommodations.xml").await;
    assert!(
        fr_xml.contains("/khaima</loc>") || fr_xml.contains("khaima</loc>"),
        "{fr_xml}"
    );
    assert!(!fr_xml.contains("hreflang=\"es\""), "{fr_xml}");
    let (st, _) = text(&app, "/v1/seo/sitemaps/es/accommodations.xml").await;
    assert_eq!(st, StatusCode::NOT_FOUND, "empty files are not served");

    locale_action(&app, "product", id, "es", "publish").await;
    locale_action(&app, "product", id, "de", "publish").await;
    drop_sitemaps(&app).await;
    let (st, es_xml) = text(&app, "/v1/seo/sitemaps/es/accommodations.xml").await;
    assert_eq!(st, StatusCode::OK, "{es_xml}");
    assert!(
        es_xml.contains("/es/") && es_xml.contains("jaima</loc>"),
        "{es_xml}"
    );
    assert!(
        es_xml.contains("hreflang=\"es\"") && es_xml.contains("hreflang=\"x-default\""),
        "{es_xml}"
    );
    assert!(
        !es_xml.contains("hreflang=\"de\""),
        "de is not public: {es_xml}"
    );
    let (_, index) = text(&app, "/v1/seo/sitemap.xml").await;
    assert!(
        index.contains("/sitemaps/es/accommodations.xml") && !index.contains("/sitemaps/de/"),
        "{index}"
    );
    let (st, _) = text(&app, "/v1/seo/sitemaps/de/accommodations.xml").await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Launching de adds it everywhere; withdrawing removes it.
    make_public(&db, "de", true).await;
    drop_sitemaps(&app).await;
    let (st, de_xml) = text(&app, "/v1/seo/sitemaps/de/accommodations.xml").await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        de_xml.contains("nomadenzelt</loc>") && de_xml.contains("hreflang=\"es\""),
        "{de_xml}"
    );
    make_public(&db, "de", false).await;
    drop_sitemaps(&app).await;
    let (_, index) = text(&app, "/v1/seo/sitemap.xml").await;
    assert!(!index.contains("/sitemaps/de/"), "{index}");

    // Unpublishing es leaves an inactive redirect from its URL to the fr one.
    locale_action(&app, "product", id, "es", "unpublish").await;
    let redirects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM redirects WHERE from_path LIKE '/es/%jaima' AND NOT is_active AND locale = 'es'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(redirects, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_new_fr_itinerary_step_needs_its_strict_translation_or_unpublishing(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let (st, p) = app
        .admin(
            Method::POST,
            &format!("{API}/activities"),
            Some(json!({
                "translations": { "fr": tr("Balade", "balade", "Bref"), "es": tr("Paseo", "paseo", "Breve") },
                "details": { "location_type": "off_site", "scheduling_mode": "on_request", "duration_minutes": 60,
                             "min_participants": 1, "max_participants": 8, "guide_languages": ["fr", "de"] },
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{p}");
    let id: Uuid = p["id"].as_str().unwrap().parse().unwrap();
    go_live(&db, id).await;
    let (st, body) = locale_action(&app, "product", id, "es", "publish").await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let both =
        json!([{ "translations": { "fr": { "title": "Départ" }, "es": { "title": "Salida" } } }]);
    let (st, body) = app
        .admin(
            Method::PUT,
            &format!("{API}/activities/{id}/itinerary"),
            Some(both.clone()),
        )
        .await;
    assert!(st.is_success(), "{body}");
    let fr_only = json!([
        { "translations": { "fr": { "title": "Départ" }, "es": { "title": "Salida" } } },
        { "translations": { "fr": { "title": "Retour" } } }
    ]);
    let (st, body) = app
        .admin(
            Method::PUT,
            &format!("{API}/activities/{id}/itinerary"),
            Some(fr_only.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["details"]["locales"][0]["missing"][0]["path"],
        "itinerary[1].es.title"
    );
    let (st, body) = app
        .admin(
            Method::PUT,
            &format!("{API}/activities/{id}/itinerary?unpublish_locale=es"),
            Some(fr_only),
        )
        .await;
    assert!(st.is_success(), "{body}");
    assert_eq!(
        status_of(&app, "product", id, "es").await["published"],
        false
    );
}

// ---- Admin › Langues ---------------------------------------------------------------------------

async fn editor_token(db: &PgPool) -> String {
    let id = crate::common::create_user(
        db,
        &format!("editor-{}@test.ma", Uuid::now_v7()),
        "x",
        true,
        Some("editor"),
    )
    .await;
    mouzoun_api::auth::jwt::issue(crate::common::JWT_SECRET, id, true, 60).unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn locale_settings_keep_the_default_safe_and_need_locales_manage(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let (st, body) = app.admin(Method::GET, "/v1/admin/locales", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let codes: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["fr", "en", "ar", "es", "de"]);

    let patch = |code: &'static str, body: Value| {
        let app = &app;
        async move {
            app.admin(
                Method::PATCH,
                &format!("/v1/admin/locales/{code}"),
                Some(body),
            )
            .await
        }
    };
    let (st, body) = patch("fr", json!({ "publish_mode": "strict" })).await;
    assert_eq!(
        (st, body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("default_locale"))
    );
    let (st, body) = patch("en", json!({ "is_active": false })).await;
    assert_eq!(body["error"]["code"], "locale_in_use", "{st} {body}");
    // es → en → fr; en → es would loop.
    let (st, body) = patch("en", json!({ "fallback_code": "es" })).await;
    assert_eq!(body["error"]["code"], "invalid_fallback", "{st} {body}");
    let (st, body) = patch(
        "de",
        json!({ "intl_locale": "de-AT", "sort_order": 9, "fallback_code": "fr" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let de = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["code"] == "de")
        .unwrap()
        .clone();
    assert_eq!(
        (de["intl_locale"].as_str(), de["fallback_code"].as_str()),
        (Some("de-AT"), Some("fr"))
    );

    // Editors read the list but cannot change it.
    let editor = editor_token(&db).await;
    let (st, _) = app
        .request(Method::GET, "/v1/admin/locales", None, Some(&editor))
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = app
        .request(
            Method::PATCH,
            "/v1/admin/locales/de",
            Some(json!({ "sort_order": 1 })),
            Some(&editor),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = app
        .request(
            Method::POST,
            "/v1/admin/locales/es/launch",
            None,
            Some(&editor),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

async fn blocking(app: &TestApp, code: &str) -> Vec<String> {
    let (st, body) = app
        .admin(
            Method::GET,
            &format!("/v1/admin/locales/{code}/launch-checklist"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    body["data"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["blocking"] == true && c["ok"] == false)
        .map(|c| c["key"].as_str().unwrap().to_string())
        .collect()
}

/// Makes every blocking item of `code` pass: emails copied from fr, a home page live in `code`,
/// a rate plan named in `code`.
async fn complete_for_launch(app: &TestApp, db: &PgPool, code: &str) {
    sqlx::query(
        "INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
         SELECT email_template_id, $1, '[seed] ' || subject, body_html, body_text FROM email_template_translations
         WHERE locale = 'fr' ON CONFLICT DO NOTHING",
    )
    .bind(code)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE settings SET value = value || jsonb_build_object($1::text, value->>'fr')
         WHERE value_type = 'localized_text' AND btrim(COALESCE(value->>'fr', '')) <> '' AND btrim(COALESCE(value->>$1, '')) = ''",
    )
    .bind(code)
    .execute(db)
    .await
    .unwrap();
    for table in [
        "rate_plan",
        "cancellation_policy",
        "season",
        "tax",
        "amenity",
        "tag",
    ] {
        let fk = format!("{table}_id");
        let sql = format!(
            "INSERT INTO {table}_translations ({fk}, locale, name) SELECT {fk}, $1, name || ' ({code})'
             FROM {table}_translations WHERE locale = 'fr' ON CONFLICT DO NOTHING"
        );
        sqlx::query(&sql).bind(code).execute(db).await.unwrap();
    }
    let (st, body) = app
        .admin(
            Method::POST,
            "/v1/admin/pages",
            Some(json!({ "page_type": "home", "translations": {
                "fr": { "title": "Accueil", "slug": "accueil" }, code: { "title": "Inicio", "slug": "inicio" } } })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let page = body["id"].as_str().unwrap().to_string();
    let (st, body) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/pages/{page}/publish"),
            Some(json!({ "locales": [code] })),
        )
        .await;
    assert!(st.is_success(), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_language_launches_only_once_its_checklist_passes_and_can_be_withdrawn(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    // One customer email without its Spanish version (0040 seeds them all).
    sqlx::query(
        "DELETE FROM email_template_translations WHERE locale = 'es'
           AND email_template_id = (SELECT id FROM email_templates WHERE code = 'review_request')",
    )
    .execute(&db)
    .await
    .unwrap();
    let missing = blocking(&app, "es").await;
    assert!(
        missing.contains(&"emails".to_string()) && missing.contains(&"home".to_string()),
        "{missing:?}"
    );
    for code in ["es", "de"] {
        assert!(
            !blocking(&app, code).await.contains(&"settings".to_string()),
            "0041 fills the site texts in {code}"
        );
    }
    let (st, body) = app
        .admin(Method::POST, "/v1/admin/locales/es/launch", None)
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "launch_blocked");
    let public: bool = sqlx::query_scalar("SELECT is_public FROM locales WHERE code = 'es'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!public, "nothing changed");

    complete_for_launch(&app, &db, "es").await;
    assert_eq!(blocking(&app, "es").await, Vec::<String>::new());
    let (st, body) = app
        .admin(Method::POST, "/v1/admin/locales/es/launch", None)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, locales) = public_get(&app, "/v1/locales").await;
    assert!(
        locales["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["code"] == "es"),
        "{locales}"
    );
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_logs WHERE action = 'locale.launched' AND entity_id = 'es'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audit, 1);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE event_type = 'locales.changed'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(events >= 1);

    // Withdrawn: off the public list, listed as withdrawn (its URLs redirect), nothing deleted.
    let (st, body) = app
        .admin(Method::POST, "/v1/admin/locales/es/withdraw", None)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, locales) = public_get(&app, "/v1/locales").await;
    assert!(
        !locales["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["code"] == "es")
    );
    assert_eq!(locales["withdrawn"], json!(["es"]));
    let es_pages: i64 =
        sqlx::query_scalar("SELECT count(*) FROM page_translations WHERE locale = 'es'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(es_pages, 1);
    // The default language is always public.
    let (st, body) = app
        .admin(Method::POST, "/v1/admin/locales/fr/withdraw", None)
        .await;
    assert_eq!(body["error"]["code"], "default_locale", "{st}");
}

async fn public_get(app: &TestApp, uri: &str) -> (StatusCode, Value) {
    app.request(Method::GET, uri, None, None).await
}

async fn with_preview(app: &TestApp, uri: &str, token: &str) -> (StatusCode, Value) {
    let (st, _, body) = app
        .send(
            Method::GET,
            uri,
            None,
            &[("x-locale-preview", token.to_string())],
        )
        .await;
    (st, body)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_preview_link_opens_its_language_until_it_expires_or_is_revoked(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = stay(
        &app,
        json!({ "fr": fr(), "de": tr("Nomadenzelt", "nomadenzelt", "Ein Zelt") }),
    )
    .await;
    go_live(&db, id).await;
    let (st, body) = locale_action(&app, "product", id, "de", "publish").await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let (st, link) = app
        .admin(
            Method::POST,
            "/v1/admin/locales/de/preview-links",
            Some(json!({ "label": "Relecture Anna", "days": 3 })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{link}");
    let token = link["token"].as_str().unwrap().to_string();
    let (st, check) = public_get(&app, &format!("/v1/locales/preview/{token}")).await;
    assert_eq!((st, check["locale"].as_str()), (StatusCode::OK, Some("de")));

    // Without the token, de is not served (the default language answers); with it, it is.
    let (_, plain) = public_get(&app, "/v1/catalog/products/nomadenzelt?locale=de").await;
    assert_eq!(plain["name"], format!("Khaïma {FR_MARK}"));
    let (st, seen) = with_preview(&app, "/v1/catalog/products/nomadenzelt?locale=de", &token).await;
    assert_eq!(
        (st, seen["name"].as_str()),
        (StatusCode::OK, Some("Nomadenzelt")),
        "{seen}"
    );
    assert_absent(&seen, FR_MARK, "$");
    // A token opens its own language only.
    let (_, es) = with_preview(&app, "/v1/catalog/products/khaima?locale=es", &token).await;
    assert_eq!(es["name"], format!("Khaïma {FR_MARK}"));

    let (_, links) = app
        .admin(Method::GET, "/v1/admin/locales/de/preview-links", None)
        .await;
    assert_eq!(links["data"][0]["label"], "Relecture Anna");
    assert_eq!(links["data"][0]["active"], true);
    assert!(
        links["data"][0].get("token").is_none(),
        "the token is shown once"
    );

    // Expired, then revoked: refused.
    sqlx::query("UPDATE locale_preview_links SET expires_at = now() - interval '1 minute'")
        .execute(&db)
        .await
        .unwrap();
    let (st, _) = public_get(&app, &format!("/v1/locales/preview/{token}")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    sqlx::query("UPDATE locale_preview_links SET expires_at = now() + interval '1 day'")
        .execute(&db)
        .await
        .unwrap();
    let link_id = link["id"].as_str().unwrap();
    let (st, _, _) = app
        .send(
            Method::DELETE,
            &format!("/v1/admin/locales/de/preview-links/{link_id}"),
            None,
            &[("authorization", format!("Bearer {}", app.admin_token))],
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = public_get(&app, &format!("/v1/locales/preview/{token}")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (_, after) = with_preview(&app, "/v1/catalog/products/nomadenzelt?locale=de", &token).await;
    assert_eq!(after["name"], format!("Khaïma {FR_MARK}"));
}

// ---- Admin › Traductions -----------------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn the_translations_screen_matches_completeness_and_publishes_complete_ones(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let done = stay(&app, json!({ "fr": fr(), "es": es_full() })).await;
    let ready = stay(&app, json!({ "fr": tr("Tente prête", "tente-prete", "Bref"), "es": tr("Tienda lista", "tienda-lista", "Breve") })).await;
    let half = stay(&app, json!({ "fr": tr("Tente à moitié", "moitie", "Bref"), "es": { "name": "Medio", "slug": "medio" } })).await;
    let draft = stay(&app, json!({ "fr": tr("Brouillon", "brouillon", "Bref") })).await;
    for id in [done, ready, half] {
        go_live(&db, id).await;
    }
    locale_action(&app, "product", done, "es", "publish").await;

    let (st, s) = app
        .admin(Method::GET, "/v1/admin/translations/summary", None)
        .await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let es = &s["data"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["group"] == "accommodation")
        .unwrap()["locales"]["es"];
    assert_eq!(
        (
            es["published"].as_u64(),
            es["complete"].as_u64(),
            es["total"].as_u64(),
            es["drafts"].as_u64()
        ),
        (Some(1), Some(2), Some(3), Some(1)),
        "{es}"
    );

    let (_, list) = app
        .admin(
            Method::GET,
            "/v1/admin/translations/missing?locale=es&type=accommodation&live=true",
            None,
        )
        .await;
    let states: BTreeMap<String, String> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["name"].as_str().unwrap().to_string(),
                r["state"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        states,
        BTreeMap::from([
            ("Tente prête".into(), "complete_unpublished".into()),
            ("Tente à moitié".into(), "incomplete".into()),
            // Published, but a highlight is the French one word for word: listed as a warning.
            (format!("Khaïma {FR_MARK}"), "identical".into()),
        ])
    );
    let half_row = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "Tente à moitié")
        .unwrap();
    assert!(
        half_row["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["path"] == "translations.es.short_description")
    );
    // The same answer as the editor's status (one rule).
    assert_eq!(
        status_of(&app, "product", half, "es").await["missing"],
        half_row["missing"]
    );

    let csv = {
        use tower::ServiceExt;
        let res = app
            .router
            .clone()
            .oneshot(
                axum::http::Request::get("/v1/admin/translations/missing?locale=es")
                    .header("authorization", format!("Bearer {}", app.admin_token))
                    .header("accept", "text/csv")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(
            res.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/csv")
        );
        String::from_utf8(
            axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    assert!(
        csv.contains("Tente prête") && csv.starts_with("type,nom,langue"),
        "{csv}"
    );

    let (st, out) = app
        .admin(
            Method::POST,
            "/v1/admin/translations/publish-complete",
            Some(json!({ "locale": "es", "type": "accommodation" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["published"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(
        status_of(&app, "product", ready, "es").await["published"],
        true
    );
    assert_eq!(
        status_of(&app, "product", half, "es").await["published"],
        false
    );
    let _ = draft;
}

// ---- Admin › E-mails ---------------------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn the_email_editor_has_a_tab_per_language_and_validates_variables(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    // As before migration 0040: no Spanish or German booking confirmation.
    sqlx::query(
        "DELETE FROM email_template_translations WHERE locale IN ('es', 'de')
           AND email_template_id = (SELECT id FROM email_templates WHERE code = 'booking_confirmation')",
    )
    .execute(&db)
    .await
    .unwrap();
    let (st, list) = app.admin(Method::GET, "/v1/admin/emails", None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    let conf = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["code"] == "booking_confirmation")
        .unwrap()
        .clone();
    assert_eq!(conf["locales"]["fr"], true);
    assert_eq!(conf["locales"]["es"], false);
    assert_eq!(conf["staff"], false);

    let (_, detail) = app
        .admin(Method::GET, "/v1/admin/emails/booking_confirmation", None)
        .await;
    assert_eq!(detail["translations"]["es"]["complete"], false);
    assert_eq!(
        detail["translations"]["es"]["sent_in"], "en",
        "es falls back to en"
    );
    let fr = detail["translations"]["fr"].clone();

    // An unknown variable is refused; the French layout with a Spanish subject is accepted.
    let (st, body) = app
        .admin(
            Method::PUT,
            "/v1/admin/emails/booking_confirmation/translations/es",
            Some(json!({ "subject": "Hola {{ nope }}", "body_html": "<p>{{ nope }}</p>" })),
        )
        .await;
    assert_eq!(
        (st, body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_template")),
        "{body}"
    );
    let (st, body) = app
        .admin(
            Method::PUT,
            "/v1/admin/emails/booking_confirmation/translations/es",
            Some(json!({ "subject": "Tu estancia está confirmada", "body_html": fr["body_html"], "body_text": fr["body_text"] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["translations"]["es"]["complete"], true);

    let (st, preview) = app
        .admin(
            Method::GET,
            "/v1/admin/emails/booking_confirmation/translations/es/preview",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(preview["locale_used"], "es");
    assert!(
        preview["subject"]
            .as_str()
            .unwrap()
            .starts_with("Tu estancia")
    );
    let (_, preview) = app
        .admin(
            Method::GET,
            "/v1/admin/emails/booking_confirmation/translations/de/preview",
            None,
        )
        .await;
    assert_eq!(preview["locale_used"], "en");

    // The launch checklist no longer lists the translated template.
    let (_, checklist) = app
        .admin(Method::GET, "/v1/admin/locales/es/launch-checklist", None)
        .await;
    let emails = checklist["data"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "emails")
        .unwrap()
        .clone();
    assert!(
        !emails["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "booking_confirmation"),
        "{emails}"
    );

    // Editors without content rights cannot change templates.
    let id =
        crate::common::create_user(&db, "reception@test.ma", "x", true, Some("reception")).await;
    let token = mouzoun_api::auth::jwt::issue(crate::common::JWT_SECRET, id, true, 60).unwrap();
    let (st, _) = app
        .request(
            Method::PUT,
            "/v1/admin/emails/booking_confirmation/translations/es",
            Some(json!({ "subject": "x", "body_html": "<p>x</p>" })),
            Some(&token),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

/// A strict language (German) is not published while the photos the product shows have no
/// German alt text: the media alt texts are part of `completeness()`.
#[sqlx::test(migrations = "./migrations")]
async fn a_strict_locale_needs_the_alt_text_of_the_cover(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let de = tr("Nomadenzelt", "nomadenzelt", "Ein Zelt in den Dünen");
    let id = stay(&app, json!({ "fr": fr(), "de": de })).await;
    let cover = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media_assets (id, bucket, object_key, original_filename, mime_type, kind, size_bytes)
         VALUES ($1, 'test-bucket', 'media/2026/12/c/v1/original.jpg', 'c.jpg', 'image/jpeg', 'image', 10)",
    )
    .bind(cover)
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO media_asset_translations (media_asset_id, locale, alt_text) VALUES ($1, 'fr', 'Une khaïma')")
        .bind(cover)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE products SET cover_media_id = $2 WHERE id = $1")
        .bind(id)
        .bind(cover)
        .execute(&db)
        .await
        .unwrap();
    go_live(&db, id).await;

    let status = status_of(&app, "product", id, "de").await;
    assert_eq!(status["complete"], false);
    let alt = format!("media.{cover}.de.alt_text");
    assert!(missing_paths(&status).contains(&alt), "{status}");
    let (st, body) = locale_action(&app, "product", id, "de", "publish").await;
    assert_eq!(
        (st, body["error"]["code"].as_str()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("translation_incomplete")
        )
    );

    sqlx::query("INSERT INTO media_asset_translations (media_asset_id, locale, alt_text) VALUES ($1, 'de', 'Ein Nomadenzelt')")
        .bind(cover)
        .execute(&db)
        .await
        .unwrap();
    assert!(!missing_paths(&status_of(&app, "product", id, "de").await).contains(&alt));
}
