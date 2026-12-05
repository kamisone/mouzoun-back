# Médiathèque (media library)

Admin › Médiathèque (`/admin/media`) holds every image, video and document of the site. Every
field that shows a file (stay covers and galleries, shop products and categories, page builder
sections, SEO share images, the email logo…) picks it from the library through one shared picker.
Migrations: `0042_media_library` and `0043_media_usages` (frozen: change the schema in a new
migration), `0044_media_replace_pending`, `0045_media_licence_email`.

## Upload and processing

```
browser ── POST /v1/admin/media (multipart) ──► API
  real type from the bytes (the browser's type must match: content_mismatch), size limits
  (settings media.max_*_mb, capped by MEDIA_MAX_UPLOAD_BYTES / MEDIA_MAX_VIDEO_BYTES),
  same checksum already in the library → 409 duplicate (unless allow_duplicate)
  ──► tmp/uploads/<id>/v1 (private) + media_assets `processing` + media_jobs `process` ──► 202
media_worker (own container, Debian image with libheif, ffmpeg, poppler)
  takes jobs with FOR UPDATE SKIP LOCKED, woken by NOTIFY media_jobs, leased, retried with backoff
  ──► master + variants under media/<yyyy>/<mm>/<id>/v<version>/ ──► `ready` (or `failed` + reason)
browser polls GET /v1/admin/media/status?ids= (the upload queue, bottom corner of the admin)
```

- States: `processing` → `ready` | `failed` (Réessayer queues the job again). Trash is
  `deleted_at`; purge deletes the row and its objects.
- Images: EXIF orientation applied, converted to sRGB, metadata stripped (GPS never kept),
  megapixel guard (`media.max_image_megapixels`) read from the header before decoding. HEIC →
  JPEG master. GIF kept as is. SVG: allow-list sanitizer (no script, no event attribute, no
  external reference), only for staff with `settings.write` or `media.delete`, and only while
  `media.allowed_svg` is true.
- Video: MP4 (H.264/AAC) or WebM (VP9); `.mov` refused (`video_mov`). ffprobe checks the codecs,
  ffmpeg takes the poster frame.
- PDF: page count and a first-page thumbnail (poppler).
- The worker logs its tools at start (`media worker starting tools=heif=yes ffmpeg=yes …`). Without a
  tool, files of that kind fail with a clear reason; the others work.

## Variants

Described once in `src/modules/media/variants.rs` (`SPEC_VERSION`, currently 2):

| Variant | Size | Format |
|---|---|---|
| `w320` … `w2560` | widths 320, 640, 960, 1600, 2560 (never upscaled) | AVIF and WebP |
| `og` | 1200 × 630, cropped around the focal point | JPEG |
| `email` | 1200 wide | JPEG |
| `square` | 400 × 400, cropped around the focal point | WebP |
| `poster` | video first frame | JPEG + widths |

To change them: edit `variants.rs`, bump `SPEC_VERSION`, deploy, then
`mouzoun-cli media regenerate --below-spec <new version> --dry-run`, then without `--dry-run`.
The worker writes the new version; the previous one is purged after the switch
(`purge_version` job). Moving the focal point only regenerates `og` and `square` (`focal` job).

## Storage

- Keys never hold a filename: `media/<yyyy>/<mm>/<id>/v<version>/original.<ext>` and
  `.../v<version>/<variant>.<ext>`. Public objects are `public, max-age=31536000, immutable`: a
  new file is a new version, so a new URL.
- **Public bucket** (`GCS_BUCKET_NAME`): fine-grained access control, each object carries its own
  ACL (`publicRead` for site files). Never grant `allUsers` on the bucket and never turn on
  uniform access: private objects would become public.
- **Private bucket** (`GCS_PRIVATE_BUCKET_NAME`): invoices, personal and internal files, served
  only through signed URLs (`MEDIA_DOWNLOAD_URL_TTL_SECS`). Uniform access and public access
  prevention on. Without it, private files stay in the public bucket with a private ACL until
  `mouzoun-cli media move-private` moves them.
- **No CORS rule** on either bucket: browsers never talk to a bucket, uploads go through the API.
- Lifecycle: `deploy/gcs-lifecycle.json` deletes `tmp/` objects (uploads the worker never took)
  after one day, on both buckets.
