//! The module platform: calls between modules (`M.exports`, `ctx:call`), the event bus
//! (`ctx:emit`, `M.on_event`), timers that survive a restart (`ctx:after`), and database values
//! that expire.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use mlua::{Function, Table};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use tracing::warn;

use super::{budget, clean_lua_error, context::Ctx, Account, Loader};

/// Pending timers of all modules.
const TIMERS_KEY: &str = "core.module_timers";
/// Timers one module may have pending.
pub const MAX_TIMERS: usize = 100;
/// The longest delay of a timer.
pub const MAX_DELAY_SECONDS: u64 = 30 * 86_400;
/// A timer whose account stays away this long after it was due is dropped.
const STALE_SECONDS: i64 = 86_400;
/// How deep calls between modules may nest.
pub const MAX_CALL_DEPTH: u8 = 4;
/// Marks a database value that expires: `{ "$expires": <unix>, "value": ... }`.
const EXPIRES: &str = "$expires";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Timer {
    pub id: String,
    pub module: String,
    pub handler: String,
    /// Unix time in seconds.
    pub at: i64,
    #[serde(default)]
    pub data: Value,
    /// Session file of the account the timer runs on.
    pub account: String,
}

#[derive(Default)]
pub struct Timers {
    list: Mutex<Option<Vec<Timer>>>,
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A value that expires `ttl` seconds from now.
pub fn with_ttl(value: Value, ttl: u64) -> Value {
    serde_json::json!({ EXPIRES: now() + ttl as i64, "value": value })
}

/// The value itself, or `None` once it expired. Values without an expiry pass unchanged.
pub fn live_value(stored: Value, at: i64) -> Option<Value> {
    match stored {
        Value::Object(ref map) if map.len() == 2 && map.contains_key(EXPIRES) => {
            let expires = map.get(EXPIRES).and_then(Value::as_i64).unwrap_or(0);
            (expires > at).then(|| map.get("value").cloned().unwrap_or(Value::Null))
        }
        Value::Null => None,
        other => Some(other),
    }
}

/// The expiry of a stored value, if it has one.
pub fn expiry(stored: &Value) -> Option<i64> {
    match stored {
        Value::Object(map) if map.len() == 2 => map.get(EXPIRES).and_then(Value::as_i64),
        _ => None,
    }
}

impl Loader {
    async fn timers(&self) -> tokio::sync::MutexGuard<'_, Option<Vec<Timer>>> {
        let mut list = self.timers.list.lock().await;
        if list.is_none() {
            let stored = self.services.db.get(TIMERS_KEY).await;
            *list = Some(serde_json::from_value(stored).unwrap_or_default());
        }
        list
    }

    async fn save_timers(&self, timers: &[Timer]) -> Result<()> {
        self.services
            .db
            .set(TIMERS_KEY, serde_json::to_value(timers)?)
            .await
    }

    pub(crate) async fn add_timer(&self, timer: Timer) -> Result<String> {
        let mut guard = self.timers().await;
        let list = guard.get_or_insert_with(Vec::new);
        if list.iter().filter(|t| t.module == timer.module).count() >= MAX_TIMERS {
            anyhow::bail!("module '{}' already has {MAX_TIMERS} timers", timer.module);
        }
        let id = timer.id.clone();
        list.push(timer);
        self.save_timers(list).await?;
        Ok(id)
    }

    pub(crate) async fn cancel_timer(&self, module: &str, id: &str) -> Result<bool> {
        let mut guard = self.timers().await;
        let list = guard.get_or_insert_with(Vec::new);
        let before = list.len();
        list.retain(|t| !(t.module == module && t.id == id));
        let removed = list.len() != before;
        if removed {
            self.save_timers(list).await?;
        }
        Ok(removed)
    }

    pub(crate) async fn module_timers(&self, module: &str) -> Vec<Timer> {
        let guard = self.timers().await;
        guard
            .iter()
            .flatten()
            .filter(|t| t.module == module)
            .cloned()
            .collect()
    }

