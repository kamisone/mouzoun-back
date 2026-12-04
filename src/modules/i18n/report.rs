//! Admin › Traductions (back/docs/i18n/README.md): the translation state of every routable entity
//! in every active language, from [`publish::status`] (the same `completeness()` the editors and
//! the publish actions use), computed in one batch and cached in Redis (`i18n:status:report`,
//! dropped by every content event, see `services::cache_invalidation`).
//!
//! Legal pages are left out of strict languages: they stay in French and English and the site
//! links to the fallback language's version there (`modules::shop::public`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    completeness::{EntityType, MissingField},
    locales::Locales,
    publish,
};
use crate::{error::AppResult, infra::cache::Cache, modules::pages::registry::SectionRegistry};

pub const CACHE_KEY: &str = "i18n:status:report";
const TTL: Duration = Duration::from_secs(3600);

/// Rows of the Traductions matrix, in display order.
pub const GROUPS: &[&str] = &[
    "accommodation",
    "activity",
    "package",
    "extra",
    "page",
    "product_category",
    "shop_product",
    "shop_category",
];

/// The state of one entity in one language, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Nothing written in that language.
    Missing,
    /// Some required fields are empty.
    Incomplete,
    /// Complete, not published in that (strict) language.
    CompleteUnpublished,
    /// Published, but the default language changed since ("fr modifié").
    SourceChanged,
    /// Complete, some texts are the default language's, word for word.
    Identical,
    /// Live in that language, nothing to do.
    Ok,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub group: String,
    pub entity: EntityType,
    pub id: Uuid,
    /// Name in the default language.
    pub name: String,
    /// Live in the default language (drafts count apart).
    pub live: bool,
    pub locale: String,
    pub strict: bool,
    pub published: bool,
    pub complete: bool,
    pub state: State,
    pub missing: Vec<MissingField>,
    pub identical: Vec<MissingField>,
    pub warnings: usize,
    pub source_changed: bool,
    pub updated_at: DateTime<Utc>,
}

impl<'de> Deserialize<'de> for EntityType {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        EntityType::parse(&s).map_err(|_| serde::de::Error::custom("unknown entity"))
    }
}

struct Entity {
    group: &'static str,
    entity: EntityType,
    id: Uuid,
    name: String,
    live: bool,
    updated_at: DateTime<Utc>,
    legal: bool,
}

async fn entities(conn: &mut PgConnection, def: &str) -> sqlx::Result<Vec<Entity>> {
    let mut out = Vec::new();
    for r in sqlx::query!(
        r#"SELECT p.id, p.kind::text AS "kind!", p.status = 'published' AS "live!", p.updated_at,
                  COALESCE(t.name, '') AS "name!"
           FROM products p LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $1
           WHERE p.deleted_at IS NULL AND p.status <> 'archived'
           ORDER BY p.kind, t.name"#,
        def
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let group = match r.kind.as_str() {
            "accommodation" => "accommodation",
            "activity" => "activity",
            "package" => "package",
            "extra" => "extra",
            "shop_product" => "shop_product",
            _ => continue,
        };
        out.push(Entity {
            group,
            entity: EntityType::Product,
            id: r.id,
            name: r.name,
            live: r.live,
            updated_at: r.updated_at,
            legal: false,
        });
    }
    for r in sqlx::query!(
        r#"SELECT p.id, p.page_type, p.updated_at, COALESCE(t.title, '') AS "name!",
                  EXISTS (SELECT 1 FROM page_revisions r WHERE r.page_id = p.id AND r.status = 'published') AS "live!"
           FROM pages p LEFT JOIN page_translations t ON t.page_id = p.id AND t.locale = $1
           WHERE p.deleted_at IS NULL ORDER BY t.title"#,
        def
    )
    .fetch_all(&mut *conn)
    .await?
    {
        out.push(Entity {
            group: "page",
            entity: EntityType::Page,
            id: r.id,
            name: r.name,
            live: r.live,
            updated_at: r.updated_at,
            legal: r.page_type == "legal",
        });
    }
    for r in sqlx::query!(
        r#"SELECT c.id, c.scope::text AS "scope!", c.is_active, c.updated_at, COALESCE(t.name, '') AS "name!"
           FROM categories c LEFT JOIN category_translations t ON t.category_id = c.id AND t.locale = $1
           ORDER BY c.scope, t.name"#,
        def
    )
    .fetch_all(&mut *conn)
    .await?
    {
        out.push(Entity {
            group: if r.scope == "shop" { "shop_category" } else { "product_category" },
            entity: EntityType::Category,
            id: r.id,
            name: r.name,
            live: r.is_active,
            updated_at: r.updated_at,
            legal: false,
        });
    }
    Ok(out)
}

