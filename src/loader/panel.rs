//! Pages and widgets modules add to the web panel.
//!
//! A module describes its interface as data: a tree of components such as text, stats,
//! tables, charts, buttons, and forms. The server keeps only known components and fields,
//! clips their sizes, and the panel draws them itself with every value escaped, so no markup
//! or script of a module reaches the page. Buttons and forms call `M.on_panel` of the module.
//!
//! ```lua
//! M.panel = { title = "Prices", icon = "chart", render = "page", widget = "card", refresh = 30 }
//! function M.page(ctx) return { { type = "stat", label = "BTC", value = "97 000" } } end
//! function M.on_panel(ctx, action, values) return { toast = "Saved", refresh = true } end
//! ```

use std::sync::Arc;

use anyhow::{Context as _, Result};
use mlua::{Function, Table};
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::{budget, clean_lua_error, context::Ctx, Account, Loader};

/// A sandboxed module needs this permission to show anything in the panel.
pub const PERMISSION: &str = "panel.ui";
/// Shortest automatic refresh of a page or widget.
const MIN_REFRESH: u64 = 5;
/// Components one render may return, nested ones included.
const MAX_NODES: usize = 1500;
const MAX_DEPTH: usize = 6;
const MAX_TEXT: usize = 4000;
const MAX_LABEL: usize = 200;
const MAX_ROWS: usize = 500;
const MAX_COLUMNS: usize = 20;
const MAX_POINTS: usize = 500;
const MAX_SERIES: usize = 8;
const MAX_FIELDS: usize = 30;
const MAX_OPTIONS: usize = 100;

/// What a module adds to the panel, from `M.panel`.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PanelSpec {
    pub title: String,
    pub icon: String,
    /// Seconds between automatic refreshes; 0 for none.
    pub refresh: u64,
    /// Name of the function that renders the page, if the module has one.
    #[serde(skip)]
    pub render: Option<String>,
    /// Name of the function that renders the Overview widget, if the module has one.
    #[serde(skip)]
    pub widget: Option<String>,
    pub page: bool,
    pub has_widget: bool,
}