    /// Runs the timers that are due. A timer whose account is not connected waits for it.
    pub(crate) async fn fire_due_timers(self: &Arc<Self>) {
        let at = now();
        let due = {
            let mut guard = self.timers().await;
            let list = guard.get_or_insert_with(Vec::new);
            if !list.iter().any(|t| t.at <= at) {
                return;
            }
            let mut due = Vec::new();
            let mut kept = Vec::new();
            for timer in list.drain(..) {
                if timer.at > at {
                    kept.push(timer);
                } else if self
                    .services
                    .accounts
                    .by_session(&timer.account)
                    .await
                    .is_some()
                {
                    due.push(timer);
                } else if at - timer.at < STALE_SECONDS {
                    kept.push(timer);
                } else {
                    warn!(
                        "timer {} of module '{}' dropped: its account stayed away",
                        timer.id, timer.module
                    );
                }
            }
            *list = kept;
            if let Err(error) = self.save_timers(list).await {
                warn!("could not store timers: {error}");
            }
            due
        };
        for timer in due {
            if let Err(error) = self.run_timer(&timer).await {
                warn!("timer {} of module '{}': {error:#}", timer.id, timer.module);
            }
        }
    }

    async fn run_timer(self: &Arc<Self>, timer: &Timer) -> Result<()> {
        let disabled = crate::core_settings::disabled_modules(&self.services.db).await;
        if disabled.contains(&timer.module) {
            return Ok(());
        }
        let (manifest, table, lua) = self
            .module_parts(&timer.module)
            .await
            .with_context(|| format!("module '{}' is not loaded", timer.module))?;
        let function = table
            .get::<Function>(timer.handler.as_str())
            .with_context(|| format!("handler '{}' is not a function", timer.handler))?;
        let handle = self
            .services
            .accounts
            .by_session(&timer.account)
            .await
            .context("the account is not connected")?;
        let account = Account {
            client: handle.client.clone(),
            session_file: handle.session_file.clone(),
            own_user_id: Arc::new(tokio::sync::OnceCell::new()),
        };
        let ctx = Ctx::new(Arc::clone(self), &account, &manifest);
        let data = super::to_lua(&lua, &timer.data)?;
        let loader = Arc::clone(self);
        let handler = timer.handler.clone();
        tokio::spawn(async move {
            let call = function.call_async::<()>((ctx, data));
            let started = std::time::Instant::now();
            let (result, cpu) = budget::measured(budget::limit_for(manifest.trusted), call).await;
            let error = result.err().map(|e| clean_lua_error(&e));
            loader
                .after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
                .await;
            if let Some(message) = error {
                loader.services.runtime.record_error();
                warn!("module '{}' timer {handler}: {message}", manifest.name);
            }
        });
        Ok(())
    }

    /// Calls export `export` of module `target` with JSON arguments and returns its JSON
    /// result. The callee runs with its own permissions, on the caller's account and chat.
    pub(crate) async fn call_export(
        self: &Arc<Self>,
        account: Account,
        chat: Option<i64>,
        depth: u8,
        target: &str,
        export: &str,
        args: Vec<Value>,
    ) -> Result<Value> {
        let disabled = crate::core_settings::disabled_modules(&self.services.db).await;
        if disabled.iter().any(|name| name == target) {
            anyhow::bail!("module '{target}' is disabled");
        }
        let (manifest, table, lua) = self
            .module_parts(target)
            .await
            .with_context(|| format!("module '{target}' is not loaded"))?;
        let function = export_function(&table, export)
            .with_context(|| format!("module '{target}' does not export '{export}'"))?;
        let ctx = Ctx::new(Arc::clone(self), &account, &manifest)
            .with_chat(chat)
            .with_depth(depth);
        let mut values = Vec::with_capacity(args.len());
        for arg in &args {
            values.push(super::to_lua(&lua, arg)?);
        }
        let call = function.call_async::<mlua::Value>((ctx, mlua::Variadic::from_iter(values)));
        let started = std::time::Instant::now();
        let (result, cpu) = budget::measured(budget::limit_for(manifest.trusted), call).await;
        let error = result.as_ref().err().map(clean_lua_error);
        self.after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
            .await;
        let value = result.map_err(|e| anyhow::anyhow!("{}: {}", target, clean_lua_error(&e)))?;
        Ok(super::context::lua_to_json(&lua, value)?)
    }

