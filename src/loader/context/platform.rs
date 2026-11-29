//! Platform methods of `ctx`: calls between modules, the event bus, timers, the database with
//! expiring values and atomic counters, and files in the module folder.

use std::sync::Arc;

use mlua::{UserDataMethods, Value};
use tokio::sync::OnceCell;

use super::{lua_to_json, rt, Ctx};
use crate::loader::platform::{self, Timer};
use crate::loader::quota::Action;
use crate::loader::Account;

/// Largest file a sandboxed module may keep in its folder.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// All files of a sandboxed module together.
const MAX_FOLDER_BYTES: u64 = 50 * 1024 * 1024;

/// The folder of a module, relative to the data directory.
pub fn module_dir(module: &str) -> String {
    format!("data/modules/{module}/")
}

/// A file name inside the module folder: no folders, no hidden names.
fn file_name(name: &str) -> mlua::Result<String> {
    let name = name.trim();
    let valid = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(name.to_string())
    } else {
        Err(mlua::Error::runtime(
            "a file name uses letters, digits, '.', '_', and '-', without folders",
        ))
    }
}

fn folder_size(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .filter(|meta| meta.is_file())
                .map(|meta| meta.len())
                .sum()
        })
        .unwrap_or(0)
}

impl Ctx {
    fn account(&self) -> Account {
        Account {
            client: self.client.clone(),
            session_file: self.session_file.clone(),
            own_user_id: Arc::new(OnceCell::new_with(self.own_user_id)),
        }
    }

    fn bus(&self) -> mlua::Result<()> {
        if self.trusted {
            return Ok(());
        }
        self.loader
            .rate
            .take(&self.module_name, Action::Bus)
            .map_err(mlua::Error::runtime)
    }

    fn folder(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(module_dir(&self.module_name))
    }
}