fn state_of(s: &publish::LocaleStatus, loc: &str) -> State {
    let c = &s.completeness;
    if c.missing
        .iter()
        .any(|m| m.path == format!("translations.{loc}.slug"))
    {
        State::Missing
    } else if !c.complete {
        State::Incomplete
    } else if s.strict && !s.published {
        State::CompleteUnpublished
    } else if s.source_changed {
        State::SourceChanged
    } else if !c.identical.is_empty() {
        State::Identical
    } else {
        State::Ok
    }
}

/// Every entity × every active language but the default one (cached).
pub async fn rows(
    conn: &mut PgConnection,
    cache: &Cache,
    reg: &SectionRegistry,
) -> AppResult<Vec<Row>> {
    if let Some(rows) = cache.get_json::<Vec<Row>>(CACHE_KEY).await {
        return Ok(rows);
    }
    let rows = compute(conn, reg).await?;
    cache.set_json(CACHE_KEY, &rows, TTL).await;
    Ok(rows)
}

pub async fn compute(conn: &mut PgConnection, reg: &SectionRegistry) -> AppResult<Vec<Row>> {
    let ls = Locales::load(conn).await?;
    let def = ls.default_code().to_string();
    let mut out = Vec::new();
    for e in entities(conn, &def).await? {
        let statuses = match publish::status(conn, reg, e.entity, e.id).await {
            Ok(s) => s,
            // A page without a draft or a vanished row: nothing to report.
            Err(_) => continue,
        };
        for s in statuses.into_iter().filter(|s| !s.is_default) {
            if e.legal && s.strict {
                continue;
            }
            let state = state_of(&s, &s.locale);
            out.push(Row {
                group: e.group.to_string(),
                entity: e.entity,
                id: e.id,
                name: e.name.clone(),
                live: e.live,
                state,
                strict: s.strict,
                published: s.published,
                complete: s.completeness.complete,
                warnings: s.completeness.warnings.len(),
                source_changed: s.source_changed,
                missing: s.completeness.missing,
                identical: s.completeness.identical,
                locale: s.locale,
                updated_at: e.updated_at,
            });
        }
    }
    Ok(out)
}

/// One cell of the matrix: live entities only (drafts apart).
#[derive(Debug, Default, Clone, Serialize)]
pub struct Cell {
    pub published: usize,
    pub complete: usize,
    pub total: usize,
    pub drafts: usize,
    pub source_changed: usize,
    pub seo_warnings: usize,
}

/// `group → locale → cell`.
pub fn summary(rows: &[Row]) -> Vec<(String, Vec<(String, Cell)>)> {
    let mut locales: Vec<String> = Vec::new();
    for r in rows {
        if !locales.contains(&r.locale) {
            locales.push(r.locale.clone());
        }
    }
    GROUPS
        .iter()
        .map(|g| {
            let cells = locales
                .iter()
                .map(|l| {
                    let mut c = Cell::default();
                    for r in rows.iter().filter(|r| r.group == *g && &r.locale == l) {
                        if !r.live {
                            c.drafts += 1;
                            continue;
                        }
                        c.total += 1;
                        c.complete += usize::from(r.complete);
                        c.published += usize::from(r.published);
                        c.source_changed += usize::from(r.source_changed);
                        c.seo_warnings += usize::from(r.warnings > 0);
                    }
                    (l.clone(), c)
                })
                .collect();
            ((*g).to_string(), cells)
        })
        .collect()
}

