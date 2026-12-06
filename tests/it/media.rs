//! Media uploads end to end: multipart to the API → checked (real type, size, duplicates) →
//! temporary private object + job → the media worker cleans it and writes the variants → ready.
//! The buckets are in memory; the worker runs in the test. HEIC, video and PDF processing need
//! the worker image's tools (libheif, ffmpeg, poppler): skipped when they are missing, unless
//! `MEDIA_TOOLS_REQUIRED=1` (CI installs them).

use std::io::Cursor;

use crate::common::{JWT_SECRET, TestApp, create_user, png_bytes};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use image::{DynamicImage, RgbImage, RgbaImage, codecs::jpeg::JpegEncoder};
use mouzoun_api::{
    infra::storage::ObjectAcl,
    modules::media::{process::tools::Tools, runner::MediaWorker},
};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

const BOUNDARY: &str = "mouzoun-test-boundary";

/// A multipart POST of one file to `uri` as the admin.
pub async fn upload_to(
    app: &TestApp,
    uri: &str,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {}", app.admin_token))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// `POST /v1/admin/media` with `token`, like the browser's `FormData`.
async fn upload_as(
    app: &TestApp,
    token: &str,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
    fields: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());

    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/media")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn upload(
    app: &TestApp,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
    fields: &[(&str, &str)],
) -> (StatusCode, Value) {
    upload_as(app, &app.admin_token, filename, content_type, bytes, fields).await
}

/// Runs the media worker until the queue is empty; returns the number of jobs run.
pub(crate) async fn work(app: &TestApp) -> usize {
    let worker = MediaWorker::new(
        app.db.clone(),
        app.state.media.buckets().clone(),
        Tools::discover(),
    );
    let mut n = 0;
    while worker.run_next().await.unwrap() {
        n += 1;
    }
    n
}

async fn get(app: &TestApp, id: &str) -> Value {
    let (status, media) = app
        .admin(Method::GET, &format!("/v1/admin/media/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{media}");
    media
}

async fn row<T>(app: &TestApp, sql: &str, id: &str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn asset_rows(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM media_assets")
        .fetch_one(&app.db)
        .await
        .unwrap()
}

pub(crate) fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let img = RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x * 255 / width) as u8, (y * 255 / height) as u8, 120])
    });
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 80)
        .encode_image(&img)
        .unwrap();
    out
}

fn png_with_alpha(width: u32, height: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, _| {
        image::Rgba([40, 90, 160, if x < width / 2 { 255 } else { 0 }])
    }));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A tool of the worker image is present, or the test is skipped (unless CI requires them).
fn tool(found: bool, name: &str) -> bool {
    if !found {
        assert!(
            std::env::var("MEDIA_TOOLS_REQUIRED").is_err(),
            "{name} is required (MEDIA_TOOLS_REQUIRED) but missing"
        );
        eprintln!("skipped: {name} is not installed (it is in the media worker image)");
    }
    found
}

