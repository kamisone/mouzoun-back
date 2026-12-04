//! Admin › Paramètres › Langues and Admin › Traductions (back/docs/i18n/README.md).
//!
//! - the locale list (every staff member: the editors' tabs read it) and its settings;
//! - the launch checklist, launch and withdrawal of a language (`locales.manage`);
//! - preview links (`locales.manage`), and their public check for the site;
//! - the translation summary, the list of what is missing (CSV too) and the bulk publication of
//!   complete translations (read: `content.read`; publishing: the entity's own permission).

use std::collections::{BTreeMap, HashSet};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    locales::{LocaleInfo, Locales},
    preview, publish, report,
};
use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    services::{
        audit,
        outbox::{self, Event},
    },
    state::AppState,
};

const MANAGE: &str = "locales.manage";

fn unknown() -> AppError {
    AppError::NotFound
}

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::domain(StatusCode::UNPROCESSABLE_ENTITY, code, message.into())
}

async fn locale(conn: &mut PgConnection, code: &str) -> AppResult<(Locales, LocaleInfo)> {
    let ls = Locales::load(conn).await?;
    let l = ls.get(code).cloned().ok_or_else(unknown)?;
    Ok((ls, l))
}

// ---- Locale list and settings ---------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct AdminLocale {
    #[serde(flatten)]
    pub info: LocaleInfo,
    pub withdrawn: bool,
    pub launched_by: Option<String>,
}

/// GET /admin/locales: every locale (editors use the active ones for their tabs).
pub async fn list(State(state): State<AppState>, _staff: Staff) -> AppResult<Json<Value>> {
    let mut conn = state.db.acquire().await?;
    let ls = Locales::load(&mut conn).await?;
    let launched_by: BTreeMap<String, String> = sqlx::query!(
        r#"SELECT l.code, u.email::text AS "email!" FROM locales l JOIN users u ON u.id = l.launched_by"#
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|r| (r.code, r.email))
    .collect();
    let mut data: Vec<AdminLocale> =
        ls.0.into_iter()
            .map(|info| AdminLocale {
                withdrawn: !info.is_public && info.launched_at.is_some(),
                launched_by: launched_by.get(&info.code).cloned(),
                info,
            })
            .collect();
    data.sort_by_key(|l| (l.info.sort_order, l.info.code.clone()));
    Ok(Json(json!({ "data": data })))
}

#[derive(Debug, Deserialize)]
pub struct LocalePatch {
    pub is_active: Option<bool>,
    pub publish_mode: Option<String>,
    /// `""` clears it.
    pub fallback_code: Option<String>,
    pub sort_order: Option<i32>,
    pub intl_locale: Option<String>,
    pub hreflang: Option<String>,
}