- Setup commands: [README › Bucket setup](../../README.md#bucket-setup-once-per-environment-not-applied-by-the-deploy).

## Serving: the resolver

Public payloads never build a media URL by hand. `modules/media/resolve.rs`:

- `resolve(db, cache, storage, ids, locale)` → url, srcset (AVIF and WebP), width, height,
  dominant colour, focal point and alt text in the visitor's language. Cached in Redis under
  `media:{id}:{locale}`; dropped when the file changes (`media.updated` outbox event, handled by
  `MediaCacheHandler`, which also drops the caches of every page that uses it).
- Alt text: `None` when missing (the default language's text is **not** used in a strict
  language: es/de need their own), `Some("")` when the file is marked decorative.
- Sync helpers for code that already holds the row: `display_key`, `thumb_key`, `srcsets`.
- Used by the catalog, the shop (catalog, quote, public pages), the page builder, SEO and the
  sitemap's image entries.

## Uses and safe delete

- `media_usages` (view, `0043`) lists every place a file is used: one `SELECT` per foreign key
  column (`products.cover_media_id`, gallery tables, shop images, categories, settings of type
  `media_id`, content block refs, live page revisions…) plus `media_references` (file URLs found
  in HTML sections).
- Guard test: `tests/it/media_usages.rs::every_media_foreign_key_is_tracked_by_media_usages`
  fails when a column references `media_assets` and the view does not read it.
- Trash (`DELETE /v1/admin/media/{id}`) is refused while the file is used: the answer lists the
  uses with a link to each editor. From there, **Remplacer partout** (`POST /{id}/replace-everywhere`)
  swaps the file for another in one transaction (columns, galleries at the same position,
  block JSON and live revisions), drops the caches, then trashes the old file.
- Trash: kept `media.trash_retention_days` (30) days, then purged by the worker's housekeeping.
  Restore and purge need `media.delete`.
- **Replace the file** (detail panel) keeps the id, so every use follows. The current file, name
  and checksum stay online until the new version is processed (`pending_version`,
  `pending_filename`, `pending_checksum`); on failure nothing changes and the panel says
  "Le remplacement a échoué".

## Adding a media field

1. Column `…_media_id uuid REFERENCES media_assets(id) ON DELETE SET NULL` (a join table with
   `ON DELETE CASCADE` for lists), in a new migration. Deletion is guarded by the uses check, not
   by the foreign key: purge only ever reaches files nothing uses.
2. Add a `SELECT` for it to the `media_usages` view (`CREATE OR REPLACE VIEW` in the same new
   migration, with the `entity_type`, `entity_id`, `field`, label and admin link); the guard test
   reminds you.
3. On save, check the ids with `usages::check_fields` (exists, ready, not trashed, right kind,
   public): French 422 `invalid_media`.
4. Front: `<MzMediaField v-model="…" purpose="…" :kinds="['image']" />` (or `multiple`) from
   `components/admin/media/`; the purpose names its texts (`media.purposes.<purpose>.title |
   hint | button` in fr/en/ar), `kinds` the accepted kinds, `require-alt` whether alt text is
   required before confirming.
5. Public payload: resolve the id with `resolve::resolve`.
6. If it is shown on a cached public page, make `MediaCacheHandler` drop that page's cache.

## Licences

Each file may carry a licence (owner, type, expiry). A weekly email (`staff_media_licences`,
`0045`) lists the files whose licence ends within 30 days, once per ISO week
(`media.licences_expiring` event).

## Permissions

| Permission | What | Roles |
|---|---|---|
| `media.read` | browse the library, pick files | super_admin, manager, editor, and any role with `products.write`, `content.write` or `shop.catalog` |
| `media.write` | upload, edit texts, focal point, folders, tags, replace the file | same as `media.read` |
| `media.delete` | trash, restore, purge, Remplacer partout | super_admin, manager, editor |

## Tests

- `cargo test --test it media` (API, worker, resolver), `media_usages`, `media_library`.
- HEIC, video and PDF tests need the worker tools; they skip without them, and **fail** instead
  with `MEDIA_TOOLS_REQUIRED=1` (CI installs the tools and sets it;
  `media::media_tools_are_present_when_required` proves it in the CI log).
- Performance (on demand): `cargo test --test it media_library::perf -- --ignored --nocapture`
  seeds 3,000 files and checks p95 under 150 ms for the list, search and filters, and prints
  `EXPLAIN ANALYZE`.
- Front: `tests/components/MzMediaPicker.spec.ts`; full stack:
  `npx playwright test -c playwright.fullstack.config.ts --project media` (needs the worker,
  started by `tests/fullstack/scripts/stack.sh api`).
