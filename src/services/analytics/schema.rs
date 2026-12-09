//! The analytics event schema: `analytics/events.json` is the one source. It is read here at
//! start-up (validation of the collected events) and generates three files, kept in step by the
//! test at the bottom:
//!
//! - `src/services/analytics/events_gen.rs`: the Rust enum of event names;
//! - `../front/app/utils/analytics-events.ts`: the TypeScript names and per-event properties;
//! - `docs/analytics/events.md`: the event list.
//!
//! After editing the JSON: `UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema`.

use std::{collections::BTreeMap, sync::LazyLock};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::clean;

pub const SOURCE: &str = include_str!("../../../analytics/events.json");

#[derive(Debug, Deserialize)]
pub struct Schema {
    pub version: u32,
    pub types: BTreeMap<String, String>,
    pub groups: BTreeMap<String, BTreeMap<String, PropType>>,
    pub events: Vec<EventDef>,
}

#[derive(Debug, Deserialize)]
pub struct EventDef {
    pub name: String,
    pub group: String,
    pub description: String,
    #[serde(rename = "where")]
    pub emitted: String,
    /// Funnels the event belongs to, with its step there (`null`: in the funnel, not a step).
    #[serde(default)]
    pub funnels: BTreeMap<Funnel, Option<i16>>,
    /// The step is reached only when these properties have these values.
    #[serde(default)]
    pub step_when: BTreeMap<String, Value>,
    /// `required` | `optional`: the event carries a product (`item_id`, `item_kind`…).
    #[serde(default)]
    pub item: Option<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub props: BTreeMap<String, PropType>,
    #[serde(default)]
    pub required: Vec<String>,
    /// Written by the API only (conversions): a copy sent by a browser is not stored.
    #[serde(default)]
    pub server_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Funnel {
    Booking,
    Shop,
}

impl Funnel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Booking => "booking",
            Self::Shop => "shop",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "booking" => Some(Self::Booking),
            "shop" => Some(Self::Shop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PropType {
    Int,
    Bool,
    Code,
    Route,
    Label,
    Text,
    Date,
    Uuid,
    Weekday,
}

impl PropType {
    fn ts(self) -> &'static str {
        match self {
            Self::Int | Self::Weekday => "number",
            Self::Bool => "boolean",
            _ => "string",
        }
    }
    fn code(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Code => "code",
            Self::Route => "route",
            Self::Label => "label",
            Self::Text => "text",
            Self::Date => "date",
            Self::Uuid => "uuid",
            Self::Weekday => "weekday",
        }
    }

