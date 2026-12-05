//! Usage tracking (`media_usages`), safe delete, the trash, "Remplacer partout" and
//! "Remplacer le fichier" (back/docs/media/README.md).

use axum::http::{Method, StatusCode};
use mouzoun_api::{
    infra::storage::{Buckets, ObjectStorage},
    modules::media::{lifecycle, process::tools::Tools, runner::MediaWorker},
    services::audit::Actor,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::{JWT_SECRET, TestApp, create_user};

const CATALOG: &str = "/v1/admin/catalog";

/// A ready library image (versioned keys and spec-2 variants), with objects in the bucket.
async fn ready_image(app: &TestApp, name: &str, alt_fr: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    let base = format!("media/2026/12/{id}/v1");
    let variants = json!({
        "spec": 2,
        "webp": { "960": { "key": format!("{base}/w960.webp"), "w": 960, "h": 640, "bytes": 10 } },
        "avif": { "960": { "key": format!("{base}/w960.avif"), "w": 960, "h": 640, "bytes": 10 } },
        "square": { "key": format!("{base}/square.webp"), "w": 400, "h": 400, "bytes": 10 },
    });
    sqlx::query(
        "INSERT INTO media_assets (id, bucket, object_key, original_filename, mime_type, kind, size_bytes, width, height,
                                   variants, variants_spec, created_at, status)
         VALUES ($1, 'test-bucket', $2, $3, 'image/jpeg', 'image', 10, 960, 640, $4, 2,
                 '2026-12-05T10:00:00Z', 'ready')",
    )
    .bind(id)
    .bind(format!("{base}/original.jpg"))
    .bind(name)
    .bind(&variants)
    .execute(&app.db)
    .await
    .unwrap();
    for key in [
        format!("{base}/original.jpg"),
        format!("{base}/w960.webp"),
        format!("{base}/w960.avif"),
        format!("{base}/square.webp"),
    ] {
        app.storage
            .put(
                &key,
                bytes::Bytes::from_static(b"x"),
                &mouzoun_api::infra::storage::PutOptions::new(
                    "image/webp",
                    mouzoun_api::infra::storage::ObjectAcl::PublicRead,
                    "public",
                ),
            )
            .await
            .unwrap();
    }
    if let Some(alt) = alt_fr {
        sqlx::query("INSERT INTO media_asset_translations (media_asset_id, locale, alt_text) VALUES ($1, 'fr', $2)")
            .bind(id)
            .bind(alt)
            .execute(&app.db)
            .await
            .unwrap();
    }
    id
}