/// PATCH /admin/locales/{code}: editable in the admin, mode, fallback, order, formats.
/// The default language stays public, active and in `fallback` mode; a public language is
/// withdrawn before being deactivated. Changing the default language is not offered.
pub async fn patch(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
    Json(p): Json<LocalePatch>,
) -> AppResult<Json<Value>> {
    staff.require(MANAGE)?;
    let mut tx = state.db.begin().await?;
    let (ls, l) = locale(&mut tx, &code).await?;
    if let Some(active) = p.is_active
        && !active
        && (l.is_default || l.is_public)
    {
        return Err(invalid(
            "locale_in_use",
            "withdraw the language from the site before deactivating it",
        ));
    }
    if let Some(mode) = &p.publish_mode {
        if !["fallback", "strict"].contains(&mode.as_str()) {
            return Err(invalid(
                "invalid_mode",
                "publish_mode is `fallback` or `strict`",
            ));
        }
        if l.is_default && mode == "strict" {
            return Err(invalid(
                "default_locale",
                "the default language cannot be strict",
            ));
        }
    }
    let fallback = match p.fallback_code.as_deref().map(str::trim) {
        None => l.fallback_code.clone(),
        Some("") => None,
        Some(f) => {
            if f == code || ls.get(f).is_none() {
                return Err(invalid("invalid_fallback", "unknown fallback language"));
            }
            // No cycle: following the chain from the new fallback never comes back here.
            let mut seen = HashSet::from([code.clone()]);
            let mut next = Some(f.to_string());
            while let Some(c) = next {
                if !seen.insert(c.clone()) {
                    return Err(invalid(
                        "invalid_fallback",
                        "the fallback languages would loop",
                    ));
                }
                next = ls.get(&c).and_then(|x| x.fallback_code.clone());
            }
            Some(f.to_string())
        }
    };
    let tag = |s: &Option<String>| -> AppResult<Option<String>> {
        match s.as_deref().map(str::trim) {
            None => Ok(None),
            Some(t)
                if !t.is_empty()
                    && t.len() <= 35
                    && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') =>
            {
                Ok(Some(t.to_string()))
            }
            Some(_) => Err(invalid("invalid_tag", "a BCP 47 tag such as de-DE")),
        }
    };
    let intl = tag(&p.intl_locale)?;
    let hreflang = tag(&p.hreflang)?;
    sqlx::query!(
        "UPDATE locales SET is_active = COALESCE($2, is_active), publish_mode = COALESCE($3, publish_mode),
                fallback_code = $4, sort_order = COALESCE($5, sort_order),
                intl_locale = COALESCE($6, intl_locale), hreflang = COALESCE($7, hreflang)
         WHERE code = $1",
        code,
        p.is_active,
        p.publish_mode,
        fallback,
        p.sort_order,
        intl,
        hreflang
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "locale.updated",
        "locale",
        &code,
        json!({ "is_active": p.is_active, "publish_mode": p.publish_mode, "fallback_code": fallback,
                "sort_order": p.sort_order, "intl_locale": intl, "hreflang": hreflang }),
    )
    .await?;
    outbox::enqueue(&mut tx, &Event::LocalesChanged { code: code.clone() }).await?;
    tx.commit().await?;
    list(State(state), staff).await
}

// ---- Launch checklist -----------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Check {
    pub key: &'static str,
    /// Blocks the launch when not ok.
    pub blocking: bool,
    pub ok: bool,
    /// What is missing (names, codes, counts).
    pub items: Vec<Value>,
}

fn check(key: &'static str, blocking: bool, items: Vec<Value>) -> Check {
    Check {
        key,
        blocking,
        ok: items.is_empty(),
        items,
    }
}