    /// The value cleaned for storage, or `None` when it does not fit the type.
    pub fn clean(self, v: &Value) -> Option<Value> {
        match self {
            Self::Int => v
                .as_i64()
                .filter(|n| (0..=1_000_000_000).contains(n))
                .map(Value::from),
            Self::Weekday => v.as_i64().filter(|n| (1..=7).contains(n)).map(Value::from),
            Self::Bool => v.as_bool().map(Value::from),
            Self::Code => v
                .as_str()
                .filter(|s| {
                    (1..=48).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .map(Value::from),
            Self::Route => v
                .as_str()
                .filter(|s| {
                    (1..=80).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                })
                .map(Value::from),
            Self::Label => v.as_str().and_then(clean::label).map(Value::from),
            Self::Text => v.as_str().and_then(clean::text).map(Value::from),
            Self::Date => v
                .as_str()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .map(|d| Value::from(d.to_string())),
            Self::Uuid => v
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .map(|u| Value::from(u.to_string())),
        }
    }
}

pub static SCHEMA: LazyLock<Schema> =
    LazyLock::new(|| serde_json::from_str(SOURCE).expect("analytics/events.json is valid"));

impl Schema {
    pub fn event(&self, name: &str) -> Option<&EventDef> {
        self.events.iter().find(|e| e.name == name)
    }
}

impl EventDef {
    /// Every property the event may carry (its own and its groups').
    pub fn all_props(&self) -> BTreeMap<&str, PropType> {
        let mut out: BTreeMap<&str, PropType> = BTreeMap::new();
        for g in &self.include {
            if let Some(group) = SCHEMA.groups.get(g) {
                out.extend(group.iter().map(|(k, t)| (k.as_str(), *t)));
            }
        }
        out.extend(self.props.iter().map(|(k, t)| (k.as_str(), *t)));
        out
    }

    /// The funnel of an event: the one the client named among the event's funnels, or the only
    /// one it has.
    pub fn funnel(&self, asked: Option<&str>) -> Option<Funnel> {
        match asked.and_then(Funnel::parse) {
            Some(f) if self.funnels.contains_key(&f) => Some(f),
            Some(_) => None,
            None if self.funnels.len() == 1 => self.funnels.keys().next().copied(),
            None => None,
        }
    }

    /// The funnel step the event reaches, given its cleaned properties.
    pub fn step(&self, funnel: Option<Funnel>, props: &Map<String, Value>) -> Option<i16> {
        let step = (*self.funnels.get(&funnel?)?)?;
        let ok = self
            .step_when
            .iter()
            .all(|(k, v)| props.get(k).is_some_and(|p| p == v));
        ok.then_some(step)
    }

    /// Cleans the properties: unknown or ill-typed ones are dropped (counted in the result).
    /// `None` when a required property is missing.
    pub fn clean_props(&self, raw: &Map<String, Value>) -> Option<(Map<String, Value>, usize)> {
        let allowed = self.all_props();
        let mut out = Map::new();
        let mut dropped = 0;
        for (k, v) in raw {
            match allowed.get(k.as_str()).and_then(|t| t.clean(v)) {
                Some(clean) => {
                    out.insert(k.clone(), clean);
                }
                None => dropped += 1,
            }
        }
        self.required
            .iter()
            .all(|r| out.contains_key(r))
            .then_some((out, dropped))
    }
}

// ---- Generation ---------------------------------------------------------------------------------

fn pascal(name: &str) -> String {
    name.split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect()
}

pub fn render_rust(s: &Schema) -> String {
    let mut o = String::from(
        "// @generated from analytics/events.json by services::analytics::schema: do not edit.\n\
         // UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema\n\n\
         /// Every analytics event, by its GA4-style name.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]\n\
         pub enum EventName {\n",
    );
    for e in &s.events {
        o += &format!("    {},\n", pascal(&e.name));
    }
    o += "}\n\nimpl EventName {\n    pub const ALL: &'static [EventName] = &[\n";
    for e in &s.events {
        o += &format!("        Self::{},\n", pascal(&e.name));
    }
    o += "    ];\n\n    pub fn as_str(self) -> &'static str {\n        match self {\n";
    for e in &s.events {
        o += &format!("            Self::{} => \"{}\",\n", pascal(&e.name), e.name);
    }
    o += "        }\n    }\n\n    pub fn parse(name: &str) -> Option<Self> {\n        match name {\n";
    for e in &s.events {
        o += &format!(
            "            \"{}\" => Some(Self::{}),\n",
            e.name,
            pascal(&e.name)
        );
    }
    o += "            _ => None,\n        }\n    }\n}\n";
    o
}

pub fn render_ts(s: &Schema) -> String {
    let mut o = String::from(
        "// @generated from back/analytics/events.json: do not edit.\n\
         // In back/: UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema\n\n\
         export type AnalyticsFunnel = 'booking' | 'shop'\n\
         export type AnalyticsItemKind = 'accommodation' | 'activity' | 'package' | 'extra' | 'shop_product'\n\n\
         /** The product an event is about (columns of the event store). */\n\
         export interface AnalyticsItem {\n  item_id: string\n  item_kind?: AnalyticsItemKind\n  item_category?: string\n  value_minor?: number\n  currency?: string\n}\n\n",
    );
    for (g, props) in &s.groups {
        o += &format!("export interface {} {{\n", pascal(g));
        for (k, t) in props {
            o += &format!("  {k}?: {}\n", t.ts());
        }
        o += "}\n\n";
    }
    o += "/** The properties of each event (flat: product, funnel and event properties). */\nexport interface AnalyticsEvents {\n";
    for e in &s.events {
        let mut parts: Vec<String> = Vec::new();
        let mut fields = Vec::new();
        match e.funnels.len() {
            0 => {}
            1 => fields.push(format!(
                "funnel?: '{}'",
                e.funnels.keys().next().map_or("booking", |f| f.as_str())
            )),
            _ => {
                let names: Vec<String> = e
                    .funnels
                    .keys()
                    .map(|f| format!("'{}'", f.as_str()))
                    .collect();
                fields.push(format!("funnel: {}", names.join(" | ")));
            }
        }
        for (k, t) in &e.props {
            let opt = if e.required.contains(k) { "" } else { "?" };
            fields.push(format!("{k}{opt}: {}", t.ts()));
        }
        if !fields.is_empty() {
            parts.push(format!("{{ {} }}", fields.join(", ")));
        }
        match e.item.as_deref() {
            Some("required") => parts.push("AnalyticsItem".into()),
            Some(_) => parts.push("Partial<AnalyticsItem>".into()),
            None => {}
        }
        parts.extend(e.include.iter().map(|g| pascal(g)));
        if parts.is_empty() {
            parts.push("Record<string, never>".into());
        }
        o += &format!("  {}: {}\n", e.name, parts.join(" & "));
    }
    o += "}\n\nexport type AnalyticsEventName = keyof AnalyticsEvents\n\n";
    o += "/** Recorded by the API when the payment or order is confirmed: never stored from a browser. */\nexport const SERVER_ONLY_EVENTS: readonly AnalyticsEventName[] = [";
    let server: Vec<String> = s
        .events
        .iter()
        .filter(|e| e.server_only)
        .map(|e| format!("'{}'", e.name))
        .collect();
    o += &server.join(", ");
    o += "]\n";
    o
}

pub fn render_md(s: &Schema) -> String {
    let mut o = String::from(
        "<!-- @generated from analytics/events.json: do not edit. UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema -->\n\
         # Analytics events\n\n\
         Every event the site records, generated from `back/analytics/events.json` (the one source of the\n\
         TypeScript and Rust types). Names follow GA4's recommended events where one exists.\n\n\
         - **Level**: every browser event is recorded at Level A (anonymous, no identifier on the device)\n  \
         or Level B (analytics accepted); \"server\" events are written by the API only.\n\
         - **Funnel step**: `booking 2` = step 2 of the booking funnel; `booking` alone = part of the\n  \
         funnel's detail, not a step.\n\
         - Every event also has the page (`route_name`, cleaned `path`), locale, device class, browser\n  \
         and OS family, country, channel and UTM parameters, derived by the collector.\n\n\
         ## Property types\n\n| Type | Meaning |\n|---|---|\n",
    );
    for (k, v) in &s.types {
        o += &format!("| `{k}` | {v} |\n");
    }
    for (g, props) in &s.groups {
        o += &format!("\n## Group `{g}`\n\n");
        let list: Vec<String> = props
            .iter()
            .map(|(k, t)| format!("`{k}` ({})", t.code()))
            .collect();
        o += &list.join(", ");
        o += "\n";
    }
    o += "\n## Events\n\n| Event | Level | Funnel step | Product | Properties | Emitted in | Meaning |\n|---|---|---|---|---|---|---|\n";
    for e in &s.events {
        let level = if e.server_only { "server" } else { "A, B" };
        let funnels: Vec<String> = e
            .funnels
            .iter()
            .map(|(f, st)| match st {
                Some(n) => format!("{} {n}", f.as_str()),
                None => f.as_str().to_string(),
            })
            .collect();
        let mut props: Vec<String> = e
            .props
            .iter()
            .map(|(k, t)| {
                let req = if e.required.contains(k) { "*" } else { "" };
                format!("`{k}`{req} ({})", t.code())
            })
            .collect();
        props.extend(e.include.iter().map(|g| format!("group `{g}`")));
        if !e.step_when.is_empty() {
            let cond: Vec<String> = e
                .step_when
                .iter()
                .map(|(k, v)| format!("{k} = {v}"))
                .collect();
            props.push(format!("step when {}", cond.join(", ")));
        }
        o += &format!(
            "| `{}` | {level} | {} | {} | {} | {} | {} |\n",
            e.name,
            funnels.join(", "),
            e.item.as_deref().unwrap_or(""),
            props.join(", "),
            e.emitted.replace('|', "/"),
            e.description.replace('|', "/"),
        );
    }
    o += "\n`*` = required. Unknown events and properties are dropped by the collector and counted.\n";
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(path: &str, want: String) {
        let full = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        if std::env::var_os("UPDATE_ANALYTICS_EVENTS").is_some() {
            if let Some(dir) = full.parent() {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(&full, &want).unwrap();
            return;
        }
        if path.starts_with("../front") && !full.parent().is_some_and(|d| d.is_dir()) {
            return; // the back end built on its own (Docker image)
        }
        let have = std::fs::read_to_string(&full).unwrap_or_default();
        assert!(
            have == want,
            "{path} is out of date with analytics/events.json: run UPDATE_ANALYTICS_EVENTS=1 cargo test --lib analytics::schema"
        );
    }

    #[test]
    fn generated_files_match_the_schema() {
        check("src/services/analytics/events_gen.rs", render_rust(&SCHEMA));
        check("../front/app/utils/analytics-events.ts", render_ts(&SCHEMA));
        check("docs/analytics/events.md", render_md(&SCHEMA));
    }

    #[test]
    fn the_rust_enum_lists_every_event_of_the_source() {
        use super::super::events_gen::EventName;
        let names: Vec<&str> = EventName::ALL.iter().map(|e| e.as_str()).collect();
        let source: Vec<&str> = SCHEMA.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, source);
        for e in EventName::ALL {
            assert_eq!(EventName::parse(e.as_str()), Some(*e));
        }
    }

    #[test]
    fn the_schema_is_consistent() {
        let mut seen = std::collections::HashSet::new();
        for e in &SCHEMA.events {
            assert!(seen.insert(&e.name), "duplicate event {}", e.name);
            assert!(
                e.include.iter().all(|g| SCHEMA.groups.contains_key(g)),
                "{}: unknown group",
                e.name
            );
            let props = e.all_props();
            assert!(
                e.required.iter().all(|r| props.contains_key(r.as_str())),
                "{}: a required property is not declared",
                e.name
            );
            assert!(
                e.step_when.keys().all(|k| props.contains_key(k.as_str())),
                "{}: step_when uses an undeclared property",
                e.name
            );
            assert!(
                e.funnels.values().flatten().all(|s| (1..=4).contains(s)),
                "{}: steps are 1 to 4",
                e.name
            );
        }
        // Each funnel has its four steps.
        for f in [Funnel::Booking, Funnel::Shop] {
            for step in 1..=4 {
                assert!(
                    SCHEMA
                        .events
                        .iter()
                        .any(|e| e.funnels.get(&f) == Some(&Some(step))),
                    "{f:?} step {step}"
                );
            }
        }
    }

    #[test]
    fn properties_are_cleaned_by_type_and_unknown_ones_dropped() {
        let ev = SCHEMA.event("availability_result").unwrap();
        let raw = serde_json::json!({
            "available": false, "reason": "sold_out", "nights": 2, "arrival_date": "2027-03-14",
            "arrival_weekday": 9, "email": "a@b.co", "party_size": -1
        });
        let (props, dropped) = ev.clean_props(raw.as_object().unwrap()).unwrap();
        assert_eq!(props["reason"], "sold_out");
        assert_eq!(props["nights"], 2);
        assert_eq!(props["arrival_date"], "2027-03-14");
        assert!(!props.contains_key("arrival_weekday") && !props.contains_key("email"));
        assert_eq!(dropped, 3);
        // `available` is required.
        assert!(ev.clean_props(&Map::new()).is_none());
        // The step: only an available answer reaches "Dates".
        assert_eq!(ev.step(Some(Funnel::Booking), &props), None);
        let ok = serde_json::json!({"available": true});
        let (p, _) = ev.clean_props(ok.as_object().unwrap()).unwrap();
        assert_eq!(ev.step(Some(Funnel::Booking), &p), Some(2));
        // Funnel: the only one, or the one asked among the event's own.
        assert_eq!(ev.funnel(None), Some(Funnel::Booking));
        let view = SCHEMA.event("view_item").unwrap();
        assert_eq!(view.funnel(None), None);
        assert_eq!(view.funnel(Some("shop")), Some(Funnel::Shop));
        assert_eq!(ev.funnel(Some("shop")), None);
        // A search term that looks like an email is not kept.
        let search = SCHEMA.event("search").unwrap();
        let raw = serde_json::json!({"search_term": "  Ahmed@Mail.com "});
        let (p, _) = search.clean_props(raw.as_object().unwrap()).unwrap();
        assert!(!p.contains_key("search_term"));
        let raw = serde_json::json!({"search_term": "  Bivouac   Dunes "});
        let (p, _) = search.clean_props(raw.as_object().unwrap()).unwrap();
        assert_eq!(p["search_term"], "bivouac dunes");
    }
}