pub(super) fn add_methods<M: UserDataMethods<Ctx>>(methods: &mut M) {
    methods.add_async_method(
        "call",
        |lua, ctx, (module, export, args): (String, String, mlua::Variadic<Value>)| async move {
            if ctx.call_depth >= platform::MAX_CALL_DEPTH {
                return Err(mlua::Error::runtime("calls between modules nest too deep"));
            }
            if module == ctx.module_name {
                return Err(mlua::Error::runtime("a module cannot call itself"));
            }
            ctx.bus()?;
            ctx.require_permission(&format!("module.call:{module}"))
                .await?;
            let mut json = Vec::with_capacity(args.len());
            for arg in args {
                json.push(lua_to_json(&lua, arg)?);
            }
            let result = ctx
                .loader
                .call_export(
                    ctx.account(),
                    ctx.chat_id,
                    ctx.call_depth + 1,
                    &module,
                    &export,
                    json,
                )
                .await
                .map_err(rt)?;
            crate::loader::to_lua(&lua, &result)
        },
    );

    methods.add_async_method(
        "emit",
        |lua, ctx, (name, data): (String, Value)| async move {
            ctx.bus()?;
            let data = if data.is_nil() {
                serde_json::Value::Null
            } else {
                lua_to_json(&lua, data)?
            };
            Ok(ctx
                .loader
                .emit(ctx.account(), ctx.chat_id, &ctx.module_name, &name, data)
                .await)
        },
    );

    methods.add_async_method(
        "after",
        |lua, ctx, (seconds, handler, data): (u64, String, Value)| async move {
            if !(1..=platform::MAX_DELAY_SECONDS).contains(&seconds) {
                return Err(mlua::Error::runtime(
                    "a timer runs 1 second to 30 days from now",
                ));
            }
            let data = if data.is_nil() {
                serde_json::Value::Null
            } else {
                lua_to_json(&lua, data)?
            };
            if serde_json::to_string(&data).map_or(0, |text| text.len()) > 64 * 1024 {
                return Err(mlua::Error::runtime("timer data is limited to 64 KiB"));
            }
            let timer = Timer {
                id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
                module: ctx.module_name.clone(),
                handler,
                at: platform::now() + seconds as i64,
                data,
                account: ctx.session_file.clone(),
            };
            ctx.loader.add_timer(timer).await.map_err(rt)
        },
    );

    methods.add_async_method("cancel_timer", |_, ctx, id: String| async move {
        ctx.loader
            .cancel_timer(&ctx.module_name, &id)
            .await
            .map_err(rt)
    });

    methods.add_async_method("timers", |lua, ctx, ()| async move {
        let list = lua.create_table()?;
        for (index, timer) in ctx
            .loader
            .module_timers(&ctx.module_name)
            .await
            .iter()
            .enumerate()
        {
            let item = lua.create_table()?;
            item.set("id", timer.id.as_str())?;
            item.set("handler", timer.handler.as_str())?;
            item.set("at", timer.at)?;
            list.set(index + 1, item)?;
        }
        Ok(list)
    });

    methods.add_async_method("db_get", |lua, ctx, key: String| async move {
        let key = ctx.storage_key(&key);
        let stored = ctx.db.get(&key).await;
        match platform::live_value(stored.clone(), platform::now()) {
            Some(value) => crate::loader::to_lua(&lua, &value),
            None => {
                if !stored.is_null() {
                    ctx.db.remove(&key).await.map_err(rt)?;
                }
                Ok(Value::Nil)
            }
        }
    });

    // `opts.ttl` makes the value expire after that many seconds.
    methods.add_async_method(
        "db_set",
        |lua, ctx, (key, value, opts): (String, Value, Option<mlua::Table>)| async move {
            let key = ctx.storage_key(&key);
            if value.is_nil() {
                return ctx.db.remove(&key).await.map_err(rt);
            }
            let mut json = lua_to_json(&lua, value)?;
            if let Some(ttl) = opts
                .map(|o| o.get::<Option<u64>>("ttl"))
                .transpose()?
                .flatten()
            {
                if ttl == 0 {
                    return Err(mlua::Error::runtime("ttl is a number of seconds above 0"));
                }
                json = platform::with_ttl(json, ttl);
            }
            if !ctx.trusted {
                ctx.check_quota(&key, &json).await?;
            }
            ctx.db.set(key, json).await.map_err(rt)
        },
    );

    methods.add_async_method("db_keys", |lua, ctx, prefix: String| async move {
        let namespace = ctx.key_namespace();
        let at = platform::now();
        let mut keys = Vec::new();
        for key in ctx.db.keys_with_prefix(&ctx.storage_key(&prefix)).await {
            if platform::expiry(&ctx.db.get(&key).await).is_some_and(|e| e <= at) {
                continue;
            }
            if let Some(own) = key.strip_prefix(&namespace) {
                keys.push(own.to_string());
            }
        }
        crate::loader::to_lua(&lua, &keys)
    });

    // Adds `by` (1 by default) to a number in one step, so parallel calls lose no increment.
    methods.add_async_method(
        "db_incr",
        |_, ctx, (key, by): (String, Option<f64>)| async move {
            let key = ctx.storage_key(&key);
            let by = by.unwrap_or(1.0);
            if !ctx.trusted && ctx.db.get(&key).await.is_null() {
                ctx.check_quota(&key, &serde_json::Value::from(0)).await?;
            }
            let at = platform::now();
            let updated = ctx
                .db
                .update(key, |stored| {
                    let expires = platform::expiry(&stored).filter(|e| *e > at);
                    let current = match platform::live_value(stored, at) {
                        None => 0.0,
                        Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0),
                        Some(_) => anyhow::bail!("the value is not a number"),
                    };
                    let next = current + by;
                    let number = if next.fract() == 0.0 && next.abs() < 9e15 {
                        serde_json::Value::from(next as i64)
                    } else {
                        serde_json::Value::from(next)
                    };
                    Ok(match expires {
                        Some(expires) => {
                            serde_json::json!({ "$expires": expires, "value": number })
                        }
                        None => number,
                    })
                })
                .await
                .map_err(rt)?;
            Ok(platform::live_value(updated, at)
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0))
        },
    );

    methods.add_async_method(
        "file_write",
        |_, ctx, (name, data): (String, mlua::String)| async move {
            let name = file_name(&name)?;
            let bytes = data.as_bytes().to_vec();
            let dir = ctx.folder();
            if !ctx.trusted {
                if bytes.len() as u64 > MAX_FILE_BYTES {
                    return Err(mlua::Error::runtime("a module file is limited to 10 MiB"));
                }
                let existing = std::fs::metadata(dir.join(&name)).map_or(0, |m| m.len());
                if folder_size(&dir) - existing + bytes.len() as u64 > MAX_FOLDER_BYTES {
                    return Err(mlua::Error::runtime(
                        "the module folder is limited to 50 MiB",
                    ));
                }
            }
            tokio::fs::create_dir_all(&dir).await.map_err(rt)?;
            tokio::fs::write(dir.join(&name), bytes).await.map_err(rt)?;
            Ok(format!("{}{name}", module_dir(&ctx.module_name)))
        },
    );

    methods.add_async_method("file_read", |lua, ctx, name: String| async move {
        let name = file_name(&name)?;
        match tokio::fs::read(ctx.folder().join(&name)).await {
            Ok(bytes) => Ok(Value::String(lua.create_string(bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Nil),
            Err(error) => Err(rt(error)),
        }
    });

    methods.add_async_method("file_delete", |_, ctx, name: String| async move {
        let name = file_name(&name)?;
        match tokio::fs::remove_file(ctx.folder().join(&name)).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(rt(error)),
        }
    });

    methods.add_async_method("file_list", |lua, ctx, ()| async move {
        let list = lua.create_table()?;
        let mut names = std::fs::read_dir(ctx.folder())
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .filter_map(|e| e.file_name().to_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        names.sort();
        for (index, name) in names.iter().enumerate() {
            let item = lua.create_table()?;
            item.set("name", name.as_str())?;
            item.set("path", format!("{}{name}", module_dir(&ctx.module_name)))?;
            item.set(
                "size",
                std::fs::metadata(ctx.folder().join(name)).map_or(0, |m| m.len()),
            )?;
            list.set(index + 1, item)?;
        }
        Ok(list)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_file_names_stay_in_the_folder() {
        assert_eq!(file_name("cache.json").unwrap(), "cache.json");
        assert_eq!(file_name(" a-b_c.png ").unwrap(), "a-b_c.png");
        for bad in ["", "../x", "a/b", ".hidden", "a\\b", "x y"] {
            assert!(file_name(bad).is_err(), "{bad}");
        }
        assert_eq!(module_dir("ocr"), "data/modules/ocr/");
    }
}