/// The launch checklist of `code` (blocking items first in importance, then warnings).
pub async fn checklist(
    conn: &mut PgConnection,
    reg: &crate::modules::pages::registry::SectionRegistry,
    cache: &crate::infra::cache::Cache,
    code: &str,
) -> AppResult<Vec<Check>> {
    let (ls, l) = locale(conn, code).await?;
    let def = ls.default_code().to_string();
    let strict = l.strict;
    let mut out = Vec::new();

    // Shared data shown to guests (names in that language).
    let shared = sqlx::query!(
        r#"SELECT 'rate_plan' AS "what!", rp.code::text AS "name!" FROM rate_plans rp
             WHERE rp.is_public AND rp.is_active AND NOT EXISTS (SELECT 1 FROM rate_plan_translations t
                   WHERE t.rate_plan_id = rp.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'cancellation_policy', cp.code::text FROM cancellation_policies cp
             WHERE EXISTS (SELECT 1 FROM rate_plans rp WHERE rp.cancellation_policy_id = cp.id AND rp.is_public AND rp.is_active)
               AND NOT EXISTS (SELECT 1 FROM cancellation_policy_translations t
                   WHERE t.cancellation_policy_id = cp.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'guest_category', g.code::text FROM guest_categories g
             WHERE g.is_active AND NOT EXISTS (SELECT 1 FROM guest_category_translations t
                   WHERE t.guest_category_id = g.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'season', s.code::text FROM seasons s
             WHERE NOT EXISTS (SELECT 1 FROM season_translations t WHERE t.season_id = s.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'tax', x.code::text FROM taxes x
             WHERE x.is_active AND NOT EXISTS (SELECT 1 FROM tax_translations t WHERE t.tax_id = x.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'amenity', a.code::text FROM amenities a
             WHERE EXISTS (SELECT 1 FROM product_amenities pa JOIN products p ON p.id = pa.product_id
                           WHERE pa.amenity_id = a.id AND p.status = 'published' AND p.deleted_at IS NULL)
               AND NOT EXISTS (SELECT 1 FROM amenity_translations t WHERE t.amenity_id = a.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'tag', g.code::text FROM tags g
             WHERE EXISTS (SELECT 1 FROM product_tags pt JOIN products p ON p.id = pt.product_id
                           WHERE pt.tag_id = g.id AND p.status = 'published' AND p.deleted_at IS NULL)
               AND NOT EXISTS (SELECT 1 FROM tag_translations t WHERE t.tag_id = g.id AND t.locale = $1 AND btrim(t.name) <> '')
           UNION ALL
           SELECT 'category', COALESCE(d.name, c.id::text) FROM categories c
             LEFT JOIN category_translations d ON d.category_id = c.id AND d.locale = $2
             WHERE c.scope = 'product' AND c.is_active
               AND NOT EXISTS (SELECT 1 FROM category_translations t WHERE t.category_id = c.id AND t.locale = $1
                               AND btrim(t.name) <> '' AND (NOT $3 OR t.published_at IS NOT NULL))
           UNION ALL
           SELECT 'extra', COALESCE(d.name, p.id::text) FROM products p
             LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = $2
             WHERE p.kind = 'extra' AND p.status = 'published' AND p.deleted_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM product_translations t WHERE t.product_id = p.id AND t.locale = $1
                               AND btrim(t.name) <> '' AND (NOT $3 OR t.published_at IS NOT NULL))
           ORDER BY 1, 2"#,
        code,
        def,
        strict
    )
    .fetch_all(&mut *conn)
    .await?;
    out.push(check(
        "shared_data",
        true,
        shared
            .into_iter()
            .map(|r| json!({ "what": r.what, "name": r.name }))
            .collect(),
    ));

    // Texts of the site (`localized_text` settings filled in the default language).
    let settings = sqlx::query_scalar!(
        r#"SELECT key AS "key!" FROM settings
           WHERE value_type = 'localized_text' AND btrim(COALESCE(value->>$2, '')) <> ''
             AND btrim(COALESCE(value->>$1, '')) = '' ORDER BY key"#,
        code,
        def
    )
    .fetch_all(&mut *conn)
    .await?;
    out.push(check(
        "settings",
        true,
        settings.into_iter().map(|k| json!({ "key": k })).collect(),
    ));

    // Customer emails (staff emails stay in the default language). The text part is generated
    // from the HTML when empty, as in the default language.
    let emails = sqlx::query_scalar!(
        r#"SELECT e.code::text AS "code!" FROM email_templates e
           WHERE e.is_active AND e.code NOT LIKE 'staff\_%'
             AND NOT EXISTS (SELECT 1 FROM email_template_translations t WHERE t.email_template_id = e.id AND t.locale = $1
                             AND btrim(t.subject) <> '' AND btrim(t.body_html) <> '')
           ORDER BY 1"#,
        code
    )
    .fetch_all(&mut *conn)
    .await?;
    out.push(check(
        "emails",
        true,
        emails.into_iter().map(|c| json!({ "code": c })).collect(),
    ));

    // The home page, live in that language.
    let home = sqlx::query!(
        r#"SELECT p.id, EXISTS (SELECT 1 FROM page_revisions r WHERE r.page_id = p.id AND r.status = 'published'
                    AND (NOT $2 OR $1 = ANY (COALESCE(r.locales, '{}')))) AS "live!"
           FROM pages p WHERE p.page_type = 'home' AND p.deleted_at IS NULL LIMIT 1"#,
        code,
        strict
    )
    .fetch_optional(&mut *conn)
    .await?;
    out.push(check(
        "home",
        true,
        match home {
            Some(h) if h.live => vec![],
            Some(h) => vec![json!({ "page_id": h.id })],
            None => vec![json!({ "page_id": null })],
        },
    ));

    // Legal pages: in that language or its fallback (warning: the site links the fallback).
    let chain = ls.non_content_chain(code);
    let legal = sqlx::query!(
        r#"SELECT p.id, COALESCE(d.title, '') AS "title!",
                  array(SELECT t.locale FROM page_translations t JOIN locales l ON l.code = t.locale
                        WHERE t.page_id = p.id AND (l.publish_mode = 'fallback' OR EXISTS (
                          SELECT 1 FROM page_revisions r WHERE r.page_id = p.id AND r.status = 'published'
                            AND t.locale = ANY (COALESCE(r.locales, '{}'))))) AS "locales!"
           FROM pages p LEFT JOIN page_translations d ON d.page_id = p.id AND d.locale = $1
           WHERE p.page_type = 'legal' AND p.deleted_at IS NULL
             AND EXISTS (SELECT 1 FROM page_revisions r WHERE r.page_id = p.id AND r.status = 'published')
           ORDER BY d.title"#,
        def
    )
    .fetch_all(&mut *conn)
    .await?;
    let first_two: Vec<&String> = chain.iter().take(2).collect();
    out.push(check(
        "legal_pages",
        false,
        legal
            .into_iter()
            .filter(|p| !p.locales.iter().any(|l| first_two.contains(&l)))
            .map(|p| json!({ "title": p.title }))
            .collect(),
    ));

    // Warnings from the Traductions report: how much is live, "fr modifié", SEO texts.
    let rows = report::rows(conn, cache, reg).await?;
    let summary = report::summary(&rows);
    let mut counts = vec![];
    let mut changed = 0;
    let mut seo = 0;
    for (group, cells) in &summary {
        if let Some((_, c)) = cells.iter().find(|(l, _)| l == code)
            && c.total > 0
        {
            changed += c.source_changed;
            seo += c.seo_warnings;
            if c.published < c.total {
                counts.push(json!({ "group": group, "published": c.published, "total": c.total }));
            }
        }
    }
    out.push(check("content_published", false, counts));
    out.push(check(
        "source_changed",
        false,
        if changed > 0 {
            vec![json!({ "count": changed })]
        } else {
            vec![]
        },
    ));
    out.push(check(
        "seo",
        false,
        if seo > 0 {
            vec![json!({ "count": seo })]
        } else {
            vec![]
        },
    ));
    Ok(out)
}

/// GET /admin/locales/{code}/launch-checklist
pub async fn launch_checklist(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
) -> AppResult<Json<Value>> {
    staff.require(MANAGE)?;
    let mut conn = state.db.acquire().await?;
    let checks = checklist(&mut conn, &state.sections, &state.cache, &code).await?;
    let ready = checks.iter().all(|c| c.ok || !c.blocking);
    Ok(Json(
        json!({ "data": { "ready": ready, "checks": checks } }),
    ))
}

async fn set_public(
    state: &AppState,
    staff: &Staff,
    code: &str,
    public: bool,
) -> AppResult<Json<Value>> {
    staff.require(MANAGE)?;
    let mut tx = state.db.begin().await?;
    // One launch or withdrawal at a time for this language.
    sqlx::query!("SELECT code FROM locales WHERE code = $1 FOR UPDATE", code)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(unknown)?;
    let (_, l) = locale(&mut tx, code).await?;
    if l.is_default {
        return Err(invalid(
            "default_locale",
            "the default language is always public",
        ));
    }
    if public {
        if !l.is_active {
            return Err(invalid("locale_inactive", "activate the language first"));
        }
        if l.is_public {
            return Err(invalid("already_public", "the language is already public"));
        }
        let checks = checklist(&mut tx, &state.sections, &state.cache, code).await?;
        let blocking: Vec<&Check> = checks.iter().filter(|c| c.blocking && !c.ok).collect();
        if !blocking.is_empty() {
            return Err(AppError::domain(
                StatusCode::UNPROCESSABLE_ENTITY,
                "launch_blocked",
                "the launch checklist is not complete",
            )
            .with_details(json!({ "checks": blocking })));
        }
        sqlx::query!(
            "UPDATE locales SET is_public = true, launched_at = now(), launched_by = $2 WHERE code = $1",
            code,
            staff.id
        )
        .execute(&mut *tx)
        .await?;
    } else {
        if !l.is_public {
            return Err(invalid("not_public", "the language is not public"));
        }
        sqlx::query!("UPDATE locales SET is_public = false WHERE code = $1", code)
            .execute(&mut *tx)
            .await?;
    }
    audit::record(
        &mut tx,
        &staff.actor(),
        if public {
            "locale.launched"
        } else {
            "locale.withdrawn"
        },
        "locale",
        code,
        json!({}),
    )
    .await?;
    // Sitemaps, hreflang, menus, settings and page caches are rebuilt for the new language set.
    outbox::enqueue(
        &mut tx,
        &Event::LocalesChanged {
            code: code.to_string(),
        },
    )
    .await?;
    outbox::enqueue(
        &mut tx,
        &Event::SeoChanged {
            redirects: true,
            sitemaps: vec![],
        },
    )
    .await?;
    tx.commit().await?;
    // The site reads the language list right away (the outbox is a few seconds behind).
    let _ = state
        .cache
        .delete_prefix(crate::services::cache_invalidation::I18N_PREFIX)
        .await;
    let _ = crate::modules::seo::sitemap::invalidate(&state.cache, &[]).await;
    list(State(state.clone()), staff.clone()).await
}

/// POST /admin/locales/{code}/launch
pub async fn launch(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
) -> AppResult<Json<Value>> {
    set_public(&state, &staff, &code, true).await
}

/// POST /admin/locales/{code}/withdraw: the language leaves the site (its URLs answer 302 to the
/// default language); nothing is deleted.
pub async fn withdraw(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
) -> AppResult<Json<Value>> {
    set_public(&state, &staff, &code, false).await
}

// ---- Preview links --------------------------------------------------------------------------

pub async fn preview_links(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
) -> AppResult<Json<Value>> {
    staff.require(MANAGE)?;
    let mut conn = state.db.acquire().await?;
    locale(&mut conn, &code).await?;
    Ok(Json(
        json!({ "data": preview::list(&mut *conn, &code).await? }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct NewLink {
    pub label: Option<String>,
    pub days: Option<i64>,
}

/// POST /admin/locales/{code}/preview-links: the token is returned once.
pub async fn create_preview_link(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
    Json(b): Json<NewLink>,
) -> AppResult<(StatusCode, Json<Value>)> {
    staff.require(MANAGE)?;
    let mut tx = state.db.begin().await?;
    let (_, l) = locale(&mut tx, &code).await?;
    if !l.is_active {
        return Err(invalid("locale_inactive", "activate the language first"));
    }
    let (id, token, expires_at) =
        preview::create(&mut *tx, &code, b.label.as_deref(), b.days, staff.id).await?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "locale.preview_link_created",
        "locale",
        &code,
        json!({ "link_id": id, "expires_at": expires_at }),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "token": token, "expires_at": expires_at, "locale": code })),
    ))
}

/// DELETE /admin/locales/{code}/preview-links/{id}: revoked at once.
pub async fn revoke_preview_link(
    State(state): State<AppState>,
    staff: Staff,
    Path((code, id)): Path<(String, Uuid)>,
) -> AppResult<StatusCode> {
    staff.require(MANAGE)?;
    let mut tx = state.db.begin().await?;
    if !preview::revoke(&mut *tx, &code, id).await? {
        return Err(unknown());
    }
    audit::record(
        &mut tx,
        &staff.actor(),
        "locale.preview_link_revoked",
        "locale",
        &code,
        json!({ "link_id": id }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /locales/preview/{token} (public): the language a preview link opens, for the site.
pub async fn check_preview(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> AppResult<Response> {
    let locale = preview::locale_of(&state.db, &token)
        .await?
        .ok_or_else(unknown)?;
    Ok((
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (
                header::HeaderName::from_static("x-robots-tag"),
                "noindex, nofollow",
            ),
        ],
        Json(json!({ "locale": locale })),
    )
        .into_response())
}

// ---- Traductions ----------------------------------------------------------------------------

/// GET /admin/translations/summary
pub async fn summary(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("content.read")?;
    let mut conn = state.db.acquire().await?;
    let rows = report::rows(&mut conn, &state.cache, &state.sections).await?;
    let ls = Locales::load(&mut conn).await?;
    let groups: Vec<Value> = report::summary(&rows)
        .into_iter()
        .map(|(group, cells)| json!({ "group": group, "locales": cells.into_iter().collect::<BTreeMap<_, _>>() }))
        .collect();
    let locales: Vec<Value> = ls
        .active()
        .filter(|l| !l.is_default)
        .map(|l| json!({ "code": l.code, "native_name": l.native_name, "strict": l.strict, "is_public": l.is_public }))
        .collect();
    Ok(Json(
        json!({ "data": { "locales": locales, "groups": groups } }),
    ))
}

/// GET /admin/translations/missing (`Accept: text/csv` for the CSV export)
pub async fn missing(
    State(state): State<AppState>,
    staff: Staff,
    headers: HeaderMap,
    Query(f): Query<report::Filter>,
) -> AppResult<Response> {
    staff.require("content.read")?;
    let mut conn = state.db.acquire().await?;
    let rows = report::rows(&mut conn, &state.cache, &state.sections).await?;
    let list = report::missing(&rows, &f);
    let csv = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/csv"));
    if csv {
        return Ok((
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"traductions.csv\"",
                ),
            ],
            report::csv(&list),
        )
            .into_response());
    }
    let per_page = f.per_page.unwrap_or(50).clamp(1, 200);
    let page = f.page.unwrap_or(1).max(1);
    let total = list.len();
    let data: Vec<&report::Row> = list
        .into_iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .collect();
    Ok(
        Json(json!({ "data": data, "total": total, "page": page, "per_page": per_page }))
            .into_response(),
    )
}

#[derive(Debug, Deserialize)]
pub struct PublishComplete {
    pub locale: String,
    #[serde(rename = "type")]
    pub group: String,
    /// The entities the confirmation listed (others that became complete meanwhile are left).
    pub ids: Option<Vec<Uuid>>,
}

/// POST /admin/translations/publish-complete: publishes every complete, unpublished translation
/// of one type in one strict language. Each entity is published on its own (one failure does not
/// stop the others); the permission is the entity's own.
pub async fn publish_complete(
    State(state): State<AppState>,
    staff: Staff,
    Json(b): Json<PublishComplete>,
) -> AppResult<Json<Value>> {
    staff.require("content.read")?;
    let mut conn = state.db.acquire().await?;
    let rows = report::compute(&mut conn, &state.sections).await?;
    drop(conn);
    let todo: Vec<&report::Row> = rows
        .iter()
        .filter(|r| {
            r.locale == b.locale
                && r.group == b.group
                && r.state == report::State::CompleteUnpublished
                && r.live
        })
        .filter(|r| b.ids.as_ref().is_none_or(|ids| ids.contains(&r.id)))
        .collect();
    let mut published = vec![];
    let mut failed = vec![];
    for r in todo {
        let result: AppResult<()> = async {
            let mut tx = state.db.begin().await?;
            let (_, write) = super::permissions_of(&mut tx, r.entity, r.id).await?;
            staff.require(write)?;
            publish::publish(
                &mut tx,
                &state.sections,
                &staff.actor(),
                r.entity,
                r.id,
                &b.locale,
            )
            .await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => published.push(json!({ "id": r.id, "name": r.name })),
            Err(e) => failed.push(json!({ "id": r.id, "name": r.name, "error": e.to_string() })),
        }
    }
    let _ = state
        .cache
        .delete_prefix(crate::services::cache_invalidation::I18N_PREFIX)
        .await;
    Ok(Json(json!({ "published": published, "failed": failed })))
}
