//! The Médiathèque's API: browsing (filters, keyset pages), folders, tags, editing a file,
//! bulk actions, the settings that hold a file, and "Remplacer le fichier" keeping the current
//! name until the new version is processed.

use axum::http::{Method, StatusCode};
use mouzoun_api::modules::media::{process::tools::Tools, runner::MediaWorker};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::TestApp;

/// A ready image row (no objects needed for these tests).
async fn image(db: &PgPool, name: &str, w: i32, h: i32, size: i64, alt_fr: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media_assets (id, bucket, object_key, original_filename, mime_type, kind, size_bytes, width, height,
                                   status, search_text)
         VALUES ($1, 'test-bucket', $2, $3, 'image/jpeg', 'image', $4, $5, $6, 'ready', media_search_text($3))",
    )
    .bind(id)
    .bind(format!("media/2026/12/{id}/v1/original.jpg"))
    .bind(name)
    .bind(size)
    .bind(w)
    .bind(h)
    .execute(db)
    .await
    .unwrap();
    if let Some(alt) = alt_fr {
        sqlx::query("INSERT INTO media_asset_translations (media_asset_id, locale, alt_text) VALUES ($1, 'fr', $2)")
            .bind(id)
            .bind(alt)
            .execute(db)
            .await
            .unwrap();
    }
    id
}