    /// Delivers `name` with `data` to every enabled module whose `M.on_event` handles it.
    pub(crate) async fn emit(
        self: &Arc<Self>,
        account: Account,
        chat: Option<i64>,
        from: &str,
        name: &str,
        data: Value,
    ) -> usize {
        let disabled = crate::core_settings::disabled_modules(&self.services.db).await;
        let listeners = {
            let modules = self.modules.read().await;
            modules
                .iter()
                .filter(|(module, _)| !disabled.contains(module))
                .filter_map(|(_, module)| {
                    let handlers = module.table.get::<Table>("on_event").ok()?;
                    let function = match handlers.get::<mlua::Value>(name).ok()? {
                        mlua::Value::Function(function) => function,
                        mlua::Value::String(handler) => module
                            .table
                            .get::<Function>(handler.to_str().ok()?.as_ref())
                            .ok()?,
                        _ => return None,
                    };
                    Some((function, module.manifest.clone(), module.lua.clone()))
                })
                .collect::<Vec<_>>()
        };
        let count = listeners.len();
        for (function, manifest, lua) in listeners {
            let ctx = Ctx::new(Arc::clone(self), &account, &manifest).with_chat(chat);
            let event = match (|| -> mlua::Result<(mlua::Value, Table)> {
                let info = lua.create_table()?;
                info.set("name", name)?;
                info.set("from", from)?;
                Ok((super::to_lua(&lua, &data)?, info))
            })() {
                Ok(event) => event,
                Err(error) => {
                    warn!("could not build the event {name}: {error}");
                    continue;
                }
            };
            let loader = Arc::clone(self);
            let event_name = name.to_string();
            tokio::spawn(async move {
                let call = function.call_async::<()>((ctx, event.0, event.1));
                let started = std::time::Instant::now();
                let (result, cpu) =
                    budget::measured(budget::limit_for(manifest.trusted), call).await;
                let error = result.err().map(|e| clean_lua_error(&e));
                loader
                    .after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
                    .await;
                if let Some(message) = error {
                    loader.services.runtime.record_error();
                    warn!(
                        "module '{}' on_event {event_name}: {message}",
                        manifest.name
                    );
                }
            });
        }
        count
    }

    /// Deletes database values that expired.
    pub(crate) async fn purge_expired(&self) {
        let db = &self.services.db;
        let at = now();
        for key in db.keys_with_prefix("").await {
            if expiry(&db.get(&key).await).is_some_and(|expires| expires <= at) {
                let _ = db.remove(&key).await;
            }
        }
    }
}

fn export_function(table: &Table, export: &str) -> Option<Function> {
    let exports = table.get::<Table>("exports").ok()?;
    match exports.get::<mlua::Value>(export).ok()? {
        mlua::Value::Function(function) => Some(function),
        mlua::Value::String(name) => table.get::<Function>(name.to_str().ok()?.as_ref()).ok(),
        _ => None,
    }
}

/// Whether `permission` is `module.call:<name>` with a valid module name.
pub fn is_call_permission(permission: &str) -> bool {
    permission.strip_prefix("module.call:").is_some_and(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiring_values_unwrap_until_they_expire() {
        let stored = serde_json::json!({ EXPIRES: 100, "value": { "a": 1 } });
        assert_eq!(
            live_value(stored.clone(), 99),
            Some(serde_json::json!({ "a": 1 }))
        );
        assert_eq!(live_value(stored.clone(), 100), None);
        assert_eq!(expiry(&stored), Some(100));
        let plain = serde_json::json!({ "a": 1, "b": 2 });
        assert_eq!(live_value(plain.clone(), 1), Some(plain.clone()));
        assert_eq!(expiry(&plain), None);
        assert_eq!(live_value(Value::Null, 1), None);
        assert!(expiry(&with_ttl(Value::from(5), 60)).is_some_and(|e| e > now()));
    }

    #[test]
    fn call_permissions_name_a_module() {
        assert!(is_call_permission("module.call:ai"));
        assert!(is_call_permission("module.call:my_mod-2"));
        assert!(!is_call_permission("module.call:"));
        assert!(!is_call_permission("module.call:a.b"));
        assert!(!is_call_permission("network"));
    }
}