/// CI proof that the tool tests really ran: `MEDIA_TOOLS_REQUIRED=1` with a tool missing fails
/// here, so a green run means every tool-gated test executed.
#[test]
fn media_tools_are_present_when_required() {
    if std::env::var("MEDIA_TOOLS_REQUIRED").is_err() {
        return;
    }
    let tools = Tools::discover();
    assert!(
        tools.heif.is_some(),
        "libheif (heif-dec/heif-convert) is required"
    );
    assert!(
        tools.ffmpeg.is_some() && tools.ffprobe.is_some(),
        "ffmpeg/ffprobe are required"
    );
    assert!(
        tools.pdfinfo.is_some() && tools.pdftoppm.is_some(),
        "poppler (pdfinfo/pdftoppm) is required"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn an_uploaded_photo_is_processed_into_variants_once(db: PgPool) {
    let app = TestApp::new(db).await;
    let source = jpeg(1200, 800);
    let (status, media) = upload(&app, "Dunes de M'ssici.jpg", "image/jpeg", &source, &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{media}");
    assert_eq!(media["status"], "processing");
    assert_eq!(media["url"], "", "no URL before the worker wrote the file");
    let id = media["id"].as_str().unwrap().to_string();

    // Waiting for the worker: a private temporary object, never public.
    let tmp = format!("tmp/uploads/{id}/v1");
    let stored = app.storage.object(&tmp).expect("temporary upload");
    assert_eq!(stored.acl, Some(ObjectAcl::Private));
    let (status, list) = app
        .admin(
            Method::GET,
            &format!("/v1/admin/media/status?ids={id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["status"], "processing");

    assert_eq!(work(&app).await, 1);
    let media = get(&app, &id).await;
    assert_eq!(media["status"], "ready", "{media}");
    let key: String = row(
        &app,
        "SELECT object_key FROM media_assets WHERE id = $1::uuid",
        &id,
    )
    .await;
    assert!(
        key.starts_with("media/") && key.ends_with(&format!("/{id}/v1/original.jpg")),
        "{key}"
    );
    assert_eq!(media["url"], format!("https://cdn.test/{key}"));
    assert!(
        media["thumb_url"]
            .as_str()
            .unwrap()
            .ends_with("/v1/square.webp")
    );
    assert!(!app.storage.contains(&tmp), "temporary object removed");
    let original = app.storage.object(&key).unwrap();
    assert_eq!(original.acl, Some(ObjectAcl::PublicRead));
    assert_eq!(
        original.cache_control.as_deref(),
        Some("public, max-age=31536000, immutable")
    );

    // Facts and variants: 320, 640, 960 and 1200 (never upscaled) in AVIF and WebP, og, email,
    // square.
    let (width, height, blurhash, colour, spec, variants): (i32, i32, String, String, i32, Value) =
        sqlx::query_as(
            "SELECT width, height, blurhash, dominant_color, variants_spec, variants
             FROM media_assets WHERE id = $1::uuid",
        )
        .bind(&id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!((width, height, spec), (1200, 800, 2));
    assert!(!blurhash.is_empty() && colour.starts_with('#'));
    let widths: Vec<&String> = variants["avif"].as_object().unwrap().keys().collect();
    assert_eq!(widths, ["1200", "320", "640", "960"]);
    for file in ["og", "email", "square"] {
        let k = variants[file]["key"].as_str().unwrap();
        assert!(app.storage.contains(k), "{file}");
    }
    assert_eq!(variants["og"]["w"], 1200);
    assert_eq!(variants["og"]["h"], 630);
    let objects = app.storage.len();

    // Audited, announced, the job done; running it again changes nothing.
    let audited: i64 = row(
        &app,
        "SELECT count(*) FROM audit_logs WHERE entity_id = $1 AND action = 'media.processed'",
        &id,
    )
    .await;
    let ready: i64 = row(
        &app,
        "SELECT count(*) FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'media.ready'",
        &id,
    )
    .await;
    assert_eq!((audited, ready), (1, 1));
    sqlx::query("INSERT INTO media_jobs (media_id, kind, version) VALUES ($1::uuid, 'process', 1)")
        .bind(&id)
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(work(&app).await, 1);
    assert_eq!(app.storage.len(), objects);
    assert_eq!(get(&app, &id).await["status"], "ready");

    // A regeneration writes the same keys again.
    let queued = mouzoun_api::modules::media::ops::regenerate(&app.db, Some(99), None, false)
        .await
        .unwrap();
    assert_eq!(queued, 1);
    assert_eq!(work(&app).await, 1);
    assert_eq!(app.storage.len(), objects);
}

#[sqlx::test(migrations = "./migrations")]
async fn transparent_pngs_and_svgs_keep_their_format_and_svgs_are_sanitized(db: PgPool) {
    let app = TestApp::new(db).await;
    let (status, png) = upload(
        &app,
        "logo.png",
        "image/png",
        &png_with_alpha(500, 300),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{png}");
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 60" onload="alert(1)"><script>alert(2)</script><rect width="120" height="60" fill="#1d1a17"/></svg>"##;
    let (status, logo) = upload(&app, "marque.svg", "image/svg+xml", svg, &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{logo}");
    assert_eq!(work(&app).await, 2);

    let png_id = png["id"].as_str().unwrap();
    let (alpha, mime): (bool, String) =
        sqlx::query_as("SELECT has_alpha, mime_type FROM media_assets WHERE id = $1::uuid")
            .bind(png_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!((alpha, mime.as_str()), (true, "image/png"));

    let svg_id = logo["id"].as_str().unwrap();
    let key: String = row(
        &app,
        "SELECT object_key FROM media_assets WHERE id = $1::uuid",
        svg_id,
    )
    .await;
    assert!(key.ends_with("/original.svg"));
    let stored = app.storage.object(&key).unwrap();
    assert_eq!(stored.content_type, "image/svg+xml");
    assert_eq!(
        stored.content_disposition.as_deref(),
        Some("inline; filename=\"marque.svg\"; filename*=UTF-8''marque.svg")
    );
    let markup = String::from_utf8(
        mouzoun_api::infra::storage::ObjectStorage::get(&*app.storage, &key)
            .await
            .unwrap()
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !markup.contains("script") && !markup.contains("onload"),
        "{markup}"
    );
    let (w, h): (i32, i32) =
        sqlx::query_as("SELECT width, height FROM media_assets WHERE id = $1::uuid")
            .bind(svg_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!((w, h), (120, 60));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_photo_over_the_megapixel_limit_fails_in_french_and_can_be_retried(db: PgPool) {
    let app = TestApp::new(db).await;
    sqlx::query("UPDATE settings SET value = '1' WHERE key = 'media.max_image_megapixels'")
        .execute(&app.db)
        .await
        .unwrap();
    let (status, media) = upload(&app, "panorama.jpg", "image/jpeg", &jpeg(1500, 800), &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = media["id"].as_str().unwrap().to_string();
    work(&app).await;
    let media = get(&app, &id).await;
    assert_eq!(media["status"], "failed");
    assert!(
        media["processing_error"]
            .as_str()
            .unwrap()
            .contains("1 mégapixels"),
        "{media}"
    );
    let failed: i64 = row(
        &app,
        "SELECT count(*) FROM audit_logs WHERE entity_id = $1 AND action = 'media.failed'",
        &id,
    )
    .await;
    assert_eq!(failed, 1);

    // "Réessayer" once the limit is raised.
    sqlx::query("UPDATE settings SET value = '50' WHERE key = 'media.max_image_megapixels'")
        .execute(&app.db)
        .await
        .unwrap();
    let (status, retried) = app
        .admin(Method::POST, &format!("/v1/admin/media/{id}/retry"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{retried}");
    assert_eq!(retried["status"], "processing");
    work(&app).await;
    assert_eq!(get(&app, &id).await["status"], "ready");
    let (status, res) = app
        .admin(Method::POST, &format!("/v1/admin/media/{id}/retry"), None)
        .await;
    assert_eq!(
        (status, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("not_failed"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_same_file_twice_offers_the_existing_one(db: PgPool) {
    let app = TestApp::new(db).await;
    let bytes = jpeg(400, 300);
    let (status, first) = upload(&app, "datte.jpg", "image/jpeg", &bytes, &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, res) = upload(&app, "datte (1).jpg", "image/jpeg", &bytes, &[]).await;
    assert_eq!(
        (status, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("duplicate")),
        "{res}"
    );
    assert_eq!(
        res["error"]["message"],
        "Ce fichier existe déjà dans la médiathèque."
    );
    assert_eq!(res["error"]["details"]["media"]["id"], first["id"]);
    // "Téléverser quand même".
    let (status, _) = upload(
        &app,
        "datte (1).jpg",
        "image/jpeg",
        &bytes,
        &[("allow_duplicate", "true")],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(asset_rows(&app).await, 2);
}

/// (filename, type, bytes, other fields, expected status, expected code).
type Refused<'a> = (
    &'a str,
    &'a str,
    &'a [u8],
    &'a [(&'a str, &'a str)],
    StatusCode,
    &'a str,
);

#[sqlx::test(migrations = "./migrations")]
async fn refused_files_never_reach_the_bucket(db: PgPool) {
    let app = TestApp::new(db).await;
    let mut html = b"<!doctype html><html><script>alert(1)</script>".to_vec();
    html.resize(64, b' ');
    let too_big = png_bytes(1024 * 1024 + 1);
    // (filename, type, bytes, fields, status, code): refused before anything is stored.
    let cases: [Refused<'_>; 6] = [
        (
            "x.jpg",
            "image/jpeg",
            &html,
            &[],
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content_mismatch",
        ),
        (
            "menu.pdf",
            "application/pdf",
            &png_bytes(64),
            &[],
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content_mismatch",
        ),
        (
            "scan.tif",
            "image/tiff",
            b"II*\0\x08\0\0\0",
            &[],
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content_mismatch",
        ),
        (
            "x.png",
            "image/png",
            b"",
            &[],
            StatusCode::BAD_REQUEST,
            "empty_file",
        ),
        (
            "x.png",
            "image/png",
            &too_big,
            &[],
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
        ),
        (
            "x.png",
            "image/png",
            &png_bytes(32),
            &[("visibility", "everyone")],
            StatusCode::BAD_REQUEST,
            "bad_request",
        ),
    ];
    for (name, content_type, bytes, fields, want, code) in cases {
        let (status, res) = upload(&app, name, content_type, bytes, fields).await;
        assert_eq!(status, want, "{name} {content_type} -> {res}");
        if want != StatusCode::BAD_REQUEST || code == "empty_file" {
            assert_eq!(res["error"]["code"], code, "{name}");
        }
    }
    assert!(
        app.storage.is_empty() && app.private_storage.is_empty(),
        "nothing written"
    );
    assert_eq!(asset_rows(&app).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn quicktime_videos_are_refused_with_their_own_code(db: PgPool) {
    let app = TestApp::new(db).await;
    let mut mov = b"\0\0\0\x14ftypqt  \0\0\0\0qt  ".to_vec();
    mov.resize(4096, 0);
    for (name, content_type) in [
        ("IMG_0001.MOV", "video/quicktime"),
        ("export.mp4", "video/mp4"),
        ("clip.mov", "application/octet-stream"),
    ] {
        let (status, res) = upload(&app, name, content_type, &mov, &[]).await;
        assert_eq!(
            (status, res["error"]["code"].as_str()),
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, Some("video_mov")),
            "{name}: {res}"
        );
    }
    assert!(app.storage.is_empty());
    assert_eq!(asset_rows(&app).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn bodies_over_the_route_limit_are_refused(db: PgPool) {
    let app = TestApp::new(db).await;
    let (status, res) = upload(&app, "x.png", "image/png", &png_bytes(3 * 1024 * 1024), &[]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{res}");
    assert!(app.storage.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn private_files_go_to_the_private_bucket_and_get_signed_urls(db: PgPool) {
    let app = TestApp::new(db).await;
    let (status, media) = upload(
        &app,
        "contrat.pdf",
        "application/pdf",
        // A real PDF: with poppler (CI, the worker image) a broken one is refused.
        include_bytes!("fixtures/two-pages.pdf"),
        &[("visibility", "private")],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{media}");
    let id = media["id"].as_str().unwrap().to_string();
    assert!(
        app.private_storage
            .contains(&format!("tmp/uploads/{id}/v1"))
    );
    assert!(app.storage.is_empty(), "nothing in the public bucket");
    work(&app).await;
    let media = get(&app, &id).await;
    // Without poppler the PDF has no thumbnail but is ready; with it, a thumbnail too.
    assert_eq!(media["status"], "ready", "{media}");
    let key: String = row(
        &app,
        "SELECT object_key FROM media_assets WHERE id = $1::uuid",
        &id,
    )
    .await;
    assert_eq!(media["url"], format!("memory://download/{key}?signed=1"));
    let stored = app.private_storage.object(&key).unwrap();
    assert_eq!(stored.acl, Some(ObjectAcl::Private));
    assert_eq!(stored.cache_control.as_deref(), Some("private, no-store"));
    assert!(
        stored
            .content_disposition
            .unwrap()
            .starts_with("inline; filename=\"contrat.pdf\"")
    );
    let bucket: String = row(
        &app,
        "SELECT bucket FROM media_assets WHERE id = $1::uuid",
        &id,
    )
    .await;
    assert_eq!(bucket, "test-private");
    // Private files are not library files.
    let (_, list) = app.admin(Method::GET, "/v1/admin/media", None).await;
    assert_eq!(
        list["total"], 1,
        "listed: the admin library shows its own uploads"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn permissions_are_checked_server_side(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    // A role that may only browse the library.
    for sql in [
        "INSERT INTO roles (code, name, description) VALUES ('viewer', 'Viewer', 'Browses media')",
        "INSERT INTO role_permissions (role_id, permission_code)
         SELECT id, 'media.read' FROM roles WHERE code = 'viewer'",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let viewer = create_user(&db, "viewer@test.ma", "x", true, Some("viewer")).await;
    let token = mouzoun_api::auth::jwt::issue(JWT_SECRET, viewer, true, 60).unwrap();
    let (status, _) = app
        .request(Method::GET, "/v1/admin/media", None, Some(&token))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = upload_as(&app, &token, "a.jpg", "image/jpeg", &jpeg(10, 10), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "media.read cannot upload");

    let (_, media) = upload(&app, "b.jpg", "image/jpeg", &jpeg(10, 10), &[]).await;
    let id = media["id"].as_str().unwrap();
    let (status, _) = app
        .request(
            Method::DELETE,
            &format!("/v1/admin/media/{id}"),
            None,
            Some(&token),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "deleting needs media.delete");

    // An editor (products, content) picks and uploads, but SVG needs an administrator.
    let editor = create_user(&db, "editor@test.ma", "x", true, Some("editor")).await;
    let token = mouzoun_api::auth::jwt::issue(JWT_SECRET, editor, true, 60).unwrap();
    let (status, _) = upload_as(&app, &token, "c.jpg", "image/jpeg", &jpeg(12, 10), &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    sqlx::query(
        "DELETE FROM role_permissions WHERE permission_code = 'media.delete'
           AND role_id = (SELECT id FROM roles WHERE code = 'editor')",
    )
    .execute(&db)
    .await
    .unwrap();
    let (status, res) = upload_as(
        &app,
        &token,
        "logo.svg",
        "image/svg+xml",
        br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
        &[],
    )
    .await;
    assert_eq!(
        (status, res["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("svg_not_allowed"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn abandoned_uploads_are_removed_after_a_day(db: PgPool) {
    let app = TestApp::new(db).await;
    let (_, media) = upload(&app, "a.jpg", "image/jpeg", &jpeg(20, 20), &[]).await;
    let id = media["id"].as_str().unwrap().to_string();
    // The API stopped between storing the file and queuing it, a day ago.
    for sql in [
        "UPDATE media_assets SET status = 'uploading', created_at = now() - interval '25 hours'
         WHERE id = $1::uuid",
        "DELETE FROM media_jobs WHERE media_id = $1::uuid",
    ] {
        sqlx::query(sql).bind(&id).execute(&app.db).await.unwrap();
    }
    let worker = MediaWorker::new(
        app.db.clone(),
        app.state.media.buckets().clone(),
        Tools::default(),
    );
    assert_eq!(worker.housekeeping().await.unwrap(), 1);
    assert_eq!(asset_rows(&app).await, 0);
    assert!(!app.storage.contains(&format!("tmp/uploads/{id}/v1")));
}

#[sqlx::test(migrations = "./migrations")]
async fn public_payloads_resolve_variants_focal_point_and_alt_per_language(db: PgPool) {
    let app = TestApp::new(db).await;
    let (_, media) = upload(&app, "dromadaires.jpg", "image/jpeg", &jpeg(1000, 600), &[]).await;
    let id: uuid::Uuid = media["id"].as_str().unwrap().parse().unwrap();
    // Not ready yet: left out.
    let resolve = |locale: &'static str| {
        let state = app.state.clone();
        async move {
            mouzoun_api::modules::media::resolve::resolve(
                &state.db,
                &state.cache,
                &state.media.storage(),
                &[id],
                locale,
            )
            .await
            .unwrap()
        }
    };
    assert!(resolve("fr").await.is_empty());
    work(&app).await;
    for sql in [
        "UPDATE media_assets SET focal_x = 0.3, focal_y = 0.7 WHERE id = $1",
        "INSERT INTO media_asset_translations (media_asset_id, locale, alt_text)
         VALUES ($1, 'fr', 'Dromadaires au coucher du soleil')",
    ] {
        sqlx::query(sql).bind(id).execute(&app.db).await.unwrap();
    }
    let fr = resolve("fr").await.remove(&id).unwrap();
    assert!(
        fr.srcset_avif.contains("/v1/w320.avif 320w")
            && fr.srcset_avif.ends_with("/v1/w1000.avif 1000w")
    );
    assert!(fr.url.ends_with("/v1/w1000.webp"));
    assert_eq!(fr.focal, [0.3, 0.7]);
    assert_eq!(fr.alt.as_deref(), Some("Dromadaires au coucher du soleil"));
    assert!(fr.og_url.unwrap().ends_with("/v1/og.jpg"));
    // English falls back to French; German (strict) never does.
    assert_eq!(
        resolve("en").await[&id].alt.as_deref(),
        Some("Dromadaires au coucher du soleil")
    );
    assert_eq!(resolve("de").await[&id].alt, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn search_text_is_lower_cased_and_unaccented(db: PgPool) {
    let app = TestApp::new(db).await;
    let (_, media) = upload(
        &app,
        "Palmier-Dattier.JPG",
        "image/jpeg",
        &jpeg(30, 20),
        &[],
    )
    .await;
    let id = media["id"].as_str().unwrap().to_string();
    let (status, res) = app
        .admin(
            Method::PUT,
            &format!("/v1/admin/media/{id}/texts"),
            Some(serde_json::json!({ "translations": {
                "fr": { "alt_text": "Dattes Medjool séchées au soleil" },
                "ar": { "alt_text": "تَمْر" } } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let text: String = row(
        &app,
        "SELECT search_text FROM media_assets WHERE id = $1::uuid",
        &id,
    )
    .await;
    assert!(text.contains("palmier-dattier.jpg"), "{text}");
    assert!(text.contains("dattes medjool sechees au soleil"), "{text}");
    for query in ["datte", "DATTES", "séchées", "تمر"] {
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM media_assets WHERE search_text LIKE '%' || media_search_text($1) || '%'",
        )
        .bind(query)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(found, 1, "{query}");
    }
}

// ---- With the worker image's tools ------------------------------------------------------------

async fn run_tool(program: &str, args: &[&str]) {
    let status = tokio::process::Command::new(program)
        .args(args)
        .status()
        .await
        .unwrap();
    assert!(status.success(), "{program} {args:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_iphone_heic_photo_becomes_a_jpeg_master(db: PgPool) {
    let tools = Tools::discover();
    let has_encoder = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("heif-enc").is_file()));
    if !tool(
        tools.heif.is_some() && has_encoder,
        "libheif (heif-dec/heif-convert, heif-enc)",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("source.png");
    std::fs::write(&png, png_with_alpha(64, 48)).unwrap();
    let heic = dir.path().join("IMG_0001.HEIC");
    run_tool(
        "heif-enc",
        &[png.to_str().unwrap(), "-o", heic.to_str().unwrap()],
    )
    .await;
    let app = TestApp::new(db).await;
    let (status, media) = upload(
        &app,
        "IMG_0001.HEIC",
        "",
        &std::fs::read(&heic).unwrap(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{media}");
    assert_eq!(media["mime_type"], "image/heic");
    let id = media["id"].as_str().unwrap().to_string();
    work(&app).await;
    let media = get(&app, &id).await;
    assert_eq!(media["status"], "ready", "{media}");
    assert_eq!(media["mime_type"], "image/jpeg");
    let key: String = row(
        &app,
        "SELECT object_key FROM media_assets WHERE id = $1::uuid",
        &id,
    )
    .await;
    assert!(key.ends_with("/original.jpg"));
}

#[sqlx::test(migrations = "./migrations")]
async fn an_mp4_gets_its_poster_and_duration(db: PgPool) {
    let tools = Tools::discover();
    if !tool(tools.ffmpeg.is_some() && tools.ffprobe.is_some(), "ffmpeg") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mp4 = dir.path().join("quad.mp4");
    run_tool(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x240:rate=10",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-y",
            mp4.to_str().unwrap(),
        ],
    )
    .await;
    let app = TestApp::new(db).await;
    let (status, media) = upload(
        &app,
        "quad.mp4",
        "video/mp4",
        &std::fs::read(&mp4).unwrap(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{media}");
    let id = media["id"].as_str().unwrap().to_string();
    work(&app).await;
    let media = get(&app, &id).await;
    assert_eq!(media["status"], "ready", "{media}");
    let (w, h, duration, variants): (i32, i32, i32, Value) = sqlx::query_as(
        "SELECT width, height, duration_seconds, variants FROM media_assets WHERE id = $1::uuid",
    )
    .bind(&id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!((w, h, duration), (320, 240, 2));
    assert!(
        variants["poster"]["key"]
            .as_str()
            .unwrap()
            .ends_with("/poster.jpg")
    );

    // An H.265 video is refused with a French message.
    let hevc = dir.path().join("hevc.mp4");
    let encoded = tokio::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=1:size=128x96:rate=5",
            "-c:v",
            "libx265",
            "-tag:v",
            "hvc1",
            "-y",
            hevc.to_str().unwrap(),
        ])
        .status()
        .await
        .unwrap();
    if encoded.success() {
        let (_, media) = upload(
            &app,
            "hevc.mp4",
            "video/mp4",
            &std::fs::read(&hevc).unwrap(),
            &[],
        )
        .await;
        let id = media["id"].as_str().unwrap().to_string();
        work(&app).await;
        let media = get(&app, &id).await;
        assert_eq!(media["status"], "failed");
        assert!(
            media["processing_error"].as_str().unwrap().contains("hevc"),
            "{media}"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_pdf_gets_its_page_count_and_thumbnail(db: PgPool) {
    let tools = Tools::discover();
    if !tool(
        tools.pdfinfo.is_some() && tools.pdftoppm.is_some(),
        "poppler (pdfinfo, pdftoppm)",
    ) {
        return;
    }
    let app = TestApp::new(db).await;
    let pdf = include_bytes!("fixtures/two-pages.pdf");
    let (status, media) = upload(&app, "Tarifs 2027.pdf", "application/pdf", pdf, &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{media}");
    let id = media["id"].as_str().unwrap().to_string();
    work(&app).await;
    let (pages, variants): (i32, Value) =
        sqlx::query_as("SELECT page_count, variants FROM media_assets WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(pages, 2);
    assert!(variants["square"]["key"].is_string());
}