pub fn read(module: &str, table: &Table) -> Option<PanelSpec> {
    let panel = table.get::<Table>("panel").ok()?;
    let render = panel.get::<Option<String>>("render").ok().flatten();
    let widget = panel.get::<Option<String>>("widget").ok().flatten();
    if render.is_none() && widget.is_none() {
        tracing::warn!("module '{module}': M.panel needs `render`, `widget`, or both");
        return None;
    }
    let title = panel
        .get::<Option<String>>("title")
        .ok()
        .flatten()
        .map(|title| clip(&title, 40))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| module.to_string());
    let icon = panel
        .get::<Option<String>>("icon")
        .ok()
        .flatten()
        .filter(|icon| {
            icon.len() <= 32 && icon.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        .unwrap_or_else(|| "grid".to_string());
    let refresh = panel
        .get::<Option<u64>>("refresh")
        .ok()
        .flatten()
        .filter(|seconds| *seconds > 0)
        .map_or(0, |seconds| seconds.max(MIN_REFRESH));
    Some(PanelSpec {
        title,
        icon,
        refresh,
        page: render.is_some(),
        has_widget: widget.is_some(),
        render,
        widget,
    })
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn text_of(value: Option<&Value>, max: usize) -> Option<String> {
    match value? {
        Value::String(text) => Some(clip(text, max)),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// One of `allowed`, or the first one.
fn choice(value: Option<&Value>, allowed: &[&str]) -> String {
    value
        .and_then(Value::as_str)
        .filter(|v| allowed.contains(v))
        .unwrap_or(allowed[0])
        .to_string()
}

/// Keeps what the panel can draw. `budget` counts the components left.
pub fn sanitize(value: &Value) -> Value {
    let mut budget = MAX_NODES;
    Value::Array(components(value, 0, &mut budget))
}

fn components(value: &Value, depth: usize, budget: &mut usize) -> Vec<Value> {
    if depth > MAX_DEPTH {
        return Vec::new();
    }
    let items: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![value],
        Value::String(_) | Value::Number(_) => vec![value],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in items {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        if let Some(clean) = component(item, depth, budget) {
            out.push(clean);
        }
    }
    out
}

fn component(value: &Value, depth: usize, budget: &mut usize) -> Option<Value> {
    // A bare string is a line of text.
    if let Some(text) = text_of(Some(value), MAX_TEXT).filter(|_| !value.is_object()) {
        return Some(json!({ "type": "text", "text": text }));
    }
    let map = value.as_object()?;
    let get = |key: &str| map.get(key);
    let kind = get("type").and_then(Value::as_str)?;
    let clean = match kind {
        "text" => json!({
            "type": "text",
            "text": text_of(get("text"), MAX_TEXT)?,
            "style": choice(get("style"), &["normal", "muted", "mono", "bold"]),
        }),
        "heading" => json!({ "type": "heading", "text": text_of(get("text"), MAX_LABEL)? }),
        "stat" => json!({
            "type": "stat",
            "label": text_of(get("label"), MAX_LABEL).unwrap_or_default(),
            "value": text_of(get("value"), MAX_LABEL).unwrap_or_default(),
            "hint": text_of(get("hint"), MAX_LABEL),
        }),
        "stats" => {
            let items = get("items")
                .and_then(Value::as_array)?
                .iter()
                .take(12)
                .filter_map(|item| {
                    let item = item.as_object()?;
                    Some(json!({
                        "label": text_of(item.get("label"), MAX_LABEL).unwrap_or_default(),
                        "value": text_of(item.get("value"), MAX_LABEL).unwrap_or_default(),
                        "hint": text_of(item.get("hint"), MAX_LABEL),
                    }))
                })
                .collect::<Vec<_>>();
            json!({ "type": "stats", "items": items })
        }
        "table" => {
            let columns = get("columns")
                .and_then(Value::as_array)
                .map(|cols| {
                    cols.iter()
                        .take(MAX_COLUMNS)
                        .map(|c| text_of(Some(c), MAX_LABEL).unwrap_or_default())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let rows = get("rows")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .take(MAX_ROWS)
                        .filter_map(Value::as_array)
                        .map(|row| {
                            row.iter()
                                .take(MAX_COLUMNS)
                                .map(|cell| text_of(Some(cell), MAX_LABEL).unwrap_or_default())
                                .collect::<Vec<_>>()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            json!({ "type": "table", "columns": columns, "rows": rows })
        }
        "list" => {
            let items = get("items")
                .and_then(Value::as_array)?
                .iter()
                .take(MAX_ROWS)
                .filter_map(|item| text_of(Some(item), MAX_TEXT))
                .collect::<Vec<_>>();
            json!({ "type": "list", "items": items })
        }
        "button" => json!({
            "type": "button",
            "label": text_of(get("label"), MAX_LABEL)?,
            "action": action_name(get("action"))?,
            "style": choice(get("style"), &["normal", "primary", "danger"]),
            "confirm": text_of(get("confirm"), MAX_LABEL),
        }),
        "form" => {
            let fields = get("fields")
                .and_then(Value::as_array)?
                .iter()
                .take(MAX_FIELDS)
                .filter_map(field)
                .collect::<Vec<_>>();
            json!({
                "type": "form",
                "fields": fields,
                "submit": text_of(get("submit"), MAX_LABEL).unwrap_or_else(|| "Save".to_string()),
                "action": action_name(get("action"))?,
            })
        }
        "chart" => {
            let labels = get("labels")
                .and_then(Value::as_array)
                .map(|labels| {
                    labels
                        .iter()
                        .take(MAX_POINTS)
                        .map(|l| text_of(Some(l), 40).unwrap_or_default())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let series = get("series")
                .and_then(Value::as_array)?
                .iter()
                .take(MAX_SERIES)
                .filter_map(|series| {
                    let series = series.as_object()?;
                    let values = series
                        .get("values")?
                        .as_array()?
                        .iter()
                        .take(MAX_POINTS)
                        .map(|v| v.as_f64().filter(|f| f.is_finite()).unwrap_or(0.0))
                        .collect::<Vec<_>>();
                    Some(json!({
                        "name": text_of(series.get("name"), 60).unwrap_or_default(),
                        "values": values,
                    }))
                })
                .collect::<Vec<_>>();
            json!({
                "type": "chart",
                "kind": choice(get("kind"), &["line", "bar"]),
                "labels": labels,
                "series": series,
            })
        }
        "progress" => json!({
            "type": "progress",
            "label": text_of(get("label"), MAX_LABEL).unwrap_or_default(),
            "value": get("value").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0),
        }),
        "alert" => json!({
            "type": "alert",
            "text": text_of(get("text"), MAX_TEXT)?,
            "kind": choice(get("kind"), &["info", "ok", "warn", "error"]),
        }),
        "code" => json!({ "type": "code", "text": text_of(get("text"), 20_000)? }),
        "divider" => json!({ "type": "divider" }),
        "link" => {
            let url = text_of(get("url"), 2000)?;
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return None;
            }
            json!({ "type": "link", "text": text_of(get("text"), MAX_LABEL).unwrap_or_else(|| url.clone()), "url": url })
        }
        "row" | "card" => {
            let children = components(get("children").unwrap_or(&Value::Null), depth + 1, budget);
            let mut node = Map::new();
            node.insert("type".into(), json!(kind));
            node.insert("children".into(), Value::Array(children));
            if kind == "card" {
                node.insert("title".into(), json!(text_of(get("title"), MAX_LABEL)));
            }
            Value::Object(node)
        }
        _ => return None,
    };
    Some(strip_nulls(clean))
}

fn action_name(value: Option<&Value>) -> Option<String> {
    let name = value?.as_str()?;
    (!name.is_empty() && name.len() <= 64).then(|| name.to_string())
}

fn field(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let name = map.get("name")?.as_str()?;
    if name.is_empty() || name.len() > 64 {
        return None;
    }
    let kind = choice(
        map.get("type"),
        &["text", "number", "textarea", "select", "checkbox"],
    );
    let options = map.get("options").and_then(Value::as_array).map(|options| {
        options
            .iter()
            .take(MAX_OPTIONS)
            .filter_map(|option| match option {
                Value::Object(o) => Some(json!({
                    "value": text_of(o.get("value"), MAX_LABEL)?,
                    "label": text_of(o.get("label").or(o.get("value")), MAX_LABEL)?,
                })),
                other => {
                    let text = text_of(Some(other), MAX_LABEL)?;
                    Some(json!({ "value": text, "label": text }))
                }
            })
            .collect::<Vec<_>>()
    });
    let value = match kind.as_str() {
        "checkbox" => json!(map.get("value").and_then(Value::as_bool).unwrap_or(false)),
        _ => json!(text_of(map.get("value"), MAX_TEXT).unwrap_or_default()),
    };
    Some(strip_nulls(json!({
        "name": name,
        "type": kind,
        "label": text_of(map.get("label"), MAX_LABEL).unwrap_or_else(|| name.to_string()),
        "value": value,
        "options": options,
        "placeholder": text_of(map.get("placeholder"), MAX_LABEL),
    })))
}

fn strip_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            Value::Object(map.into_iter().filter(|(_, v)| !v.is_null()).collect())
        }
        other => other,
    }
}

/// What `M.on_panel` may answer: a message to show and whether to render again.
pub fn action_result(value: &Value) -> Value {
    let map = value.as_object();
    let text = |key: &str| map.and_then(|m| text_of(m.get(key), MAX_LABEL));
    strip_nulls(json!({
        "toast": text("toast"),
        "error": text("error"),
        "refresh": map.and_then(|m| m.get("refresh")).and_then(Value::as_bool).unwrap_or(true),
    }))
}

impl Loader {
    /// A module that may show `kind` (`page` or `widget`) in the panel, with its renderer.
    async fn panel_parts(
        &self,
        module: &str,
    ) -> Result<(super::manifest::ModuleManifest, Table, mlua::Lua, PanelSpec)> {
        let disabled = crate::core_settings::disabled_modules(&self.services.db).await;
        if disabled.iter().any(|name| name == module) {
            anyhow::bail!("module '{module}' is disabled");
        }
        let modules = self.modules.read().await;
        let entry = modules
            .get(module)
            .with_context(|| format!("module '{module}' is not loaded"))?;
        let spec = entry
            .panel
            .clone()
            .with_context(|| format!("module '{module}' has no panel"))?;
        if !panel_allowed(&entry.manifest) {
            anyhow::bail!("module '{module}' needs the permission '{PERMISSION}' to show a panel");
        }
        Ok((
            entry.manifest.clone(),
            entry.table.clone(),
            entry.lua.clone(),
            spec,
        ))
    }

    async fn panel_ctx(
        self: &Arc<Self>,
        manifest: &super::manifest::ModuleManifest,
    ) -> Result<Ctx> {
        let mut accounts = self.services.accounts.list().await;
        accounts.sort_by(|a, b| a.session_file.cmp(&b.session_file));
        let handle = accounts
            .into_iter()
            .next()
            .context("no Telegram account is connected")?;
        let account = Account {
            client: handle.client.clone(),
            session_file: handle.session_file.clone(),
            own_user_id: Arc::new(tokio::sync::OnceCell::new()),
        };
        Ok(Ctx::new(Arc::clone(self), &account, manifest))
    }

    /// Renders the page (`widget` false) or the Overview widget of a module.
    pub async fn panel_render(self: &Arc<Self>, module: &str, widget: bool) -> Result<Value> {
        let (manifest, table, lua, spec) = self.panel_parts(module).await?;
        let name = if widget { spec.widget } else { spec.render }.with_context(|| {
            format!(
                "module '{module}' has no panel {}",
                if widget { "widget" } else { "page" }
            )
        })?;
        let function = table
            .get::<Function>(name.as_str())
            .with_context(|| format!("'{name}' of module '{module}' is not a function"))?;
        let ctx = self.panel_ctx(&manifest).await?;
        let call = function.call_async::<mlua::Value>(ctx);
        let started = std::time::Instant::now();
        let (result, cpu) = budget::measured(budget::limit_for(manifest.trusted), call).await;
        let error = result.as_ref().err().map(clean_lua_error);
        self.after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
            .await;
        let value = result.map_err(|e| anyhow::anyhow!("{module}: {}", clean_lua_error(&e)))?;
        Ok(sanitize(&super::context::lua_to_json(&lua, value)?))
    }

    /// Runs a button or form of a module page through `M.on_panel(ctx, action, values)`.
    pub async fn panel_action(
        self: &Arc<Self>,
        module: &str,
        action: &str,
        values: Value,
    ) -> Result<Value> {
        let (manifest, table, lua, _) = self.panel_parts(module).await?;
        let function = table
            .get::<Function>("on_panel")
            .with_context(|| format!("module '{module}' has no on_panel"))?;
        let ctx = self.panel_ctx(&manifest).await?;
        let values = super::to_lua(&lua, &values)?;
        let call = function.call_async::<mlua::Value>((ctx, action.to_string(), values));
        let started = std::time::Instant::now();
        let (result, cpu) = budget::measured(budget::limit_for(manifest.trusted), call).await;
        let error = result.as_ref().err().map(clean_lua_error);
        self.after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
            .await;
        let value = result.map_err(|e| anyhow::anyhow!("{module}: {}", clean_lua_error(&e)))?;
        Ok(action_result(&super::context::lua_to_json(&lua, value)?))
    }

    /// Modules with an Overview widget they may show, by name and title.
    pub async fn panel_widgets(&self) -> Vec<(String, String)> {
        let disabled = crate::core_settings::disabled_modules(&self.services.db).await;
        let modules = self.modules.read().await;
        let mut widgets = modules
            .iter()
            .filter(|(name, module)| {
                !disabled.contains(name)
                    && panel_allowed(&module.manifest)
                    && module.panel.as_ref().is_some_and(|p| p.has_widget)
            })
            .map(|(name, module)| {
                (
                    name.clone(),
                    module
                        .panel
                        .as_ref()
                        .map(|p| p.title.clone())
                        .unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        widgets.sort();
        widgets
    }
}

pub fn panel_allowed(manifest: &super::manifest::ModuleManifest) -> bool {
    manifest.trusted || manifest.permissions.iter().any(|p| p == PERMISSION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_components_and_fields_survive() {
        let input = json!([
            "plain line",
            { "type": "text", "text": "<script>alert(1)</script>", "style": "evil", "onclick": "x" },
            { "type": "iframe", "src": "https://evil" },
            { "type": "link", "text": "go", "url": "javascript:alert(1)" },
            { "type": "link", "text": "docs", "url": "https://example.com" },
            { "type": "button", "label": "Run", "action": "run", "style": "danger" },
            { "type": "button", "label": "No action" },
            { "type": "card", "title": "Box", "children": [ { "type": "stat", "label": "n", "value": 5 } ] },
            { "type": "progress", "value": 7 },
            { "type": "form", "action": "save", "fields": [
                { "name": "city", "type": "text", "value": "Berlin" },
                { "name": "unit", "type": "select", "options": [ "C", { "value": "F", "label": "Fahrenheit" } ] },
                { "type": "text" }
            ] }
        ]);
        let clean = sanitize(&input);
        let items = clean.as_array().unwrap();
        let kinds = items
            .iter()
            .map(|i| i["type"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            vec!["text", "text", "link", "button", "card", "progress", "form"]
        );
        assert_eq!(
            items[1]["text"], "<script>alert(1)</script>",
            "kept as text, escaped by the panel"
        );
        assert_eq!(items[1]["style"], "normal");
        assert!(items[1].get("onclick").is_none());
        assert_eq!(items[2]["url"], "https://example.com");
        assert_eq!(items[4]["children"][0]["value"], "5");
        assert_eq!(items[5]["value"], 1.0);
        assert_eq!(items[6]["fields"].as_array().unwrap().len(), 2);
        assert_eq!(items[6]["fields"][1]["options"][1]["label"], "Fahrenheit");
    }

    #[test]
    fn size_and_depth_are_limited() {
        let many = Value::Array(
            (0..5000)
                .map(|i| json!({ "type": "text", "text": i.to_string() }))
                .collect(),
        );
        assert_eq!(sanitize(&many).as_array().unwrap().len(), MAX_NODES);
        let mut deep = json!({ "type": "text", "text": "bottom" });
        for _ in 0..20 {
            deep = json!({ "type": "row", "children": [deep] });
        }
        let clean = sanitize(&deep).to_string();
        assert!(!clean.contains("bottom"));
        let long = sanitize(&json!({ "type": "heading", "text": "x".repeat(10_000) }));
        assert_eq!(long[0]["text"].as_str().unwrap().len(), MAX_LABEL);
    }

    #[test]
    fn panel_specs_are_read() {
        let lua = mlua::Lua::new();
        let table: Table = lua
            .load(r#"return { panel = { title = "Prices", icon = "chart", render = "page", refresh = 1 } }"#)
            .eval()
            .unwrap();
        let spec = read("m", &table).unwrap();
        assert_eq!(spec.title, "Prices");
        assert_eq!(spec.refresh, MIN_REFRESH);
        assert!(spec.page && !spec.has_widget);
        let bare: Table = lua
            .load(r#"return { panel = { title = "x" } }"#)
            .eval()
            .unwrap();
        assert!(read("m", &bare).is_none());
        let bad_icon: Table = lua
            .load(r#"return { panel = { widget = "w", icon = "<svg>" } }"#)
            .eval()
            .unwrap();
        assert_eq!(read("m", &bad_icon).unwrap().icon, "grid");
        assert_eq!(action_result(&json!({ "toast": "Saved" }))["refresh"], true);
    }
}