async fn stay(app: &TestApp, slug: &str) -> Value {
    let (st, p) = app
        .admin(
            Method::POST,
            &format!("{CATALOG}/stays"),
            Some(json!({
                "booking_mode": "instant",
                "translations": { "fr": { "name": "Khaïma nomade", "slug": slug, "short_description": "Une tente" } },
                "details": { "accommodation_kind": "nomad_tent", "inventory_mode": "unit", "max_guests": 4,
                             "standard_occupancy": 2, "bed_configuration": [{ "type": "double", "count": 1 }],
                             "min_nights": 1, "max_nights": 14 },
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{p}");
    p
}

async fn save_stay(app: &TestApp, p: &Value, changes: Value) -> (StatusCode, Value) {
    let mut body = json!({
        "updated_at": p["updated_at"], "booking_mode": p["booking_mode"], "translations": p["translations"],
        "details": p["details"], "cover_media_id": p["cover_media_id"], "gallery_media_ids": p["gallery_media_ids"],
        "category_ids": p["category_ids"],
    });
    if let (Some(b), Value::Object(c)) = (body.as_object_mut(), changes) {
        b.extend(c);
    }
    app.admin(
        Method::PATCH,
        &format!("{CATALOG}/stays/{}", p["id"].as_str().unwrap()),
        Some(body),
    )
    .await
}

/// A page with one builder section (`image` field) pointing at `media`, its reference row, and a
/// published revision whose snapshot lists it; plus a superseded revision that must never change.
async fn page_with_section(db: &PgPool, media: Uuid) -> (Uuid, Uuid) {
    let page = Uuid::now_v7();
    let block = Uuid::now_v7();
    sqlx::query("INSERT INTO pages (id, page_type, status) VALUES ($1, 'page', 'published')")
        .bind(page)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO page_translations (page_id, locale, title, slug) VALUES ($1, 'fr', 'Le camp', 'le-camp')")
        .bind(page)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO content_blocks (id, page_id, block_type, settings, appearance)
         VALUES ($1, $2, 'image_text', $3, $4)",
    )
    .bind(block)
    .bind(page)
    .bind(json!({ "media_id": media }))
    .bind(json!({ "background_media_id": media }))
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_block_refs (block_id, ref_type, ref_id) VALUES ($1, 'media', $2)",
    )
    .bind(block)
    .bind(media)
    .execute(db)
    .await
    .unwrap();
    for (n, status) in [(1, "superseded"), (2, "published")] {
        sqlx::query(
            "INSERT INTO page_revisions (page_id, revision_number, status, snapshot, published_at)
             VALUES ($1, $2, $3, $4, now())",
        )
        .bind(page)
        .bind(n)
        .bind(status)
        .bind(json!({ "refs": [{ "ref_type": "media", "ref_id": media }], "blocks": [{ "settings": { "media_id": media } }] }))
        .execute(db)
        .await
        .unwrap();
    }
    (page, block)
}

async fn usages(app: &TestApp, id: Uuid) -> Vec<Value> {
    let (st, list) = app
        .admin(Method::GET, &format!("/v1/admin/media/{id}/usages"), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{list}");
    list.as_array().unwrap().clone()
}

/// `FROM <table>` or `JOIN <table>` as a whole word in the view's SQL.
fn reads(view: &str, table: &str) -> bool {
    ["FROM ", "JOIN "].iter().any(|kw| {
        let needle = format!("{kw}{table}");
        view.match_indices(&needle).any(|(i, _)| {
            view[i + needle.len()..]
                .chars()
                .next()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        })
    })
}

/// Every foreign key to `media_assets` must be in the `media_usages` view: a new media column
/// without its line there breaks the build.
#[sqlx::test(migrations = "./migrations")]
async fn every_media_foreign_key_is_tracked_by_media_usages(db: PgPool) {
    let fks: Vec<(String, String)> = sqlx::query_as(
        "SELECT tc.table_name::text, kcu.column_name::text
         FROM information_schema.table_constraints tc
         JOIN information_schema.key_column_usage kcu
              ON kcu.constraint_name = tc.constraint_name AND kcu.table_schema = tc.table_schema
         JOIN information_schema.constraint_column_usage ccu
              ON ccu.constraint_name = tc.constraint_name AND ccu.table_schema = tc.table_schema
         WHERE tc.constraint_type = 'FOREIGN KEY' AND ccu.table_name = 'media_assets' AND tc.table_schema = 'public'
         ORDER BY 1, 2",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert!(fks.len() >= 19, "{fks:?}");
    let view: String = sqlx::query_scalar("SELECT pg_get_viewdef('media_usages'::regclass, true)")
        .fetch_one(&db)
        .await
        .unwrap();
    // The asset's own data, not uses.
    let own = [
        "media_asset_translations",
        "media_tags",
        "media_jobs",
        "media_references",
    ];
    let missing: Vec<String> = fks
        .iter()
        .filter(|(table, _)| !own.contains(&table.as_str()))
        .filter(|(table, column)| !reads(&view, table) || !view.contains(column.as_str()))
        .map(|(t, c)| format!("{t}.{c}"))
        .collect();
    assert!(
        missing.is_empty(),
        "add these media columns to the media_usages view (migration): {missing:?}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_used_file_is_refused_with_every_kind_of_use_listed(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let cover = ready_image(&app, "dune.jpg", Some("Une dune")).await;
    let gallery = ready_image(&app, "puits.jpg", Some("Le puits")).await;
    let setting = ready_image(&app, "partage.jpg", Some("Le camp")).await;
    let section = ready_image(&app, "section.jpg", Some("Les tentes")).await;
    let html = ready_image(&app, "html.jpg", Some("Le ciel")).await;
    let free = ready_image(&app, "libre.jpg", None).await;

    let p = stay(&app, "khaima").await;
    let (st, p) = save_stay(
        &app,
        &p,
        json!({ "cover_media_id": cover, "gallery_media_ids": [gallery] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    sqlx::query(
        "UPDATE settings SET value = to_jsonb($1::text) WHERE key = 'seo.default_og_media_id'",
    )
    .bind(setting.to_string())
    .execute(&db)
    .await
    .unwrap();
    let (page, block) = page_with_section(&db, section).await;
    let mut conn = db.acquire().await.unwrap();
    mouzoun_api::modules::pages::repo::write_html_media_refs(
        &mut conn,
        block,
        &format!(r#"<img src="https://cdn.test/media/2026/12/{html}/v1/w960.webp">"#),
    )
    .await
    .unwrap();
    drop(conn);

    let cases = [
        (cover, "product", "Hébergement", "Image de couverture"),
        (gallery, "product", "Hébergement", "Galerie"),
        (setting, "setting", "Paramètre", "Valeur"),
        (section, "page_section", "Section de page", "Section"),
        (html, "page_section", "Section de page", "Code HTML"),
    ];
    for (id, entity_type, type_label, field_label) in cases {
        let (st, body) = app
            .admin(Method::DELETE, &format!("/v1/admin/media/{id}"), None)
            .await;
        assert_eq!(
            (st, body["error"]["code"].as_str()),
            (StatusCode::CONFLICT, Some("media_in_use")),
            "{body}"
        );
        let list = body["error"]["details"]["usages"].as_array().unwrap();
        let usage = list
            .iter()
            .find(|u| u["entity_type"] == entity_type && u["field_label"] == field_label)
            .unwrap_or_else(|| panic!("{entity_type} {field_label}: {body}"));
        assert_eq!(usage["type_label"], type_label);
    }
    // The stay's use links to its editor, the section's to the builder.
    let listed = usages(&app, cover).await;
    assert_eq!(listed[0]["name"], "Khaïma nomade");
    assert_eq!(
        listed[0]["admin_url"],
        format!("/admin/catalog/stays/{}", p["id"].as_str().unwrap())
    );
    let listed = usages(&app, section).await;
    assert!(
        listed
            .iter()
            .any(|u| u["entity_type"] == "page" && u["field"] == "published")
    );
    assert!(listed.iter().any(|u| {
        u["admin_url"]
            .as_str()
            .is_some_and(|l| l == format!("/admin/pages/{page}/builder?block={block}"))
    }));

    // Unused files go to the trash; the list filters agree.
    let (st, _) = app
        .admin(Method::DELETE, &format!("/v1/admin/media/{free}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, unused) = app
        .admin(Method::GET, "/v1/admin/media?unused=true", None)
        .await;
    assert_eq!(unused["total"], 0, "{unused}");
    let (_, products) = app
        .admin(Method::GET, "/v1/admin/media?used_in=product", None)
        .await;
    assert_eq!(products["total"], 2);
    let (_, all) = app.admin(Method::GET, "/v1/admin/media", None).await;
    let counted = all["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == cover.to_string())
        .unwrap()["usage_count"]
        .as_i64();
    assert_eq!(counted, Some(1));

    // Bulk: used files are skipped and named.
    let (st, bulk) = app
        .admin(
            Method::POST,
            "/v1/admin/media/bulk/trash",
            Some(json!({ "ids": [cover, gallery] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bulk["trashed"], json!([]));
    assert_eq!(bulk["skipped"].as_array().unwrap().len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn replace_everywhere_swaps_every_reference_in_one_transaction(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let old = ready_image(&app, "ancienne.jpg", Some("Ancienne")).await;
    let new = ready_image(&app, "nouvelle.jpg", Some("Nouvelle")).await;
    let first = ready_image(&app, "premiere.jpg", Some("Première")).await;
    let p = stay(&app, "khaima").await;
    let (st, p) = save_stay(
        &app,
        &p,
        json!({ "cover_media_id": old, "gallery_media_ids": [first, old] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let product: Uuid = p["id"].as_str().unwrap().parse().unwrap();
    sqlx::query(
        "UPDATE settings SET value = to_jsonb($1::text) WHERE key = 'seo.default_og_media_id'",
    )
    .bind(old.to_string())
    .execute(&db)
    .await
    .unwrap();
    let (page, block) = page_with_section(&db, old).await;

    // A failure anywhere rolls everything back.
    sqlx::query(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE UPDATE ON settings FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .execute(&db)
    .await
    .unwrap();
    let (st, _) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/media/{old}/replace-everywhere"),
            Some(json!({ "replacement_id": new })),
        )
        .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    let cover: Uuid = sqlx::query_scalar("SELECT cover_media_id FROM products WHERE id = $1")
        .bind(product)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(cover, old, "rolled back");
    sqlx::query("DROP TRIGGER refuse ON settings")
        .execute(&db)
        .await
        .unwrap();

    // A video cannot replace a photo.
    sqlx::query("UPDATE media_assets SET kind = 'video' WHERE id = $1")
        .bind(first)
        .execute(&db)
        .await
        .unwrap();
    let (st, res) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/media/{old}/replace-everywhere"),
            Some(json!({ "replacement_id": first })),
        )
        .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_media"))
    );
    assert!(
        res["error"]["message"]
            .as_str()
            .unwrap()
            .contains("attend une image"),
        "{res}"
    );
    sqlx::query("UPDATE media_assets SET kind = 'image' WHERE id = $1")
        .bind(first)
        .execute(&db)
        .await
        .unwrap();

    let (st, report) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/media/{old}/replace-everywhere"),
            Some(json!({ "replacement_id": new })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{report}");
    assert_eq!(report["trashed"], true);
    assert!(report["replaced"].as_array().unwrap().len() >= 4);

    let cover: Uuid = sqlx::query_scalar("SELECT cover_media_id FROM products WHERE id = $1")
        .bind(product)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(cover, new);
    let gallery: Vec<Uuid> = sqlx::query_scalar(
        "SELECT gi.media_id FROM gallery_items gi JOIN products p ON p.gallery_id = gi.gallery_id
         WHERE p.id = $1 ORDER BY gi.sort_order",
    )
    .bind(product)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(gallery, vec![first, new], "same position");
    let setting: String = sqlx::query_scalar(
        "SELECT value #>> '{}' FROM settings WHERE key = 'seo.default_og_media_id'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(setting, new.to_string());
    let (settings, appearance): (Value, Value) =
        sqlx::query_as("SELECT settings, appearance FROM content_blocks WHERE id = $1")
            .bind(block)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(settings["media_id"], new.to_string());
    assert_eq!(appearance["background_media_id"], new.to_string());
    let refs: Vec<Uuid> =
        sqlx::query_scalar("SELECT ref_id FROM content_block_refs WHERE block_id = $1")
            .bind(block)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(refs, vec![new]);
    let snapshots: Vec<(String, String)> = sqlx::query_as(
        "SELECT status, snapshot::text FROM page_revisions WHERE page_id = $1 ORDER BY revision_number",
    )
    .bind(page)
    .fetch_all(&db)
    .await
    .unwrap();
    assert!(
        snapshots[0].1.contains(&old.to_string()),
        "history untouched"
    );
    assert!(
        snapshots[1].1.contains(&new.to_string()) && !snapshots[1].1.contains(&old.to_string())
    );

    // The old file is in the trash, with one audit row listing what was replaced.
    let trashed: bool =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM media_assets WHERE id = $1")
            .bind(old)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(trashed);
    let audit: Value = sqlx::query_scalar(
        "SELECT changes FROM audit_logs WHERE action = 'media.replaced_everywhere' AND entity_id = $1",
    )
    .bind(old.to_string())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audit["replacement"], new.to_string());
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE event_type IN ('product.updated', 'page.updated', 'settings.updated')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(events >= 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn trash_restore_and_purge(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = ready_image(&app, "a-supprimer.jpg", None).await;
    let objects = app.storage.len();
    assert_eq!(objects, 4);
    let (st, _) = app
        .admin(Method::DELETE, &format!("/v1/admin/media/{id}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, trash) = app
        .admin(Method::GET, "/v1/admin/media?trash=true", None)
        .await;
    assert_eq!(trash["total"], 1);
    let (_, library) = app.admin(Method::GET, "/v1/admin/media", None).await;
    assert_eq!(library["total"], 0);

    let (st, restored) = app
        .admin(Method::POST, &format!("/v1/admin/media/{id}/restore"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restored["deleted_at"], Value::Null);
    let (st, res) = app
        .admin(Method::DELETE, &format!("/v1/admin/media/{id}/purge"), None)
        .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("not_in_trash"))
    );

    // Used again while in the trash (a page saved meanwhile): purge refused.
    app.admin(Method::DELETE, &format!("/v1/admin/media/{id}"), None)
        .await;
    page_with_section(&db, id).await;
    let (st, res) = app
        .admin(Method::DELETE, &format!("/v1/admin/media/{id}/purge"), None)
        .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("media_in_use"))
    );
    sqlx::query("DELETE FROM pages").execute(&db).await.unwrap();

    let (st, _) = app
        .admin(Method::DELETE, &format!("/v1/admin/media/{id}/purge"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(app.storage.is_empty(), "every object of every version");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM media_assets WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    let purged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_logs WHERE action = 'media.purged' AND entity_id = $1",
    )
    .bind(id.to_string())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(purged, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_daily_purge_removes_old_trash_once(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let old = ready_image(&app, "vieux.jpg", None).await;
    let recent = ready_image(&app, "recent.jpg", None).await;
    sqlx::query("UPDATE media_assets SET deleted_at = now() - interval '31 days' WHERE id = $1")
        .bind(old)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE media_assets SET deleted_at = now() - interval '2 days' WHERE id = $1")
        .bind(recent)
        .execute(&db)
        .await
        .unwrap();
    let buckets: &Buckets = app.state.media.buckets();
    assert_eq!(lifecycle::purge_expired(&db, buckets).await.unwrap(), 1);
    assert_eq!(
        lifecycle::purge_expired(&db, buckets).await.unwrap(),
        0,
        "idempotent"
    );
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM media_assets")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(left, vec![recent]);
    // A missing object is not an error.
    let gone = ready_image(&app, "objets-perdus.jpg", None).await;
    for key in app
        .storage
        .keys_with_prefix(&format!("media/2026/12/{gone}"))
    {
        app.storage.delete(&key).await.unwrap();
    }
    sqlx::query("UPDATE media_assets SET deleted_at = now() - interval '40 days' WHERE id = $1")
        .bind(gone)
        .execute(&db)
        .await
        .unwrap();
    assert!(
        lifecycle::purge(&db, buckets, gone, &Actor::system())
            .await
            .unwrap()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn saves_refuse_trashed_failed_and_wrong_kind_files_in_french(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let p = stay(&app, "khaima").await;
    let photo = ready_image(&app, "photo.jpg", Some("Une photo")).await;
    for (sql, expected) in [
        (
            "UPDATE media_assets SET deleted_at = now() WHERE id = $1",
            "dans la corbeille",
        ),
        (
            "UPDATE media_assets SET deleted_at = NULL, status = 'failed' WHERE id = $1",
            "n'a pas pu être traité",
        ),
        (
            "UPDATE media_assets SET status = 'processing' WHERE id = $1",
            "en cours de traitement",
        ),
        (
            "UPDATE media_assets SET status = 'ready', visibility = 'private' WHERE id = $1",
            "privé",
        ),
        (
            "UPDATE media_assets SET visibility = 'public', kind = 'video' WHERE id = $1",
            "attend une image",
        ),
    ] {
        sqlx::query(sql).bind(photo).execute(&db).await.unwrap();
        let (st, res) = save_stay(&app, &p, json!({ "cover_media_id": photo })).await;
        assert_eq!(
            (st, res["error"]["code"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_media")),
            "{sql}: {res}"
        );
        let message = res["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with("Image de couverture : ") && message.contains(expected),
            "{message}"
        );
    }
    // A photo in the video field.
    sqlx::query("UPDATE media_assets SET kind = 'image' WHERE id = $1")
        .bind(photo)
        .execute(&db)
        .await
        .unwrap();
    let (st, res) = save_stay(&app, &p, json!({ "video_media_id": photo })).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        res["error"]["message"]
            .as_str()
            .unwrap()
            .contains("attend une vidéo")
    );
    let (st, res) = save_stay(&app, &p, json!({ "cover_media_id": photo })).await;
    assert_eq!(st, StatusCode::OK, "{res}");
}

#[sqlx::test(migrations = "./migrations")]
async fn replacing_the_file_keeps_its_uses_and_texts_and_changes_its_urls(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = ready_image(&app, "ancienne.jpg", Some("Les dunes")).await;
    let p = stay(&app, "khaima").await;
    let (st, _) = save_stay(&app, &p, json!({ "cover_media_id": id })).await;
    assert_eq!(st, StatusCode::OK);
    let before = mouzoun_api::modules::media::resolve::resolve(
        &db,
        &app.state.cache,
        &app.state.media.storage(),
        &[id],
        "fr",
    )
    .await
    .unwrap()
    .remove(&id)
    .unwrap();

    // A real JPEG, wider than the old one (3:2 → 2:1): the focal point goes back to the centre.
    sqlx::query("UPDATE media_assets SET focal_x = 0.2, focal_y = 0.3 WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&image::RgbImage::from_pixel(
            800,
            400,
            image::Rgb([200, 120, 40]),
        ))
        .unwrap();
    let (st, res) = crate::media::upload_to(
        &app,
        &format!("/v1/admin/media/{id}/file"),
        "nouvelle.jpg",
        "image/jpeg",
        &jpeg,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    assert_eq!(res["replacing"], true);
    assert_eq!(res["status"], "ready", "the current version stays online");
    let worker = MediaWorker::new(
        db.clone(),
        app.state.media.buckets().clone(),
        Tools::default(),
    );
    assert!(worker.run_next().await.unwrap());

    let (version, focal_x, replaced_at, pending): (
        i32,
        Option<rust_decimal::Decimal>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<i32>,
    ) = sqlx::query_as(
        "SELECT version, focal_x, replaced_at, pending_version FROM media_assets WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((version, focal_x, pending), (2, None, None));
    assert!(replaced_at.is_some());
    // Same id: the stay still shows it, the alt text is kept, the URLs changed.
    let cover: Uuid = sqlx::query_scalar("SELECT cover_media_id FROM products WHERE id = $1::uuid")
        .bind(p["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(cover, id);
    app.state
        .cache
        .delete_prefix(&format!("media:{id}:"))
        .await
        .unwrap();
    let after = mouzoun_api::modules::media::resolve::resolve(
        &db,
        &app.state.cache,
        &app.state.media.storage(),
        &[id],
        "fr",
    )
    .await
    .unwrap()
    .remove(&id)
    .unwrap();
    assert_eq!(after.alt.as_deref(), Some("Les dunes"));
    assert!(
        after.url.contains("/v2/") && before.url.contains("/v1/"),
        "{} {}",
        before.url,
        after.url
    );
    let updated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE event_type = 'media.updated' AND aggregate_id = $1",
    )
    .bind(id.to_string())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(updated, 1, "caches of its uses are dropped");

    // The previous version stays a week, then goes.
    assert!(
        app.storage
            .contains(&format!("media/2026/12/{id}/v1/w960.webp"))
    );
    sqlx::query("UPDATE media_jobs SET run_after = now() WHERE kind = 'purge_version'")
        .execute(&db)
        .await
        .unwrap();
    assert!(worker.run_next().await.unwrap());
    assert!(
        !app.storage
            .contains(&format!("media/2026/12/{id}/v1/w960.webp"))
    );
    assert!(
        app.storage
            .keys_with_prefix(&format!("media/2026/12/{id}/v2/"))
            .len()
            > 3
    );

    // A video cannot replace a photo.
    let mut mp4 = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41".to_vec();
    mp4.resize(4096, 0);
    let (st, res) = crate::media::upload_to(
        &app,
        &format!("/v1/admin/media/{id}/file"),
        "clip.mp4",
        "video/mp4",
        &mp4,
    )
    .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("kind_mismatch"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn trash_and_replace_need_media_delete(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = ready_image(&app, "a.jpg", None).await;
    let other = ready_image(&app, "b.jpg", None).await;
    sqlx::query(
        "DELETE FROM role_permissions WHERE permission_code = 'media.delete'
           AND role_id = (SELECT id FROM roles WHERE code = 'editor')",
    )
    .execute(&db)
    .await
    .unwrap();
    let editor = create_user(&db, "editor@test.ma", "x", true, Some("editor")).await;
    let token = mouzoun_api::auth::jwt::issue(JWT_SECRET, editor, true, 60).unwrap();
    for (method, uri, body) in [
        (Method::DELETE, format!("/v1/admin/media/{id}"), None),
        (Method::POST, format!("/v1/admin/media/{id}/restore"), None),
        (Method::DELETE, format!("/v1/admin/media/{id}/purge"), None),
        (
            Method::POST,
            format!("/v1/admin/media/{id}/replace-everywhere"),
            Some(json!({ "replacement_id": other })),
        ),
        (
            Method::POST,
            "/v1/admin/media/bulk/trash".to_string(),
            Some(json!({ "ids": [id] })),
        ),
    ] {
        let (st, _) = app.request(method.clone(), &uri, body, Some(&token)).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let (st, _) = app
        .request(
            Method::GET,
            &format!("/v1/admin/media/{id}/usages"),
            None,
            Some(&token),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "media.read lists the uses");
}