async fn browse(app: &TestApp, query: &str) -> Value {
    let (st, page) = app
        .admin(
            Method::GET,
            &format!("/v1/admin/media/browse?{query}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{page}");
    page
}

fn names(page: &Value) -> Vec<String> {
    page["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["original_filename"].as_str().unwrap().to_string())
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn browsing_filters_and_pages_with_a_cursor(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let dune = image(
        &db,
        "dune.jpg",
        4000,
        2000,
        12 * 1024 * 1024,
        Some("Une dune"),
    )
    .await;
    image(&db, "palmier.jpg", 1000, 1500, 1000, None).await;
    image(&db, "puits.jpg", 1200, 1200, 2000, Some("Le puits")).await;
    for i in 0..5 {
        image(&db, &format!("photo-{i}.jpg"), 800, 600, 100, Some("x")).await;
    }

    // Keyset pages: no file twice, none missing.
    let first = browse(&app, "limit=3").await;
    assert_eq!(first["total"], 8);
    let mut seen = names(&first);
    let mut cursor = first["next_cursor"].as_str().map(str::to_string);
    while let Some(c) = cursor {
        let page = browse(&app, &format!("limit=3&cursor={c}")).await;
        seen.extend(names(&page));
        cursor = page["next_cursor"].as_str().map(str::to_string);
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 8);
    // Sorted by name, then by size.
    assert_eq!(
        names(&browse(&app, "sort=name&limit=2").await),
        ["dune.jpg", "palmier.jpg"]
    );
    let by_name = browse(&app, "sort=name&limit=2").await;
    let next = by_name["next_cursor"].as_str().unwrap();
    assert_eq!(
        names(&browse(&app, &format!("sort=name&limit=2&cursor={next}")).await),
        ["photo-0.jpg", "photo-1.jpg"]
    );
    assert_eq!(
        names(&browse(&app, "sort=size&limit=1").await),
        ["dune.jpg"]
    );

    // Filters.
    assert_eq!(
        names(&browse(&app, "orientation=portrait").await),
        ["palmier.jpg"]
    );
    assert_eq!(
        names(&browse(&app, "orientation=square").await),
        ["puits.jpg"]
    );
    assert_eq!(
        names(&browse(&app, "missing_alt=fr").await),
        ["palmier.jpg"]
    );
    assert_eq!(names(&browse(&app, "heavy=true").await), ["dune.jpg"]);
    assert_eq!(names(&browse(&app, "q=DUNES").await).len(), 0);
    assert_eq!(names(&browse(&app, "q=dune").await), ["dune.jpg"]);
    assert_eq!(browse(&app, &format!("exclude={dune}")).await["total"], 7);
    sqlx::query("UPDATE media_assets SET license_expires_at = current_date + 10 WHERE id = $1")
        .bind(dune)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(names(&browse(&app, "licence=expiring").await), ["dune.jpg"]);
    assert_eq!(browse(&app, "licence=expired").await["total"], 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn folders_nest_four_deep_and_are_deleted_only_when_empty(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let create = |name: &str, parent: Option<String>| {
        let body = json!({ "name": name, "parent_id": parent });
        let app = &app;
        async move {
            app.admin(Method::POST, "/v1/admin/media/folders", Some(body))
                .await
        }
    };
    let (st, a) = create("Ferme 2027", None).await;
    assert_eq!(st, StatusCode::CREATED, "{a}");
    let a = a["id"].as_str().unwrap().to_string();
    let (_, b) = create("Récolte", Some(a.clone())).await;
    let b = b["id"].as_str().unwrap().to_string();
    let (_, c) = create("Octobre", Some(b.clone())).await;
    let c = c["id"].as_str().unwrap().to_string();
    let (st, d) = create("Semaine 1", Some(c.clone())).await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, res) = create("Trop profond", Some(d["id"].as_str().unwrap().to_string())).await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_deep"))
    );
    let (st, res) = create("Récolte", Some(a.clone())).await;
    assert_eq!(res["error"]["code"], "name_taken", "{st}");
    // A folder cannot go inside its own sub-folder.
    let (st, res) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/media/folders/{a}"),
            Some(json!({ "parent_id": c })),
        )
        .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("cycle"))
    );

    // Not empty: refused; "Déplacer le contenu vers…" then delete; never a file deleted.
    let photo = image(&db, "recolte.jpg", 800, 600, 10, None).await;
    sqlx::query("UPDATE media_assets SET folder_id = $2::uuid WHERE id = $1")
        .bind(photo)
        .bind(&b)
        .execute(&db)
        .await
        .unwrap();
    let (st, res) = app
        .admin(
            Method::DELETE,
            &format!("/v1/admin/media/folders/{b}"),
            None,
        )
        .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("folder_not_empty"))
    );
    let (st, moved) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/media/folders/{b}/move-contents"),
            Some(json!({ "target_id": a })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{moved}");
    assert_eq!(
        (moved["files"].as_i64(), moved["folders"].as_i64()),
        (Some(1), Some(1))
    );
    let (st, _) = app
        .admin(
            Method::DELETE,
            &format!("/v1/admin/media/folders/{b}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let folder: Option<Uuid> =
        sqlx::query_scalar("SELECT folder_id FROM media_assets WHERE id = $1")
            .bind(photo)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(folder.map(|f| f.to_string()), Some(a.clone()));
    let (_, tree) = app
        .admin(Method::GET, "/v1/admin/media/folders", None)
        .await;
    let octobre = tree["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "Octobre")
        .unwrap()
        .clone();
    assert_eq!(octobre["parent_id"], a);
    assert_eq!(octobre["depth"], 2);
    assert!(
        tree["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "Hébergements"),
        "seeded folders"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_file_is_edited_with_optimistic_locking_and_the_focal_crops_are_queued(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = image(&db, "dattes.jpg", 1600, 1067, 10, None).await;
    let (st, detail) = app
        .admin(Method::GET, &format!("/v1/admin/media/{id}/detail"), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{detail}");
    let (_, tag) = app
        .admin(
            Method::POST,
            "/v1/admin/media/tags",
            Some(json!({ "name": "Coucher de soleil" })),
        )
        .await;
    assert_eq!(tag["code"], "coucher-de-soleil");
    let (st, saved) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/media/{id}"),
            Some(json!({
                "updated_at": detail["updated_at"],
                "translations": { "fr": { "alt_text": "Dattes Medjool séchées", "title": "Dattes" },
                                  "ar": { "alt_text": "تمر مجهول" } },
                "tag_ids": [tag["id"]],
                "credit": "Amina, Mouzoun",
                "license": "owned",
                "focal": [0.3, 0.6],
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["translations"]["fr"]["alt_text"],
        "Dattes Medjool séchées"
    );
    assert_eq!(saved["tags"][0]["name"], "Coucher de soleil");
    assert_eq!(saved["focal"], json!([0.3, 0.6]));
    let focal_jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM media_jobs WHERE media_id = $1 AND kind = 'focal'",
    )
    .bind(id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(focal_jobs, 1, "only the focal crops are made again");
    // Searchable by its new texts and its tag.
    assert_eq!(names(&browse(&app, "q=medjool").await), ["dattes.jpg"]);
    assert_eq!(names(&browse(&app, "q=coucher").await), ["dattes.jpg"]);
    assert_eq!(
        names(&browse(&app, &format!("tag={}", tag["id"].as_str().unwrap())).await),
        ["dattes.jpg"]
    );

    // The old version of the form is refused.
    let (st, res) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/media/{id}"),
            Some(json!({ "updated_at": detail["updated_at"], "credit": "x" })),
        )
        .await;
    assert_eq!(
        (st, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("stale"))
    );
    // Over 250 characters of alt text: a French message.
    let (st, res) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/media/{id}"),
            Some(json!({ "updated_at": saved["updated_at"], "translations": { "fr": { "alt_text": "a".repeat(251) } } })),
        )
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        res["error"]["message"]
            .as_str()
            .unwrap()
            .contains("250 caractères")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn bulk_actions_move_tag_and_licence(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let a = image(&db, "a.jpg", 10, 10, 1, None).await;
    let b = image(&db, "b.jpg", 10, 10, 1, None).await;
    let folder: Uuid = sqlx::query_scalar(
        "SELECT id FROM media_folders WHERE name = 'Ferme' AND parent_id IS NULL",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    let (_, tag) = app
        .admin(
            Method::POST,
            "/v1/admin/media/tags",
            Some(json!({ "name": "Récolte" })),
        )
        .await;
    for body in [
        json!({ "ids": [a, b], "action": "move", "folder_id": folder }),
        json!({ "ids": [a, b], "action": "tag_add", "tag_ids": [tag["id"]] }),
        json!({ "ids": [b], "action": "tag_remove", "tag_ids": [tag["id"]] }),
        json!({ "ids": [a], "action": "licence", "license": "stock", "credit": "Banque", "license_expires_at": "2027-06-30" }),
    ] {
        let (st, res) = app
            .admin(Method::POST, "/v1/admin/media/bulk", Some(body))
            .await;
        assert_eq!(st, StatusCode::OK, "{res}");
    }
    assert_eq!(browse(&app, &format!("folder={folder}")).await["total"], 2);
    assert_eq!(
        names(&browse(&app, &format!("tag={}", tag["id"].as_str().unwrap())).await),
        ["a.jpg"]
    );
    let (license, credit): (String, String) =
        sqlx::query_as("SELECT license, credit FROM media_assets WHERE id = $1")
            .bind(a)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((license.as_str(), credit.as_str()), ("stock", "Banque"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_share_image_and_email_logo_are_chosen_with_the_editors_checks(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let logo = image(&db, "logo.png", 600, 200, 10, Some("Mouzoun")).await;
    let processing = image(&db, "nouveau.jpg", 1200, 630, 10, None).await;
    sqlx::query("UPDATE media_assets SET status = 'processing' WHERE id = $1")
        .bind(processing)
        .execute(&db)
        .await
        .unwrap();
    let (st, res) = app
        .admin(
            Method::PUT,
            "/v1/admin/settings/media",
            Some(json!({ "seo.default_og_media_id": processing })),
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
            .starts_with("Image de partage par défaut : ")
    );
    let (st, res) = app
        .admin(
            Method::PUT,
            "/v1/admin/settings/media",
            Some(json!({ "email.logo_media_id": logo })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["values"]["email.logo_media_id"], logo.to_string());
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM media_usages WHERE media_id = $1 AND entity_type = 'setting'",
    )
    .bind(logo)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(used, 1);
    let (st, res) = app
        .admin(
            Method::PUT,
            "/v1/admin/settings/media",
            Some(json!({ "email.logo_media_id": null })),
        )
        .await;
    assert_eq!(
        (st, res["values"]["email.logo_media_id"].clone()),
        (StatusCode::OK, Value::Null)
    );
    let (st, _) = app
        .admin(
            Method::PUT,
            "/v1/admin/settings/media",
            Some(json!({ "site.name": logo })),
        )
        .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "only the media settings"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_replaced_file_keeps_its_name_until_the_new_version_is_ready(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = image(&db, "ancienne-dune.jpg", 800, 400, 10, Some("La dune")).await;
    sqlx::query("UPDATE media_assets SET checksum_sha256 = repeat('a', 64) WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    // A file the worker refuses (a PNG header only): the name and checksum never change.
    let (st, res) = crate::media::upload_to(
        &app,
        &format!("/v1/admin/media/{id}/file"),
        "illisible.png",
        "image/png",
        &crate::common::png_bytes(64),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    let row = |db: PgPool| async move {
        sqlx::query_as::<_, (String, String, Option<String>, i32)>(
            "SELECT original_filename, checksum_sha256, pending_filename, version FROM media_assets WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap()
    };
    let (name, checksum, pending, _) = row(db.clone()).await;
    assert_eq!(
        (name.as_str(), pending.as_deref()),
        ("ancienne-dune.jpg", Some("illisible.png"))
    );
    assert_eq!(checksum, "a".repeat(64));
    let worker = MediaWorker::new(
        db.clone(),
        app.state.media.buckets().clone(),
        Tools::default(),
    );
    assert!(worker.run_next().await.unwrap());
    let (name, checksum, pending, version) = row(db.clone()).await;
    assert_eq!(
        (name.as_str(), pending, version),
        ("ancienne-dune.jpg", None, 1)
    );
    assert_eq!(checksum, "a".repeat(64));
    let (_, detail) = app
        .admin(Method::GET, &format!("/v1/admin/media/{id}/detail"), None)
        .await;
    assert!(
        detail["item"]["processing_error"]
            .as_str()
            .unwrap()
            .starts_with("Le remplacement a échoué")
    );

    // A real JPEG: the new name only once it is processed.
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&image::RgbImage::from_pixel(
            800,
            400,
            image::Rgb([200, 120, 40]),
        ))
        .unwrap();
    let (st, _) = crate::media::upload_to(
        &app,
        &format!("/v1/admin/media/{id}/file"),
        "nouvelle-dune.jpg",
        "image/jpeg",
        &jpeg,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(row(db.clone()).await.0, "ancienne-dune.jpg");
    assert_eq!(
        names(&browse(&app, "q=nouvelle").await).len(),
        0,
        "not searchable by the new name yet"
    );
    assert!(worker.run_next().await.unwrap());
    let (name, checksum, pending, version) = row(db.clone()).await;
    assert_eq!(
        (name.as_str(), pending, version),
        ("nouvelle-dune.jpg", None, 2)
    );
    assert_ne!(checksum, "a".repeat(64));
    assert_eq!(
        names(&browse(&app, "q=nouvelle").await),
        ["nouvelle-dune.jpg"]
    );
}

/// Performance check (`cargo test --test it media_library::perf -- --ignored --nocapture`):
/// 3,000 files with texts, tags and some uses; the library list and search must answer under
/// 150 ms at p95 and the picker's first page (Récents) under 500 ms. Prints `EXPLAIN ANALYZE`.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "performance measurement, run on demand"]
async fn perf_three_thousand_files(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    sqlx::query(
        "INSERT INTO media_assets (bucket, object_key, original_filename, mime_type, kind, size_bytes, width, height,
                                   status, created_at, search_text, folder_id)
         SELECT 'test-bucket', 'media/2026/12/' || g || '/v1/original.jpg',
                (ARRAY['dune','palmier','dromadaire','puits','tente','oasis'])[1 + g % 6] || '-' || g || '.jpg',
                'image/jpeg', 'image', 100000 + g * 37, 1600 + g % 900, 1000 + g % 700, 'ready',
                now() - make_interval(mins => g),
                media_search_text((ARRAY['dune','palmier','dromadaire','puits','tente','oasis'])[1 + g % 6] || '-' || g),
                (SELECT id FROM media_folders WHERE parent_id IS NULL ORDER BY sort_order OFFSET g % 10 LIMIT 1)
         FROM generate_series(1, 3000) g",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO media_asset_translations (media_asset_id, locale, alt_text)
         SELECT id, 'fr', 'Photo du camp ' || original_filename FROM media_assets WHERE random() < 0.7",
    )
    .execute(&db)
    .await
    .unwrap();
    // Some uses: products' covers and a gallery.
    sqlx::query(
        "UPDATE products p SET cover_media_id = m.id
         FROM (SELECT id, row_number() OVER () AS n FROM media_assets LIMIT 50) m,
              (SELECT id, row_number() OVER () AS n FROM products) q
         WHERE q.id = p.id AND q.n = m.n",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("ANALYZE").execute(&db).await.unwrap();

    let mut report = Vec::new();
    for (label, query, budget_ms) in [
        ("library (recent, 60)", "limit=60", 150),
        ("search \"dune\"", "q=dune&limit=60", 150),
        ("alt missing (fr)", "missing_alt=fr&limit=60", 150),
        ("unused", "unused=true&limit=60", 150),
        ("sort by uses", "sort=used&limit=60", 150),
        (
            "picker: Récents, images",
            "kind=image&sort=recent&limit=60",
            500,
        ),
    ] {
        let mut times = Vec::new();
        for _ in 0..20 {
            let started = std::time::Instant::now();
            let (st, _) = app
                .admin(
                    Method::GET,
                    &format!("/v1/admin/media/browse?{query}"),
                    None,
                )
                .await;
            assert_eq!(st, StatusCode::OK);
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let p95 = times[(times.len() * 95 / 100).min(times.len() - 1)];
        report.push(format!(
            "{label:<28} p50 {:>6.1} ms   p95 {p95:>6.1} ms   (budget {budget_ms} ms)",
            times[times.len() / 2]
        ));
        assert!(p95 < f64::from(budget_ms), "{label}: p95 {p95:.1} ms");
    }
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN (ANALYZE, BUFFERS) SELECT m.id, uc.n FROM media_assets m
         CROSS JOIN LATERAL (SELECT count(DISTINCT (x.entity_type, x.entity_id, x.field)) AS n
                             FROM media_usages x WHERE x.media_id = m.id) uc
         WHERE m.deleted_at IS NULL AND m.origin = 'library' AND m.visibility = 'public'
           AND m.search_text LIKE '%' || media_search_text('dune') || '%'
         ORDER BY m.created_at DESC, m.id DESC LIMIT 61",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    println!(
        "\n{}\n\nEXPLAIN ANALYZE (search + usage counts):\n{}",
        report.join("\n"),
        plan.join("\n")
    );
}