#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    pub locale: Option<String>,
    #[serde(rename = "type")]
    pub group: Option<String>,
    pub state: Option<State>,
    /// Only entities live in the default language.
    pub live: Option<bool>,
    pub q: Option<String>,
    /// `name` (default), `updated`, `state`, `missing`.
    pub sort: Option<String>,
    pub page: Option<usize>,
    pub per_page: Option<usize>,
}

/// The rows to work on (not `Ok`), filtered and sorted.
pub fn missing<'a>(rows: &'a [Row], f: &Filter) -> Vec<&'a Row> {
    let q =
        f.q.as_deref()
            .map(str::to_lowercase)
            .filter(|s| !s.trim().is_empty());
    let mut out: Vec<&Row> = rows
        .iter()
        .filter(|r| r.state != State::Ok)
        .filter(|r| f.locale.as_ref().is_none_or(|l| &r.locale == l))
        .filter(|r| f.group.as_ref().is_none_or(|g| &r.group == g))
        .filter(|r| f.state.is_none_or(|s| r.state == s))
        .filter(|r| f.live.is_none_or(|live| r.live == live))
        .filter(|r| q.as_ref().is_none_or(|q| r.name.to_lowercase().contains(q)))
        .collect();
    match f.sort.as_deref() {
        Some("updated") => out.sort_by_key(|r| std::cmp::Reverse(r.updated_at)),
        Some("state") => {
            out.sort_by(|a, b| (a.state as u8, &a.name).cmp(&(b.state as u8, &b.name)))
        }
        Some("missing") => out.sort_by(|a, b| {
            b.missing
                .len()
                .cmp(&a.missing.len())
                .then(a.name.cmp(&b.name))
        }),
        _ => out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.locale.cmp(&b.locale))
        }),
    }
    out
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', ';']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// The list as CSV (French headers, for the owner or a translator).
pub fn csv(rows: &[&Row]) -> String {
    let mut out =
        String::from("type,nom,langue,etat,champs_manquants,visible_en_fr,mis_a_jour,id\n");
    for r in rows {
        let missing: Vec<&str> = r.missing.iter().map(|m| m.label.as_str()).collect();
        let state = serde_json::to_value(r.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        out.push_str(
            &[
                csv_field(&r.group),
                csv_field(&r.name),
                csv_field(&r.locale),
                state,
                csv_field(&missing.join(" | ")),
                if r.live { "oui".into() } else { "non".into() },
                r.updated_at.to_rfc3339(),
                r.id.to_string(),
            ]
            .join(","),
        );
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, locale: &str, state: State, live: bool) -> Row {
        Row {
            group: "activity".into(),
            entity: EntityType::Product,
            id: Uuid::nil(),
            name: name.into(),
            live,
            locale: locale.into(),
            strict: true,
            published: state == State::Ok,
            complete: !matches!(state, State::Missing | State::Incomplete),
            state,
            missing: vec![],
            identical: vec![],
            warnings: 0,
            source_changed: false,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn the_list_leaves_out_what_is_done_and_filters() {
        let rows = vec![
            row("Quad", "es", State::Incomplete, true),
            row("Quad", "de", State::Missing, true),
            row("Balade", "es", State::Ok, true),
            row("Brouillon", "es", State::Missing, false),
        ];
        let all = missing(&rows, &Filter::default());
        assert_eq!(all.len(), 3);
        let es_live = missing(
            &rows,
            &Filter {
                locale: Some("es".into()),
                live: Some(true),
                ..Default::default()
            },
        );
        assert_eq!(
            es_live.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["Quad"]
        );
        let s = summary(&rows);
        let activity = &s.iter().find(|(g, _)| g == "activity").unwrap().1;
        let es = &activity.iter().find(|(l, _)| l == "es").unwrap().1;
        assert_eq!(
            (es.published, es.complete, es.total, es.drafts),
            (1, 1, 2, 1)
        );
        assert!(csv(&all).starts_with("type,nom,langue"));
        assert_eq!(csv_field("a, \"b\""), "\"a, \"\"b\"\"\"");
    }
}
