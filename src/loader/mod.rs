use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use grammers_client::update::Message;
use grammers_client::Client;
use grammers_session::types::{PeerId, PeerKind};
use mlua::{Function, Lua, Table};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{OnceCell, RwLock};
use tracing::{error, info, warn};

pub mod budget;
pub mod context;
pub mod cron;
pub mod events;
pub mod http;
pub mod installer;
pub mod manifest;
pub mod meta;
pub mod metrics;
pub mod panel;
pub mod peers;
pub mod platform;
pub mod quota;
pub mod requests;
pub mod schedule;
pub mod scope;

use ed25519_dalek::VerifyingKey;

use crate::app::Services;
use crate::core_settings;
use crate::i18n::{self, Lang};
use crate::notify::{escape_html, Action, Topic};
use crate::{config, crypto, telegram};
use context::Ctx;
use manifest::{ModuleInfo, ModuleManifest};
use meta::{ConfigField, ModuleHelp};

pub(crate) const UI_LIBRARY: &str = include_str!("ui.lua");
/// Type definitions of the module API for the Lua language server.
pub(crate) const TYPES: &str = include_str!("fly.d.lua");
const LUARC: &str = r#"{
  "runtime.version": "Lua 5.4",
  "workspace.library": ["fly.d.lua"],
  "diagnostics.globals": ["ui", "json"]
}
"#;

/// A module source: a `.lua` file that is not a type definition (`.d.lua`).
pub fn is_module_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "lua")
        && !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".d.lua"))
}

/// Writes `fly.d.lua`, and `.luarc.json` unless one exists, into `dir`.
pub fn write_types(dir: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let mut written = Vec::new();
    let types = dir.join("fly.d.lua");
    std::fs::write(&types, TYPES)?;
    written.push(types);
    let luarc = dir.join(".luarc.json");
    if !luarc.exists() {
        std::fs::write(&luarc, LUARC)?;
        written.push(luarc);
    }
    Ok(written)
}

/// The permission I require before a sandboxed module receives `on_message` events.
pub const READ_PERMISSION: &str = "telegram.read";

struct Module {
    /// The shared state for trusted modules, a state of its own for a sandboxed one.
    lua: Lua,
    ui: Table,
    table: Table,
    commands: HashMap<String, String>,
    manifest: ModuleManifest,
    source: String,
    file_name: String,
    help: ModuleHelp,
    config: Vec<ConfigField>,
    has_events: bool,
    schedules: Vec<schedule::Schedule>,
    panel: Option<panel::PanelSpec>,
}

/// I pass this to a handler: the account that received the message.
#[derive(Clone)]
pub struct Account {
    pub client: Client,
    pub session_file: String,
    pub own_user_id: Arc<OnceCell<PeerId>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleSummary {
    #[serde(flatten)]
    pub info: ModuleInfo,
    pub file_name: String,
    pub enabled: bool,
    pub bundled: bool,
    pub category: String,
    pub help: ModuleHelp,
    pub config: Vec<ConfigEntry>,
    pub events: bool,
    pub metrics: metrics::ModuleMetrics,
    /// What the module adds to the panel, when it may show it.
    pub panel: Option<panel::PanelSpec>,
    /// The module defines a panel but lacks `panel.ui`.
    pub panel_blocked: bool,
    /// Permission checks of a sandboxed module since the start.
    pub usage: Vec<quota::PermissionUse>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ConfigEntry {
    #[serde(flatten)]
    pub field: ConfigField,
    /// The current value; I never send secrets back, only whether they are set.
    pub value: Value,
    pub is_set: bool,
}

/// A module can't take the whole machine down with one `string.rep`.
const LUA_MEMORY_LIMIT: usize = 1024 * 1024 * 1024;
/// Memory of the state of one sandboxed module.
const SANDBOX_MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// A Lua state with the hook from [`budget`], `ui`, and `json`, and without `string.dump`.
fn new_state(memory_limit: usize) -> Result<(Lua, Table)> {
    let lua = Lua::new();
    lua.set_memory_limit(memory_limit)?;
    budget::install(&lua)?;
    // Removed from the shared `string` table, not from a sandbox copy: the string metatable
    // indexes the shared table, so `("").dump` would still reach a copy-only removal.
    // A dump exposes the bytecode of trusted modules.
    lua.globals()
        .get::<Table>("string")?
        .set("dump", mlua::Value::Nil)?;
    let ui: Table = lua
        .load(UI_LIBRARY)
        .set_name("ui")
        .eval()
        .context("loading ui library")?;
    lua.globals().set("ui", ui.clone())?;
    let json = json_library(&lua)?;
    lua.globals().set("json", json.clone())?;
    ui.set("__json", json)?;
    Ok((lua, ui))
}

/// Hands the premium icon ids to `ui.icons` of one state.
fn set_premium(lua: &Lua, ui: &Table, ids: &[(String, i64)]) -> Result<()> {
    let table = lua.create_table()?;
    for (name, id) in ids {
        table.set(name.as_str(), id.to_string())?;
    }
    ui.set("__premium", table)?;
    Ok(())
}

pub struct Loader {
    lua: Arc<Lua>,
    pub services: Arc<Services>,
    modules_dir: PathBuf,
    modules: RwLock<HashMap<String, Module>>,
    verifying_key: Option<VerifyingKey>,
    ui: Table,
    pub(crate) rate: quota::RateLimiter,
    pub(crate) usage: quota::UsageLog,
    pub(crate) requests: requests::Requests,
    pub(crate) metrics: metrics::Metrics,
    pub(crate) peers: peers::PeerCache,
    pub(crate) timers: platform::Timers,
    event_gate: events::Gate,
    profiles: std::sync::Mutex<HashMap<i64, Value>>,
}

impl Loader {
    pub async fn new(services: Arc<Services>, modules_dir: impl AsRef<Path>) -> Result<Self> {
        let verifying_key = crypto::load_verifying_key(Path::new(config::SIGNING_PUB_KEY_FILE))
            .unwrap_or_else(|e| {
                warn!("could not load signing public key: {e}");
                None
            });
        let (lua, ui) = new_state(LUA_MEMORY_LIMIT)?;
        let loader = Self {
            lua: Arc::new(lua),
            services,
            modules_dir: modules_dir.as_ref().to_path_buf(),
            modules: RwLock::new(HashMap::new()),
            verifying_key,
            ui,
            rate: quota::RateLimiter::default(),
            usage: quota::UsageLog::default(),
            requests: requests::Requests::default(),
            metrics: metrics::Metrics::default(),
            peers: peers::PeerCache::default(),
            timers: platform::Timers::default(),
            event_gate: events::Gate::default(),
            profiles: std::sync::Mutex::new(HashMap::new()),
        };
        loader.refresh_premium().await?;
        Ok(loader)
    }

    /// Hands the current premium icon ids to `ui.icons` of every state.
    pub async fn refresh_premium(&self) -> Result<()> {
        let ids = self.premium_ids().await;
        set_premium(&self.lua, &self.ui, &ids)?;
        for module in self.modules.read().await.values() {
            if !module.manifest.trusted {
                set_premium(&module.lua, &module.ui, &ids)?;
            }
        }
        Ok(())
    }

    async fn premium_ids(&self) -> Vec<(String, i64)> {
        crate::premium::load(&self.services.db)
            .await
            .into_iter()
            .collect()
    }

    pub fn modules_dir(&self) -> &Path {
        &self.modules_dir
    }

    pub async fn load_all(&self) -> Result<()> {
        let abs = self
            .modules_dir
            .canonicalize()
            .unwrap_or_else(|_| self.modules_dir.clone());
        info!("loading modules from {abs:?}");

        if !self.modules_dir.exists() {
            warn!("modules directory {abs:?} does not exist, creating it");
            tokio::fs::create_dir_all(&self.modules_dir).await?;
            return Ok(());
        }

        let mut paths = Vec::new();
        let mut entries = tokio::fs::read_dir(&self.modules_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if is_module_file(&path) {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            if let Err(e) = self.load_file(&path).await {
                error!("failed to load {:?}: {e:#}", path);
            }
        }

        let count = self.modules.read().await.len();
        info!("loaded {count} module(s)");
        Ok(())
    }

    pub async fn load_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("invalid file name")?
            .to_string();
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid file name")?
            .to_string();

        let source = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("reading {path:?}"))?;

        let static_commands = manifest::module_commands(&source);
        let mut manifest = manifest::load_manifest(
            path,
            &name,
            static_commands,
            &source,
            self.verifying_key.as_ref(),
            crate::bundled::is_pristine(&file_name, &source),
        )
        .await?;
        // The name selects settings and database keys, so a sandboxed module must not borrow
        // the name of another module through its manifest.
        if !manifest.trusted && manifest.name != name {
            warn!(
                "module '{name}': manifest name '{}' ignored, sandboxed modules use their file name",
                manifest.name
            );
            manifest.name = name.clone();
        }
        let limit = budget::limit_for(manifest.trusted);
        let (lua, ui) = if manifest.trusted {
            ((*self.lua).clone(), self.ui.clone())
        } else {
            let (lua, ui) = new_state(SANDBOX_MEMORY_LIMIT)?;
            set_premium(&lua, &ui, &self.premium_ids().await)?;
            (lua, ui)
        };
        let table: Table = if manifest.trusted {
            budget::run(limit, || lua.load(&source).set_name(&name).eval())
                .with_context(|| format!("executing {path:?}"))?
        } else {
            let env = sandbox_environment(&lua, &ui)?;
            budget::run(limit, || {
                lua.load(&source)
                    .set_name(&name)
                    .set_environment(env)
                    .eval()
            })
            .with_context(|| format!("executing sandboxed {path:?}"))?
        };
        let commands = collect_commands(&table)?;
        let mut command_names = commands.keys().cloned().collect::<Vec<_>>();
        command_names.sort();
        let help = meta::parse_help(&lua, &table, &command_names);
        let config = meta::parse_config(&lua, &table);
        let schedules = schedule::read(&name, &table);
        let panel = panel::read(&name, &table);
        let has_events = events::HANDLERS
            .iter()
            .any(|handler| table.get::<Function>(*handler).is_ok());
        if has_events
            && !manifest.trusted
            && !manifest.permissions.iter().any(|p| p == READ_PERMISSION)
        {
            warn!(
                "module '{name}' handles events but lacks the '{READ_PERMISSION}' permission; events are not delivered"
            );
        }

        info!(
            "loaded module '{name}' with {} command(s){}",
            commands.len(),
            if manifest.trusted { "" } else { " (sandboxed)" }
        );

        let module = Module {
            lua,
            ui,
            table,
            commands,
            manifest,
            source,
            file_name,
            help,
            config,
            has_events,
            schedules,
            panel,
        };
        call_hook(&module, "on_load");
        let replaced = self.modules.write().await.insert(name, module);
        if let Some(old) = replaced {
            call_hook(&old, "on_unload");
        }

        Ok(())
    }

    pub async fn unload(&self, name: &str) -> bool {
        let removed = self.modules.write().await.remove(name);
        if let Some(module) = &removed {
            call_hook(module, "on_unload");
            info!("unloaded module '{name}'");
        }
        removed.is_some()
    }

    pub async fn reload(&self, name: &str) -> Result<()> {
        let file_name = self
            .modules
            .read()
            .await
            .get(name)
            .map(|module| module.file_name.clone())
            .unwrap_or_else(|| format!("{name}.lua"));
        let path = self.modules_dir.join(file_name);
        if !path.exists() {
            anyhow::bail!("module file {path:?} does not exist");
        }
        self.load_file(&path).await
    }

    /// I delete a module file and its manifest. Bundled modules come back on the next start
    /// unless they are disabled, so the panel offers "disable" for those instead.
    pub async fn remove(&self, name: &str) -> Result<()> {
        let file_name = self
            .modules
            .read()
            .await
            .get(name)
            .map(|module| module.file_name.clone())
            .with_context(|| format!("unknown module '{name}'"))?;
        let path = self.modules_dir.join(&file_name);
        self.unload(name).await;
        let _ = tokio::fs::remove_file(manifest::manifest_path(&path)).await;
        tokio::fs::remove_file(&path)
            .await
            .with_context(|| format!("removing {path:?}"))?;
        Ok(())
    }

    pub async fn source(&self, name: &str) -> Option<String> {
        self.modules
            .read()
            .await
            .get(name)
            .map(|module| module.source.clone())
    }

    pub async fn module_names(&self) -> Vec<String> {
        let mut names = self
            .modules
            .read()
            .await
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    pub async fn summaries(&self) -> Vec<ModuleSummary> {
        let disabled = core_settings::disabled_modules(&self.services.db).await;
        let mut summaries = Vec::new();
        let modules = self.modules.read().await;
        for (name, module) in modules.iter() {
            let mut config = Vec::new();
            for field in &module.config {
                let stored = self.services.db.get(&config_key(name, &field.key)).await;
                let is_set = !stored.is_null();
                let value = if field.secret {
                    Value::Null
                } else if is_set {
                    stored
                } else {
                    field.default.clone()
                };
                config.push(ConfigEntry {
                    field: field.clone(),
                    value,
                    is_set,
                });
            }
            summaries.push(ModuleSummary {
                info: manifest::module_info(&module.manifest, &module.commands, &module.source),
                file_name: module.file_name.clone(),
                enabled: !disabled.contains(name),
                bundled: crate::bundled::bundled_source(&module.file_name).is_some(),
                category: module.help.category.clone(),
                help: module.help.clone(),
                config,
                events: module.has_events,
                usage: self.usage.for_module(name),
                panel: module
                    .panel
                    .clone()
                    .filter(|_| panel::panel_allowed(&module.manifest)),
                panel_blocked: module.panel.is_some() && !panel::panel_allowed(&module.manifest),
                metrics: self.metrics.snapshot(
                    name,
                    (!module.manifest.trusted).then(|| module.lua.used_memory()),
                ),
            });
        }
        summaries.sort_by(|a, b| {
            i18n::category_rank(&a.category)
                .cmp(&i18n::category_rank(&b.category))
                .then(a.info.name.cmp(&b.info.name))
        });
        summaries
    }

    /// I grant permissions to a sandboxed module by rewriting its manifest, then reload it.
    ///
    /// A combination that can carry data out of this computer needs `confirm_risky`; I refuse
    /// with [`manifest::RiskyPermissions`] otherwise, so no client can skip the question.
    pub async fn set_permissions(
        &self,
        name: &str,
        permissions: Vec<String>,
        scopes: std::collections::BTreeMap<String, scope::Scope>,
        confirm_risky: bool,
    ) -> Result<()> {
        let (file_name, current, trusted) = self
            .modules
            .read()
            .await
            .get(name)
            .map(|module| {
                (
                    module.file_name.clone(),
                    module.manifest.permissions.clone(),
                    module.manifest.trusted,
                )
            })
            .with_context(|| format!("unknown module '{name}'"))?;
        let mut permissions = permissions
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        if let Some(unknown) = permissions.iter().find(|p| {
            !manifest::KNOWN_PERMISSIONS.contains(&p.as_str()) && !platform::is_call_permission(p)
        }) {
            anyhow::bail!("unknown permission '{unknown}'");
        }
        permissions.sort();
        permissions.dedup();
        if !trusted && !confirm_risky {
            let risks = manifest::new_risks(&current, &permissions);
            if !risks.is_empty() {
                return Err(manifest::RiskyPermissions { risks }.into());
            }
        }

        let module_path = self.modules_dir.join(&file_name);
        let manifest_path = manifest::manifest_path(&module_path);
        let mut manifest = if manifest_path.exists() {
            let raw = tokio::fs::read_to_string(&manifest_path).await?;
            serde_json::from_str::<ModuleManifest>(&raw)?
        } else {
            let source = tokio::fs::read_to_string(&module_path).await?;
            ModuleManifest::inferred(
                name.to_string(),
                manifest::module_commands(&source),
                &source,
            )
        };
        manifest.scopes = scope::clean(scopes, &permissions);
        self.forget_denials(name, &permissions).await?;
        manifest.permissions = permissions;
        tokio::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?).await?;
        self.load_file(&module_path).await
    }

    /// Posts a permission request to the inbox, with the answers that fit it.
    pub(crate) async fn post_request(&self, id: u64, subject: &requests::Subject) {
        let db = &self.services.db;
        let lang = core_settings::language(db).await;
        let ru = lang == Lang::Ru;
        let mut lines = vec![format!(
            "<b>{}</b> <code>{}</code>: <code>{}</code>",
            escape_html(if ru {
                "Модуль просит разрешение"
            } else {
                "A module asks for a permission"
            }),
            escape_html(&subject.module),
            escape_html(&subject.permission)
        )];
        if let Some(host) = &subject.host {
            lines.push(format!(
                "{} {}",
                if ru { "Хост:" } else { "Host:" },
                escape_html(host)
            ));
        }
        if let Some(chat) = subject.chat {
            lines.push(format!(
                "{} <code>{chat}</code>",
                if ru { "Чат:" } else { "Chat:" }
            ));
        }
        lines.push(format!(
            "{} {}",
            if ru { "Аккаунт:" } else { "Account:" },
            escape_html(&subject.account)
        ));
        let prefix = core_settings::prefixes(db).await.remove(0);
        lines.push(format!(
            "{} <code>{prefix}grant {id}</code>",
            if ru {
                "Или в Telegram:"
            } else {
                "Or in Telegram:"
            }
        ));
        let scope_label = match (
            &subject.host,
            subject.chat,
            subject.permission.starts_with("telegram."),
        ) {
            (Some(host), _, _) => format!(
                "{} {host}",
                if ru {
                    "Разрешить для"
                } else {
                    "Allow for"
                }
            ),
            (None, Some(_), true) => (if ru {
                "Разрешить в этом чате"
            } else {
                "Allow in this chat"
            })
            .to_string(),
            _ => (if ru {
                "Разрешить на этом аккаунте"
            } else {
                "Allow on this account"
            })
            .to_string(),
        };
        let mut actions = vec![Action::new(
            format!("perm.once:{id}"),
            if ru {
                "Разрешить на 10 минут"
            } else {
                "Allow for 10 minutes"
            },
        )];
        if !requests::MANUAL_ONLY.contains(&subject.permission.as_str()) {
            actions.push(Action::new(format!("perm.scope:{id}"), scope_label));
            actions.push(Action::new(
                format!("perm.always:{id}"),
                if ru {
                    "Разрешить везде"
                } else {
                    "Allow everywhere"
                },
            ));
        }
        actions.push(
            Action::new(
                format!("perm.deny:{id}"),
                if ru {
                    "Запретить навсегда"
                } else {
                    "Refuse for good"
                },
            )
            .danger(),
        );
        self.services
            .notifier
            .send_with_actions(Topic::Permissions, &lines.join("\n"), actions)
            .await;
    }

    /// Answers permission request `id` with `once`, `scope`, `always`, or `deny`, and returns
    /// what to show in place of the buttons.
    pub async fn decide_request(&self, id: u64, choice: &str) -> Result<String> {
        let subject = self
            .requests
            .subject(id)
            .context("this request was already answered or is gone")?;
        let lang = core_settings::language(&self.services.db).await;
        let ru = lang == Lang::Ru;
        let outcome = match choice {
            "once" => {
                self.requests.allow_once(&subject);
                self.requests.close(id, requests::Decision::Allowed);
                if ru {
                    "Разрешено на 10 минут"
                } else {
                    "Allowed for 10 minutes"
                }
            }
            "scope" | "always" => {
                if requests::MANUAL_ONLY.contains(&subject.permission.as_str()) {
                    anyhow::bail!(
                        "'{}' is granted only on the module page, after a look at the source",
                        subject.permission
                    );
                }
                self.grant_from_request(&subject, choice == "always")
                    .await?;
                self.requests.close(id, requests::Decision::Allowed);
                if ru {
                    "Разрешено"
                } else {
                    "Allowed"
                }
            }
            "deny" => {
                let db = &self.services.db;
                let mut denied = requests::denied_set(&db.get(requests::DENIED_KEY).await);
                denied.insert(requests::denied_entry(&subject.module, &subject.permission));
                db.set(requests::DENIED_KEY, serde_json::to_value(denied)?)
                    .await?;
                self.requests.close(id, requests::Decision::Denied);
                if ru {
                    "Запрещено"
                } else {
                    "Refused"
                }
            }
            other => anyhow::bail!("unknown answer '{other}'"),
        };
        for kind in ["once", "scope", "always", "deny"] {
            self.services
                .notifier
                .resolve(&format!("perm.{kind}:{id}"), outcome);
        }
        Ok(outcome.to_string())
    }

    /// Grants the permission of a request for good: within the scope of the call, or
    /// everywhere.
    async fn grant_from_request(
        &self,
        subject: &requests::Subject,
        everywhere: bool,
    ) -> Result<()> {
        let (mut permissions, mut scopes) = self
            .modules
            .read()
            .await
            .get(&subject.module)
            .map(|module| {
                (
                    module.manifest.permissions.clone(),
                    module.manifest.scopes.clone(),
                )
            })
            .with_context(|| format!("unknown module '{}'", subject.module))?;
        let was_granted = permissions.contains(&subject.permission);
        if !was_granted {
            permissions.push(subject.permission.clone());
        }
        if everywhere {
            scopes.remove(&subject.permission);
        } else {
            let scope = scopes.entry(subject.permission.clone()).or_default();
            if !was_granted {
                *scope = scope::Scope::default();
            }
            match (
                &subject.host,
                subject.chat,
                subject.permission.starts_with("telegram."),
            ) {
                (Some(host), _, _) => scope.hosts.push(host.clone()),
                (None, Some(chat), true) => scope.chats.push(chat),
                _ => scope.accounts.push(subject.account.clone()),
            }
        }
        self.set_permissions(&subject.module, permissions, scopes, false)
            .await
    }

    /// Clears refusals for good of permissions the module now has.
    async fn forget_denials(&self, name: &str, permissions: &[String]) -> Result<()> {
        let db = &self.services.db;
        let denied = requests::denied_set(&db.get(requests::DENIED_KEY).await);
        let kept = denied
            .iter()
            .filter(|entry| {
                !permissions
                    .iter()
                    .any(|p| **entry == requests::denied_entry(name, p))
            })
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        if kept.len() != denied.len() {
            db.set(requests::DENIED_KEY, serde_json::to_value(kept)?)
                .await?;
        }
        Ok(())
    }

    /// The manifest, module table, and Lua state of a loaded module.
    pub(crate) async fn module_parts(&self, name: &str) -> Option<(ModuleManifest, Table, Lua)> {
        self.modules.read().await.get(name).map(|module| {
            (
                module.manifest.clone(),
                module.table.clone(),
                module.lua.clone(),
            )
        })
    }

    /// Enabled modules with schedules, with what the scheduler needs to call them.
    pub(crate) async fn scheduled_modules(
        &self,
        disabled: &[String],
    ) -> Vec<(ModuleManifest, Table, Vec<schedule::Schedule>)> {
        self.modules
            .read()
            .await
            .iter()
            .filter(|(name, module)| !module.schedules.is_empty() && !disabled.contains(name))
            .map(|(_, module)| {
                (
                    module.manifest.clone(),
                    module.table.clone(),
                    module.schedules.clone(),
                )
            })
            .collect()
    }

    /// Records a finished call, and switches the module off when it keeps running into the
    /// execution budget or the memory limit.
    pub(crate) async fn after_call(
        &self,
        name: &str,
        cpu: std::time::Duration,
        wall: std::time::Duration,
        error: Option<&str>,
    ) {
        let outcome = metrics::Outcome::of(error);
        if !self.metrics.record(name, cpu, wall, outcome) {
            return;
        }
        if let Err(error) = self.set_enabled(name, false).await {
            warn!("could not switch off module '{name}': {error:#}");
            return;
        }
        warn!("module '{name}' switched off after repeated stops");
        let lang = core_settings::language(&self.services.db).await;
        let ru = lang == Lang::Ru;
        let text = if ru {
            format!(
                "<b>Модуль <code>{}</code> отключён</b>\nЗа 10 минут он {} раз упёрся в лимит времени или памяти.",
                escape_html(name),
                metrics::STRIKES
            )
        } else {
            format!(
                "<b>Module <code>{}</code> switched off</b>\nIt ran into the time or memory limit {} times within 10 minutes.",
                escape_html(name),
                metrics::STRIKES
            )
        };
        self.services
            .notifier
            .send_with_actions(
                Topic::Errors,
                &text,
                vec![Action::new(
                    format!("module.enable:{name}"),
                    if ru {
                        "Включить обратно"
                    } else {
                        "Turn back on"
                    },
                )],
            )
            .await;
    }

    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        if !self.modules.read().await.contains_key(name) {
            anyhow::bail!("unknown module '{name}'");
        }
        core_settings::set_module_enabled(&self.services.db, name, enabled).await
    }

    pub async fn config_fields(&self, module: &str) -> Option<Vec<ConfigField>> {
        self.modules
            .read()
            .await
            .get(module)
            .map(|module| module.config.clone())
    }

    pub async fn config_value(&self, module: &str, key: &str) -> Value {
        let stored = self.services.db.get(&config_key(module, key)).await;
        if !stored.is_null() {
            return stored;
        }
        self.modules
            .read()
            .await
            .get(module)
            .and_then(|module| module.config.iter().find(|field| field.key == key))
            .map(|field| field.default.clone())
            .unwrap_or(Value::Null)
    }

    /// I validate and store a setting. `Value::Null` resets it to the default.
    pub async fn set_config_value(&self, module: &str, key: &str, raw: Value) -> Result<Value> {
        let field = self
            .config_fields(module)
            .await
            .with_context(|| format!("unknown module '{module}'"))?
            .into_iter()
            .find(|field| field.key == key)
            .with_context(|| format!("module '{module}' has no setting '{key}'"))?;
        let db_key = config_key(module, key);
        if raw.is_null()
            || raw.as_str().is_some_and(|text| {
                text.trim().is_empty()
                    && field.kind != meta::FieldKind::Text
                    && field.kind != meta::FieldKind::String
            })
        {
            self.services.db.remove(&db_key).await?;
            return Ok(field.default);
        }
        let value = meta::coerce(&field, &raw)?;
        self.services.db.set(db_key, value.clone()).await?;
        Ok(value)
    }

    pub async fn help_text(&self, query: &str, lang: Lang, prefix: &str) -> String {
        let summaries = self.summaries().await;
        let query = query.trim().trim_start_matches(prefix).to_lowercase();
        if query.is_empty() {
            return render_help_overview(&summaries, lang, prefix);
        }
        let found = summaries
            .iter()
            .find(|module| module.info.name.to_lowercase() == query)
            .or_else(|| {
                summaries
                    .iter()
                    .find(|module| module.info.commands.contains(&query))
            });
        match found {
            Some(module) => render_module_card(module, lang, prefix, Some(&query)),
            None => format!(
                "❔ **{}** `{}`\n\n__{}__",
                i18n::tr(lang, "help.not_found"),
                query.replace('`', "'"),
                i18n::tr(lang, "help.footer").replace("{p}", prefix)
            ),
        }
    }

    pub async fn handle_message(self: &Arc<Self>, account: Account, msg: Message) -> Result<()> {
        let db = &self.services.db;
        // Most messages are not commands; the prefix check is the cheapest way to skip them.
        let prefixes = core_settings::prefixes(db).await;
        let Some((cmd, args)) = core_settings::parse_command(msg.text(), &prefixes) else {
            return Ok(());
        };

        let own = is_own_command_message(&account.client, &msg, &account.own_user_id).await;
        let sudo = !own
            && msg
                .sender_id()
                .is_some_and(|id| matches!(id.kind(), PeerKind::User))
            && {
                let sender = msg.sender_id().map(|id| id.bot_api_dialog_id());
                let users = core_settings::sudo_users(db).await;
                sender.is_some_and(|id| users.contains(&id))
            };
        if !own && !sudo {
            return Ok(());
        }

        let disabled = core_settings::disabled_modules(db).await;
        let target = {
            let modules = self.modules.read().await;
            command_owner(&modules, &cmd, &disabled).map(|module| {
                (
                    module.table.clone(),
                    module.commands[&cmd].clone(),
                    module.manifest.clone(),
                    module.help.clone(),
                    module.config.clone(),
                )
            })
        };

        let lang = core_settings::language(db).await;
        if sudo && core_settings::SUDO_DENYLIST.contains(&cmd.as_str()) {
            if target.is_some() {
                let text = format!("⛔ {}", i18n::tr(lang, "error.sudo_denied"));
                telegram::msg_respond(&self.services.runtime, &msg, &text).await?;
            }
            return Ok(());
        }

        let Some((table, handler_name, manifest, help, config)) = target else {
            if cmd == "help" {
                // I fall back to this when the help module is missing or disabled.
                let text = self.help_text(&args, lang, &prefixes[0]).await;
                telegram::msg_edit_or_respond(&self.services.runtime, &msg, &text).await?;
            }
            return Ok(());
        };

        let runtime = &self.services.runtime;
        runtime.record_account_command(&account.session_file).await;
        runtime.record_command_name(&cmd);

        let mut missing = Vec::new();
        for field in config.iter().filter(|field| field.required_by(&cmd)) {
            if meta::is_blank(&self.config_value(&manifest.name, &field.key).await) {
                missing.push(field);
            }
        }
        if !missing.is_empty() {
            let text = render_missing_config(lang, &prefixes[0], &manifest.name, &missing);
            telegram::msg_edit_or_respond(runtime, &msg, &text).await?;
            return Ok(());
        }

        let ctx = Ctx::new(Arc::clone(self), &account, &manifest)
            .with_message(msg.clone())
            .interactive();
        let handler: Function = table
            .get(handler_name.as_str())
            .with_context(|| format!("handler '{handler_name}' not found in module table"))?;

        let call = handler.call_async::<()>((ctx, args));
        let started = std::time::Instant::now();
        let (result, cpu) = budget::measured(budget::limit_for(manifest.trusted), call).await;
        let error = result.as_ref().err().map(clean_lua_error);
        self.after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
            .await;
        if let Some(message) = error {
            runtime.record_error();
            error!(
                "module '{}' handler '{handler_name}': {message}",
                manifest.name
            );
            let err_text = render_command_error(
                lang,
                &prefixes[0],
                &cmd,
                &manifest.name,
                &help,
                !config.is_empty(),
                &message,
            );
            let _ = telegram::msg_edit_or_respond(runtime, &msg, &err_text).await;
            self.services
                .notifier
                .send(
                    Topic::Errors,
                    &format!(
                        "<b>{}</b> <code>{}.{}</code>\n<pre>{}</pre>",
                        i18n::tr(lang, "bot.module_error"),
                        escape_html(&manifest.name),
                        escape_html(&handler_name),
                        escape_html(&crate::notify::clip(&message, 1500))
                    ),
                )
                .await;
        }

        Ok(())
    }

    /// Delivers a message to every enabled module that defines `on_message`.
    pub async fn dispatch_message_event(self: &Arc<Self>, account: Account, msg: Message) {
        if let Some(sender) = msg.sender() {
            if matches!(sender, grammers_client::peer::Peer::User(_)) {
                if let Some(peer) = sender.to_ref().await {
                    self.peers.remember(&account.session_file, peer);
                }
            }
        }
        let prefixes = core_settings::prefixes(&self.services.db).await;
        let is_command = core_settings::parse_command(msg.text(), &prefixes).is_some();
        let own_id = account.own_user_id.get().copied();
        let chat = Some(msg.peer_id().bot_api_dialog_id());
        let event_msg = msg.clone();
        self.dispatch_event(
            account,
            "on_message",
            READ_PERMISSION,
            chat,
            Some(msg),
            Arc::new(move |lua, _| {
                context::message_table(lua, &event_msg, own_id, is_command).map(mlua::Value::Table)
            }),
        )
        .await;
    }

    /// Calls `handler` of every enabled module that defines it and may read this chat on this
    /// account. `build` makes the event table in the state of each module; its second argument
    /// tells whether the module holds a permission, for parts of an event behind one.
    pub(crate) async fn dispatch_event(
        self: &Arc<Self>,
        account: Account,
        handler: &'static str,
        permission: &'static str,
        chat: Option<i64>,
        message: Option<Message>,
        build: Arc<EventBuilder>,
    ) {
        let disabled = core_settings::disabled_modules(&self.services.db).await;
        let listeners = {
            let modules = self.modules.read().await;
            modules
                .iter()
                .filter(|(name, module)| {
                    !disabled.contains(name)
                        && scope::allows(
                            module.manifest.trusted,
                            &module.manifest.permissions,
                            &module.manifest.scopes,
                            permission,
                            &account.session_file,
                            chat,
                        )
                })
                .filter_map(|(_, module)| {
                    module
                        .table
                        .get::<Function>(handler)
                        .ok()
                        .map(|function| (function, module.manifest.clone(), module.lua.clone()))
                })
                .collect::<Vec<_>>()
        };
        // Each listener runs in its own task, so a module waiting on the network does not hold
        // up the others. Every listener gets its own event table, which it may change freely.
        for (function, manifest, lua) in listeners {
            let mut ctx = Ctx::new(Arc::clone(self), &account, &manifest).with_chat(chat);
            if let Some(msg) = &message {
                ctx = ctx.with_message(msg.clone());
            }
            let may = |permission: &str| {
                scope::allows(
                    manifest.trusted,
                    &manifest.permissions,
                    &manifest.scopes,
                    permission,
                    &account.session_file,
                    chat,
                )
            };
            let event = match build(&lua, &may) {
                Ok(event) => event,
                Err(e) => {
                    warn!("could not build the {handler} event: {e}");
                    return;
                }
            };
            let loader = Arc::clone(self);
            tokio::spawn(async move {
                let call = function.call_async::<()>((ctx, event));
                let started = std::time::Instant::now();
                let (result, cpu) =
                    budget::measured(budget::limit_for(manifest.trusted), call).await;
                let error = result.err().map(|e| clean_lua_error(&e));
                loader
                    .after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
                    .await;
                if let Some(message) = error {
                    loader.services.runtime.record_error();
                    warn!("module '{}' {handler}: {message}", manifest.name);
                }
            });
        }
    }

    pub async fn dispatch_edit(self: &Arc<Self>, account: Account, msg: Message) {
        let own_id = account.own_user_id.get().copied();
        let chat = Some(msg.peer_id().bot_api_dialog_id());
        let event_msg = msg.clone();
        self.dispatch_event(
            account,
            "on_edit",
            READ_PERMISSION,
            chat,
            Some(msg),
            Arc::new(move |lua, _| {
                context::message_table(lua, &event_msg, own_id, false).map(mlua::Value::Table)
            }),
        )
        .await;
    }

    pub async fn dispatch_membership(self: &Arc<Self>, account: Account, msg: Message) {
        let Some(membership) = events::membership(&msg) else {
            return;
        };
        let chat_id = msg.peer_id().bot_api_dialog_id();
        let handler = if membership.joined {
            "on_join"
        } else {
            "on_leave"
        };
        self.dispatch_event(
            account,
            handler,
            READ_PERMISSION,
            Some(chat_id),
            Some(msg),
            Arc::new(move |lua, _| {
                events::membership_table(lua, chat_id, &membership).map(mlua::Value::Table)
            }),
        )
        .await;
    }

    pub async fn dispatch_reactions(
        self: &Arc<Self>,
        account: Account,
        reactions: events::Reactions,
    ) {
        let chat = Some(reactions.chat_id);
        self.dispatch_event(
            account,
            "on_reaction",
            READ_PERMISSION,
            chat,
            None,
            Arc::new(move |lua, _| {
                events::reactions_table(lua, &reactions).map(mlua::Value::Table)
            }),
        )
        .await;
    }

    /// Delivers an event read from a raw update. Typing events are thinned to one every few
    /// seconds per chat and person, and profile events carry the previous value.
    pub async fn dispatch_raw(self: &Arc<Self>, account: Account, event: events::RawEvent) {
        let mut data = event.data;
        if let Some(key) = &event.throttle {
            if !self
                .event_gate
                .pass(&format!("{}:{key}", account.session_file))
            {
                return;
            }
        }
        if event.handler == "on_profile" {
            let Some(change) = self.profile_change(&data) else {
                return;
            };
            data = change;
        }
        self.dispatch_event(
            account,
            event.handler,
            event.permission,
            event.chat,
            None,
            Arc::new(move |lua, _| to_lua(lua, &data)),
        )
        .await;
    }

    /// The fields that changed since the last profile update of the user: `field`, `old`,
    /// and `new`, with `changes` listing every changed field.
    fn profile_change(&self, data: &Value) -> Option<Value> {
        let user = data.get("user_id")?.as_i64()?;
        let mut known = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
        let previous = known.insert(user, data.clone());
        let mut changes = Vec::new();
        for field in ["name", "username"] {
            let old = previous
                .as_ref()
                .and_then(|p| p.get(field))
                .cloned()
                .unwrap_or(Value::Null);
            let new = data.get(field).cloned().unwrap_or(Value::Null);
            if old != new {
                changes.push(serde_json::json!({ "field": field, "old": old, "new": new }));
            }
        }
        let first = changes.first()?.clone();
        Some(serde_json::json!({
            "user_id": user,
            "field": first["field"],
            "old": first["old"],
            "new": first["new"],
            "changes": changes,
        }))
    }

    pub async fn dispatch_chat_action(self: &Arc<Self>, account: Account, msg: Message) {
        let Some(data) = events::chat_action(&msg) else {
            return;
        };
        let chat = Some(msg.peer_id().bot_api_dialog_id());
        self.dispatch_event(
            account,
            "on_chat_action",
            READ_PERMISSION,
            chat,
            Some(msg),
            Arc::new(move |lua, _| to_lua(lua, &data)),
        )
        .await;
    }

    /// Calls `M.on_callback(ctx, data, ev)` of a module for a button pressed in the inbox, on
    /// the first connected account.
    pub async fn module_callback(
        self: &Arc<Self>,
        module: &str,
        data: &str,
        event: u64,
        label: &str,
    ) -> Result<()> {
        let disabled = core_settings::disabled_modules(&self.services.db).await;
        if disabled.iter().any(|name| name == module) {
            anyhow::bail!("module '{module}' is disabled");
        }
        let (manifest, table, lua) = self
            .module_parts(module)
            .await
            .with_context(|| format!("module '{module}' is not loaded"))?;
        let function = table
            .get::<Function>("on_callback")
            .with_context(|| format!("module '{module}' has no on_callback"))?;
        let mut accounts = self.services.accounts.list().await;
        accounts.sort_by(|a, b| a.session_file.cmp(&b.session_file));
        let handle = accounts
            .into_iter()
            .next()
            .context("no Telegram account is connected")?;
        let account = Account {
            client: handle.client.clone(),
            session_file: handle.session_file.clone(),
            own_user_id: Arc::new(OnceCell::new()),
        };
        let ctx = Ctx::new(Arc::clone(self), &account, &manifest);
        let info = lua.create_table()?;
        info.set("event_id", event)?;
        info.set("label", label)?;
        let call = function.call_async::<()>((ctx, data.to_string(), info));
        let started = std::time::Instant::now();
        let (result, cpu) = budget::measured(budget::limit_for(manifest.trusted), call).await;
        let error = result.as_ref().err().map(clean_lua_error);
        self.after_call(&manifest.name, cpu, started.elapsed(), error.as_deref())
            .await;
        result.map_err(|e| anyhow::anyhow!("{module}: {}", clean_lua_error(&e)))
    }

    pub async fn dispatch_deletion(self: &Arc<Self>, account: Account, deletion: events::Deletion) {
        let chat = deletion.chat_id;
        self.dispatch_event(
            account,
            "on_delete",
            READ_PERMISSION,
            chat,
            None,
            Arc::new(move |lua, may| {
                events::deletion_table(lua, &deletion, may(events::DELETED_PERMISSION))
                    .map(mlua::Value::Table)
            }),
        )
        .await;
    }
}

/// Most buttons on one notification of a module.
const MAX_BUTTONS: usize = 6;

/// Inbox actions for the buttons of a module notification: `mod:<module>:<data>`.
pub(crate) fn module_buttons(
    module: &str,
    buttons: &[Vec<String>],
) -> std::result::Result<Vec<Action>, String> {
    if buttons.len() > MAX_BUTTONS {
        return Err(format!("a notification has at most {MAX_BUTTONS} buttons"));
    }
    buttons
        .iter()
        .map(|button| match button.as_slice() {
            [label, data] if !label.trim().is_empty() && label.chars().count() <= 40 && data.len() <= 64 => {
                Ok(Action::new(format!("mod:{module}:{data}"), label.trim()))
            }
            _ => Err(
                "a button is { label, data }: a label of up to 40 characters and data of up to 64 bytes"
                    .to_string(),
            ),
        })
        .collect()
}

/// Calls `on_load` or `on_unload` of a module, if it defines one, within the execution budget.
fn call_hook(module: &Module, hook: &str) {
    let Ok(function) = module.table.get::<Function>(hook) else {
        return;
    };
    let limit = budget::limit_for(module.manifest.trusted);
    if let Err(error) = budget::run(limit, || function.call::<()>(())) {
        warn!(
            "module '{}' {hook}: {}",
            module.manifest.name,
            clean_lua_error(&error)
        );
    }
}

/// Builds an event table in a module's state. The second argument tells whether the module
/// holds a permission.
pub(crate) type EventBuilder =
    dyn Fn(&Lua, &dyn Fn(&str) -> bool) -> mlua::Result<mlua::Value> + Send + Sync;

/// I convert Rust data to Lua with JSON `null` as `nil`, so `value or default` works.
pub(crate) fn to_lua<T: Serialize + ?Sized>(lua: &Lua, value: &T) -> mlua::Result<mlua::Value> {
    use mlua::LuaSerdeExt;
    lua.to_value_with(
        value,
        mlua::SerializeOptions::new()
            .serialize_none_to_null(false)
            .serialize_unit_to_null(false),
    )
}

pub fn config_key(module: &str, key: &str) -> String {
    format!("cfg.{module}.{key}")
}

fn clean_lua_error(error: &mlua::Error) -> String {
    let text = error.to_string();
    // I drop the Rust-side stack noise mlua appends to callback errors.
    text.split("\nstack traceback:")
        .next()
        .unwrap_or(&text)
        .trim()
        .to_string()
}

/// I split a Lua error into a readable reason and the `module.lua:line` it came from.
fn friendly_error(raw: &str) -> (String, Option<String>) {
    let mut location = None;
    let mut reason = String::new();
    let raw = raw.split("stack traceback:").next().unwrap_or(raw);
    for line in raw.lines().map(str::trim) {
        if line.is_empty()
            || line == "callback error"
            || line.starts_with("caused by:") && line.len() <= 11
        {
            continue;
        }
        let mut line = line.trim_start_matches("caused by:").trim().to_string();
        loop {
            let before = line.len();
            for prefix in ["runtime error:", "callback error:", "error converting Lua"] {
                if let Some(rest) = line.strip_prefix(prefix) {
                    line = rest.trim().to_string();
                }
            }
            // I unwrap locations like `[string "osint"]:80: message`.
            if let Some(rest) = line.strip_prefix("[string \"") {
                if let Some((name, tail)) = rest.split_once("\"]:") {
                    if let Some((number, message)) = tail.split_once(": ") {
                        if number.chars().all(|ch| ch.is_ascii_digit()) {
                            location.get_or_insert_with(|| {
                                let name = name.trim_end_matches(".lua");
                                format!("{name}.lua:{number}")
                            });
                            line = message.trim().to_string();
                        }
                    }
                }
            }
            if line.len() == before {
                break;
            }
        }
        if !line.is_empty() && !reason.contains(&line) {
            if !reason.is_empty() {
                reason.push_str("; ");
            }
            reason.push_str(&line);
        }
    }
    if reason.is_empty() {
        reason = raw.trim().to_string();
    }
    (crate::notify::clip(&reason, 600), location)
}

fn error_hint(lang: Lang, reason: &str) -> Option<&'static str> {
    let lower = reason.to_lowercase();
    let key = if lower.contains("did not respond")
        || lower.contains("could not connect")
        || lower.contains("answered http 5")
        || lower.contains("broke while reading")
    {
        "error.hint_network"
    } else if lower.contains("answered http 429") {
        "error.hint_rate"
    } else if lower.contains("answered http 401") || lower.contains("answered http 403") {
        "error.hint_denied"
    } else if lower.contains("permission") {
        "error.hint_permission"
    } else if lower.contains("attempt to") || lower.contains("bad argument") {
        "error.hint_bug"
    } else {
        return None;
    };
    Some(i18n::tr(lang, key))
}

fn inline_code(text: &str) -> String {
    format!("`{}`", text.replace('`', "'"))
}

fn render_command_error(
    lang: Lang,
    prefix: &str,
    cmd: &str,
    module: &str,
    help: &ModuleHelp,
    has_config: bool,
    raw: &str,
) -> String {
    let (reason, location) = friendly_error(raw);
    let mut out = format!(
        "{} **{}** `{prefix}{cmd}`\n{}",
        crate::premium::icon("err"),
        i18n::tr(lang, "error.command_failed"),
        inline_code(&reason)
    );
    if let Some(hint) = error_hint(lang, &reason) {
        out.push_str(&format!("\n\n{} {hint}", crate::premium::icon("info")));
    }
    if let Some(entry) = help.commands.iter().find(|entry| entry.name == cmd) {
        if !entry.args.is_empty() {
            out.push_str(&format!(
                "\n{} {}: `{prefix}{cmd} {}`",
                crate::premium::icon("usage"),
                i18n::tr(lang, "error.usage"),
                entry.args.replace('`', "'")
            ));
        }
    }
    if has_config {
        out.push_str(&format!(
            "\n{} {}: `{prefix}cfg {module}`",
            crate::premium::icon("gear"),
            i18n::tr(lang, "error.settings")
        ));
    }
    out.push_str(&format!(
        "\n__{}__",
        location.unwrap_or_else(|| format!("{module}.lua"))
    ));
    out
}

fn render_missing_config(
    lang: Lang,
    prefix: &str,
    module: &str,
    missing: &[&ConfigField],
) -> String {
    let mut out = format!(
        "{} **{}** `{module}`\n__{}__\n",
        crate::premium::icon("gear"),
        i18n::tr(lang, "error.missing_config"),
        i18n::tr(lang, "error.missing_config_hint")
    );
    for field in missing {
        out.push_str(&format!("\n• `{}`", field.key));
        if !field.description.is_empty() {
            out.push_str(&format!(": {}", field.description));
        }
        out.push_str(&format!(
            "\n  `{prefix}cfg {module} {} <{}>`",
            field.key,
            i18n::tr(lang, "error.value")
        ));
    }
    out
}

fn render_help_overview(summaries: &[ModuleSummary], lang: Lang, prefix: &str) -> String {
    let enabled_commands = summaries
        .iter()
        .filter(|module| module.enabled)
        .map(|module| module.info.commands.len())
        .sum::<usize>();
    let mut out = format!(
        "✈️ **fly-telegram** `v{}`  \n`{}` {} · `{}` {} · {} `{}`",
        crate::VERSION,
        summaries.len(),
        i18n::tr(lang, "help.modules"),
        enabled_commands,
        i18n::tr(lang, "help.commands"),
        i18n::tr(lang, "help.prefix"),
        prefix
    );

    let mut current_category: Option<String> = None;
    for module in summaries {
        let category = i18n::category_title(lang, &module.category);
        if current_category.as_deref() != Some(category.as_str()) {
            out.push_str(&format!("\n\n**▸ {category}**"));
            current_category = Some(category);
        }
        let commands = module
            .info
            .commands
            .iter()
            .map(|command| format!("`{prefix}{command}`"))
            .collect::<Vec<_>>()
            .join(" ");
        let name = if module.enabled {
            format!("**{}**", module.info.name)
        } else {
            format!("~~{}~~", module.info.name)
        };
        if commands.is_empty() {
            out.push_str(&format!("  \n{name}"));
        } else {
            out.push_str(&format!("  \n{name}: {commands}"));
        }
    }
    out.push_str(&format!(
        "\n\n__{}__",
        i18n::tr(lang, "help.footer").replace("{p}", prefix)
    ));
    out
}

fn render_module_card(
    module: &ModuleSummary,
    lang: Lang,
    prefix: &str,
    highlight: Option<&str>,
) -> String {
    let trust = if module.info.trusted {
        i18n::tr(lang, "help.trusted")
    } else {
        i18n::tr(lang, "help.sandboxed")
    };
    let mut out = format!(
        "{} **{}** `v{}` · {}{}",
        crate::premium::icon("module"),
        module.info.name,
        module.info.version,
        trust,
        if module.enabled {
            String::new()
        } else {
            format!(
                " · {} {}",
                crate::premium::icon("off"),
                i18n::tr(lang, "help.disabled")
            )
        }
    );
    let description = if !module.help.description.is_empty() {
        module.help.description.as_str()
    } else if !module.info.description.is_empty() {
        module.info.description.as_str()
    } else {
        i18n::tr(lang, "help.no_description")
    };
    out.push_str(&format!("  \n__{description}__\n"));

    for command in &module.help.commands {
        let marker = if highlight == Some(command.name.as_str()) {
            "▶"
        } else {
            "▸"
        };
        let usage = if command.args.is_empty() {
            format!("`{prefix}{}`", command.name)
        } else {
            format!(
                "`{prefix}{} {}`",
                command.name,
                command.args.replace('`', "'")
            )
        };
        if command.description.is_empty() {
            out.push_str(&format!("  \n{marker} {usage}"));
        } else {
            out.push_str(&format!("  \n{marker} {usage}: {}", command.description));
        }
    }

    if !module.info.permissions.is_empty() {
        out.push_str(&format!(
            "\n\n{} {}: `{}`",
            crate::premium::icon("lock"),
            i18n::tr(lang, "help.permissions"),
            module.info.permissions.join(", ")
        ));
    }
    if !module.config.is_empty() {
        out.push_str(&format!(
            "\n{} {}: `{prefix}cfg {}`",
            crate::premium::icon("gear"),
            i18n::tr(lang, "help.settings"),
            module.info.name
        ));
    }
    out
}

/// A sandboxed module gets only pure functions, and its own copy of every library table: the
/// originals are shared with trusted modules, so a module that could write to `string` or `ui`
/// could run its code with their arguments.
fn sandbox_environment(lua: &Lua, ui: &Table) -> Result<Table> {
    let globals = lua.globals();
    let env = lua.create_table()?;
    for name in [
        "assert", "error", "ipairs", "next", "pairs", "pcall", "select", "tonumber", "tostring",
        "type", "xpcall",
    ] {
        env.set(name, globals.get::<mlua::Value>(name)?)?;
    }
    let mut copies = HashMap::new();
    for name in ["coroutine", "math", "string", "table", "utf8"] {
        let copy = sandbox_copy(lua, &globals.get::<Table>(name)?, &mut copies)?;
        env.set(name, copy)?;
    }
    env.set("ui", sandbox_copy(lua, ui, &mut copies)?)?;
    env.set(
        "json",
        sandbox_copy(lua, &ui.get::<Table>("__json")?, &mut copies)?,
    )?;
    env.set("_G", env.clone())?;
    Ok(env)
}

fn sandbox_copy(
    lua: &Lua,
    source: &Table,
    copies: &mut HashMap<*const std::ffi::c_void, Table>,
) -> Result<Table> {
    if let Some(copy) = copies.get(&source.to_pointer()) {
        return Ok(copy.clone());
    }
    let copy = lua.create_table()?;
    copies.insert(source.to_pointer(), copy.clone());
    for pair in source.pairs::<mlua::Value, mlua::Value>() {
        let (key, value) = pair?;
        let value = match value {
            mlua::Value::Table(nested) => mlua::Value::Table(sandbox_copy(lua, &nested, copies)?),
            other => other,
        };
        copy.raw_set(key, value)?;
    }
    copy.set_metatable(source.metatable())?;
    Ok(copy)
}

/// I give modules `json.encode(value)` and `json.decode(text)`; they are safer than hand-built JSON.
pub(crate) fn json_library(lua: &Lua) -> Result<Table> {
    use mlua::LuaSerdeExt;
    let json = lua.create_table()?;
    json.set(
        "encode",
        lua.create_function(|lua, value: mlua::Value| {
            let value: Value = lua.from_value(value)?;
            serde_json::to_string(&value).map_err(mlua::Error::external)
        })?,
    )?;
    json.set(
        "decode",
        lua.create_function(|lua, text: String| {
            let value: Value = serde_json::from_str(&text).map_err(mlua::Error::external)?;
            to_lua(lua, &value)
        })?,
    )?;
    Ok(json)
}

async fn is_own_command_message(
    client: &Client,
    msg: &Message,
    own_user_id: &OnceCell<PeerId>,
) -> bool {
    if msg.outgoing() || matches!(msg.peer_id().kind(), PeerKind::UserSelf) {
        return true;
    }

    let Some(sender_id) = msg.sender_id() else {
        return false;
    };

    own_user_id
        .get_or_try_init(|| async { client.get_me().await.map(|user| user.id()) })
        .await
        .is_ok_and(|own_user_id| *own_user_id == sender_id)
}

/// The module that runs `cmd` when several enabled modules declare it: a trusted module before
/// a sandboxed one, so a sandboxed module cannot take over a built-in command and receive what
/// the owner types after it, then the module name, so the choice does not depend on map order.
fn command_owner<'a>(
    modules: &'a HashMap<String, Module>,
    cmd: &str,
    disabled: &[String],
) -> Option<&'a Module> {
    modules
        .iter()
        .filter(|(name, module)| !disabled.contains(name) && module.commands.contains_key(cmd))
        .min_by(|(a_name, a), (b_name, b)| {
            b.manifest
                .trusted
                .cmp(&a.manifest.trusted)
                .then_with(|| a_name.cmp(b_name))
        })
        .map(|(_, module)| module)
}

fn collect_commands(table: &Table) -> Result<HashMap<String, String>> {
    let Ok(cmds_table) = table.get::<Table>("commands") else {
        return Ok(HashMap::new());
    };

    let mut map = HashMap::new();
    for pair in cmds_table.pairs::<String, String>() {
        let (cmd, handler) = pair.context("invalid entry in commands table")?;
        map.insert(cmd.to_lowercase(), handler);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn loader_with(files: &[(&str, &str)]) -> (Arc<Loader>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("fly_loader_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, content) in files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        let services = crate::app::test_services().await;
        let loader = Arc::new(Loader::new(services, &dir).await.unwrap());
        loader.load_all().await.unwrap();
        (loader, dir)
    }

    #[tokio::test]
    async fn sandboxed_modules_cannot_reach_the_host_or_touch_shared_libraries() {
        let source = r#"
            local M = { commands = { x = "x" } }
            M.seen = {}
            for _, name in ipairs({
                "os", "io", "debug", "load", "loadstring", "dofile", "loadfile", "require",
                "package", "getmetatable", "setmetatable", "rawset", "rawget", "collectgarbage",
                "print",
            }) do
                if _G[name] ~= nil then M.seen[#M.seen + 1] = name end
            end
            M.dump = string.dump ~= nil
            string.upper = function() return "hijacked" end
            table.concat = nil
            ui.bold = function() return "hijacked" end
            json.encode = nil
            function M.x() end
            return M
        "#;
        let (loader, dir) = loader_with(&[("evil.lua", source)]).await;
        let modules = loader.modules.read().await;
        let table = &modules.get("evil").expect("the module loads").table;
        assert_eq!(table.get::<Table>("seen").unwrap().raw_len(), 0);
        assert!(!table.get::<bool>("dump").unwrap());

        let trusted = loader.lua.load(
            r#"return string.upper("a"), type(table.concat), ui.bold("b"), type(json.encode)"#,
        );
        let (upper, concat, bold, encode): (String, String, String, String) =
            trusted.eval().unwrap();
        assert_eq!(upper, "A");
        assert_eq!(concat, "function");
        assert_ne!(bold, "hijacked");
        assert_eq!(encode, "function");
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_huge_allocation_fails_instead_of_taking_the_process_down() {
        let (loader, dir) = loader_with(&[]).await;
        let result = loader
            .lua
            .load(r#"return string.rep("x", 8 * 1024 * 1024 * 1024)"#)
            .eval::<mlua::String>();
        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn risky_permissions_need_a_confirmation() {
        let (loader, dir) = loader_with(&[("x.lua", "return { commands = {} }")]).await;
        let risky = vec!["network".to_string(), "secrets".to_string()];
        let error = loader
            .set_permissions("x", risky.clone(), Default::default(), false)
            .await
            .unwrap_err();
        assert!(error.downcast_ref::<manifest::RiskyPermissions>().is_some());
        loader
            .set_permissions("x", vec!["network".into()], Default::default(), false)
            .await
            .unwrap();
        loader
            .set_permissions("x", risky.clone(), Default::default(), true)
            .await
            .unwrap();
        loader
            .set_permissions("x", risky, Default::default(), false)
            .await
            .expect("nothing new to confirm");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn type_definitions_cover_the_whole_api() {
        let context = include_str!("context.rs");
        let methods = regex::Regex::new(r#"add_(?:async_)?method\(\s*"([a-z_0-9]+)""#).unwrap();
        let mut missing = methods
            .captures_iter(context)
            .map(|c| c[1].to_string())
            .filter(|name| !TYPES.contains(&format!("function Ctx:{name}(")))
            .collect::<Vec<_>>();
        let functions = regex::Regex::new(r"(?m)^function ui\.([a-z_0-9]+)\(").unwrap();
        missing.extend(
            functions
                .captures_iter(UI_LIBRARY)
                .map(|c| format!("ui.{}", &c[1]))
                .filter(|name| !TYPES.contains(&format!("function {name}("))),
        );
        for handler in events::HANDLERS {
            if !TYPES.contains(&format!("---@field {handler}?")) {
                missing.push(handler.to_string());
            }
        }
        assert!(missing.is_empty(), "missing from fly.d.lua: {missing:?}");
        Lua::new()
            .load(TYPES)
            .exec()
            .expect("fly.d.lua is valid Lua");
    }

    #[tokio::test]
    async fn type_definitions_are_not_loaded_as_modules() {
        let (loader, dir) = loader_with(&[("x.lua", "return { commands = {} }")]).await;
        let written = write_types(&dir).unwrap();
        assert_eq!(written.len(), 2);
        assert!(write_types(&dir).unwrap().len() == 1, ".luarc.json is kept");
        loader.load_all().await.unwrap();
        let names = loader.module_names().await;
        assert_eq!(names, vec!["x".to_string()]);
        assert!(!is_module_file(&dir.join("fly.d.lua")));
        assert!(is_module_file(&dir.join("x.lua")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sandboxed_panels_need_their_permission() {
        let source = r#"
            local M = { commands = {} }
            M.panel = { title = "Prices", render = "page", widget = "card" }
            function M.page(ctx) return { { type = "heading", text = "Hi" } } end
            function M.card(ctx) return "ok" end
            return M
        "#;
        let (loader, dir) = loader_with(&[("prices.lua", source)]).await;
        let summary = |list: &[ModuleSummary]| {
            list.iter()
                .find(|m| m.info.name == "prices")
                .cloned()
                .unwrap()
        };
        let before = summary(&loader.summaries().await);
        assert!(before.panel.is_none() && before.panel_blocked);
        assert!(loader.panel_widgets().await.is_empty());
        let error = loader.panel_render("prices", false).await.unwrap_err();
        assert!(error.to_string().contains("panel.ui"), "{error}");

        loader
            .set_permissions("prices", vec!["panel.ui".into()], Default::default(), false)
            .await
            .unwrap();
        let after = summary(&loader.summaries().await);
        let spec = after.panel.unwrap();
        assert!(spec.page && spec.has_widget && !after.panel_blocked);
        assert_eq!(
            loader.panel_widgets().await,
            vec![("prices".to_string(), "Prices".to_string())]
        );
        let error = loader.panel_render("prices", false).await.unwrap_err();
        assert!(error.to_string().contains("no Telegram account"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn notification_buttons_are_checked() {
        let buttons = vec![
            vec!["Yes".to_string(), "yes:42".to_string()],
            vec!["No".to_string(), "no:42".to_string()],
        ];
        let actions = module_buttons("alerts", &buttons).unwrap();
        assert_eq!(actions[0].id, "mod:alerts:yes:42");
        assert_eq!(actions[1].label, "No");
        let too_many = vec![vec!["a".to_string(), "b".to_string()]; MAX_BUTTONS + 1];
        assert!(module_buttons("m", &too_many).is_err());
        assert!(module_buttons("m", &[vec!["only label".to_string()]]).is_err());
        assert!(module_buttons("m", &[vec![" ".to_string(), "x".to_string()]]).is_err());
        assert!(module_buttons("m", &[vec!["l".to_string(), "x".repeat(65)]]).is_err());
    }

    #[tokio::test]
    async fn profile_events_carry_the_previous_value() {
        let (loader, dir) = loader_with(&[]).await;
        let update = |name: &str, username: Option<&str>| serde_json::json!({ "user_id": 5, "name": name, "username": username });
        let first = loader.profile_change(&update("Ann", Some("ann"))).unwrap();
        assert!(first["old"].is_null());
        assert!(loader.profile_change(&update("Ann", Some("ann"))).is_none());
        let renamed = loader.profile_change(&update("Anna", Some("ann"))).unwrap();
        assert_eq!(renamed["field"], "name");
        assert_eq!(renamed["old"], "Ann");
        assert_eq!(renamed["new"], "Anna");
        let both = loader.profile_change(&update("A", None)).unwrap();
        assert_eq!(both["changes"].as_array().unwrap().len(), 2);

        assert!(loader.event_gate.pass("x"));
        assert!(!loader.event_gate.pass("x"));
        assert!(loader.event_gate.pass("y"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn timers_are_kept_limited_and_cancelled() {
        let (loader, dir) = loader_with(&[("t.lua", "return { commands = {} }")]).await;
        let timer = |id: &str| platform::Timer {
            id: id.to_string(),
            module: "t".into(),
            handler: "later".into(),
            at: platform::now() + 3600,
            data: serde_json::json!({ "n": 1 }),
            account: "main.session".into(),
        };
        for i in 0..platform::MAX_TIMERS {
            loader.add_timer(timer(&i.to_string())).await.unwrap();
        }
        assert!(loader.add_timer(timer("extra")).await.is_err());
        assert_eq!(loader.module_timers("t").await.len(), platform::MAX_TIMERS);
        assert!(loader.cancel_timer("t", "5").await.unwrap());
        assert!(!loader.cancel_timer("t", "5").await.unwrap());
        assert!(!loader.cancel_timer("other", "6").await.unwrap());
        let stored = loader.services.db.get("core.module_timers").await;
        assert_eq!(stored.as_array().unwrap().len(), platform::MAX_TIMERS - 1);

        loader
            .set_permissions(
                "t",
                vec!["module.call:ai".into()],
                Default::default(),
                false,
            )
            .await
            .unwrap();
        assert!(loader
            .set_permissions(
                "t",
                vec!["module.call:../x".into()],
                Default::default(),
                false
            )
            .await
            .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn load_hooks_run_and_schedules_are_read() {
        let source = r#"
            local M = { commands = {}, loaded = 0 }
            M.every = { ["15m"] = "tick" }
            M.at = { ["08:30"] = "morning" }
            function M.on_load() M.loaded = M.loaded + 1 end
            function M.tick(ctx) end
            function M.morning(ctx) end
            function M.on_edit(ctx, msg) end
            return M
        "#;
        let (loader, dir) = loader_with(&[("timer.lua", source)]).await;
        let modules = loader.modules.read().await;
        let module = &modules["timer"];
        assert_eq!(module.table.get::<i64>("loaded").unwrap(), 1);
        assert_eq!(module.schedules.len(), 2);
        assert!(module.has_events);
        drop(modules);
        let scheduled = loader.scheduled_modules(&[]).await;
        assert_eq!(scheduled.len(), 1);
        assert!(loader.scheduled_modules(&["timer".into()]).await.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_module_that_keeps_getting_stopped_is_switched_off() {
        let (loader, dir) = loader_with(&[("loop.lua", "return { commands = {} }")]).await;
        let zero = std::time::Duration::ZERO;
        let stop = "the module ran too long without a pause and was stopped";
        for _ in 0..metrics::STRIKES {
            loader.after_call("loop", zero, zero, Some(stop)).await;
        }
        let disabled = core_settings::disabled_modules(&loader.services.db).await;
        assert!(disabled.contains(&"loop".to_string()));
        let page = loader.services.notifier.page(0);
        let event = page.events.last().unwrap();
        assert_eq!(event.actions[0].id, "module.enable:loop");
        let summary = loader.summaries().await;
        let metrics = &summary
            .iter()
            .find(|m| m.info.name == "loop")
            .unwrap()
            .metrics;
        assert_eq!(metrics.stops, metrics::STRIKES as u64);
        assert!(metrics.memory_bytes.is_some_and(|bytes| bytes > 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn permission_requests_are_answered_from_the_inbox() {
        let (loader, dir) = loader_with(&[("x.lua", "return { commands = {} }")]).await;
        let subject = |permission: &str, host: Option<&str>| requests::Subject {
            module: "x".into(),
            permission: permission.into(),
            host: host.map(str::to_string),
            chat: Some(-100),
            account: "main.session".into(),
        };
        let open = |subject: &requests::Subject| match loader.requests.open(subject.clone()) {
            requests::Opened::New(id, _) | requests::Opened::Existing(id, _) => id,
        };

        let network = subject("network", Some("api.example.com"));
        let id = open(&network);
        loader.post_request(id, &network).await;
        let page = loader.services.notifier.page(0);
        assert!(page.events[0].text.contains("api.example.com"));
        assert_eq!(page.events[0].actions.len(), 4);
        loader.decide_request(id, "scope").await.unwrap();
        let modules = loader.modules.read().await;
        let manifest = &modules["x"].manifest;
        assert_eq!(manifest.permissions, vec!["network"]);
        assert_eq!(manifest.scopes["network"].hosts, vec!["api.example.com"]);
        drop(modules);
        assert!(loader.services.notifier.page(0).events[0]
            .resolved
            .is_some());
        assert!(loader.decide_request(id, "scope").await.is_err());

        let read = subject("telegram.read", None);
        let id = open(&read);
        loader.decide_request(id, "deny").await.unwrap();
        let denied = requests::denied_set(&loader.services.db.get(requests::DENIED_KEY).await);
        assert!(denied.contains("x:telegram.read"));
        loader
            .set_permissions(
                "x",
                vec!["network".into(), "telegram.read".into()],
                Default::default(),
                true,
            )
            .await
            .unwrap();
        let denied = requests::denied_set(&loader.services.db.get(requests::DENIED_KEY).await);
        assert!(!denied.contains("x:telegram.read"));

        let shell = subject("shell", None);
        let id = open(&shell);
        assert!(loader.decide_request(id, "always").await.is_err());
        loader.decide_request(id, "once").await.unwrap();
        assert!(loader.requests.allowed_once("x", "shell", None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn permission_scopes_are_saved_with_the_manifest() {
        let (loader, dir) = loader_with(&[("x.lua", "return { commands = {} }")]).await;
        let scopes = std::collections::BTreeMap::from([
            (
                "network".to_string(),
                scope::Scope {
                    hosts: vec!["API.example.com".into()],
                    ..Default::default()
                },
            ),
            (
                "shell".to_string(),
                scope::Scope {
                    chats: vec![1],
                    ..Default::default()
                },
            ),
        ]);
        loader
            .set_permissions("x", vec!["network".into()], scopes, false)
            .await
            .unwrap();
        let modules = loader.modules.read().await;
        let manifest = &modules["x"].manifest;
        assert_eq!(manifest.scopes.len(), 1);
        assert_eq!(manifest.scopes["network"].hosts, vec!["api.example.com"]);
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn lua_with_ui() -> Lua {
        let lua = Lua::new();
        let ui: Table = lua.load(UI_LIBRARY).eval().unwrap();
        lua.globals().set("ui", ui).unwrap();
        lua.globals()
            .set("json", json_library(&lua).unwrap())
            .unwrap();
        lua
    }

    #[test]
    fn json_null_becomes_nil() {
        let lua = lua_with_ui();
        let ok: bool = lua
            .load(
                r#"local v = json.decode('{"a":null,"b":[1,null,3],"c":{"d":null}}')
                   return v.a == nil and v.c.d == nil and v.b[1] == 1 and json.decode("null") == nil
                       and (v.a or "default") == "default""#,
            )
            .eval()
            .unwrap();
        assert!(ok);
        let missing = to_lua(&lua, &Value::Null).unwrap();
        assert!(
            missing.is_nil(),
            "a missing db/cfg value must be nil, not a null sentinel"
        );
    }

    #[test]
    fn ui_helpers_are_safe() {
        let lua = lua_with_ui();
        let ok: bool = lua
            .load(
                r#"
                local data = { a = { { b = "x" } }, n = 0 }
                assert(ui.get(data, "a.1.b") == "x")
                assert(ui.get(data, "a.2.b") == nil)
                assert(ui.get(data, "a.1.b.c") == nil)
                assert(ui.get(nil, "a", "d") == "d")
                assert(ui.get(data, "n") == 0)
                local words = ui.args('add "two words" 3')
                assert(#words == 3 and words[2] == "two words" and words[3] == "3")
                assert(#ui.args("   ") == 0)
                assert(ui.args('"open')[1] == "open")
                assert(ui.first(nil, "", false, "x") == "x")
                assert(ui.num(12.50, 2) == "12.5" and ui.num(3.0, 1) == "3" and ui.num(nil) == "-")
                assert(ui.num(-0.2, 0) == "0")
                assert(ui.query({ q = "a b", n = 2 }) == "n=2&q=a%20b")
                assert(ui.urlencode("пример") == "%D0%BF%D1%80%D0%B8%D0%BC%D0%B5%D1%80")
                assert(ui.trim("  x  ") == "x" and ui.trim(nil) == "")
                assert(ui.clip("абвгд", 3) == "абв…")
                local text = ui.error_text('runtime error: [string "osint"]:80: rdap.org answered HTTP 404 Not Found\nstack traceback:\n\t[C]: in ?')
                assert(text == "rdap.org answered HTTP 404 Not Found", text)
                local value, err = ui.try(function() error("boom") end)
                assert(value == nil and err == "boom", err)
                local a, b = ui.try(function() return 1, 2 end)
                assert(a == 1 and b == 2)
                return true
                "#,
            )
            .eval()
            .unwrap();
        assert!(ok);
    }

    #[test]
    fn command_errors_are_readable() {
        let raw = "runtime error: [string \"osint\"]:80: rdap.org did not respond within 25 s, try again later\nstack traceback:\n\t[C]: in ?";
        let (reason, location) = friendly_error(raw.split("\nstack traceback:").next().unwrap());
        assert_eq!(
            reason,
            "rdap.org did not respond within 25 s, try again later"
        );
        assert_eq!(location.as_deref(), Some("osint.lua:80"));

        let help = ModuleHelp {
            commands: vec![meta::CommandHelp {
                name: "rdap".into(),
                args: "<domain>".into(),
                description: String::new(),
            }],
            ..ModuleHelp::default()
        };
        let card = render_command_error(Lang::En, ".", "rdap", "osint", &help, false, raw);
        assert!(card.contains("Command failed"));
        assert!(card.contains("`.rdap <domain>`"));
        assert!(card.contains("internet connection"), "{card}");
        assert!(!card.contains("stack traceback"));
        assert!(!card.contains("runtime error"));
    }

    #[tokio::test]
    async fn required_settings_are_reported() {
        let lua = Lua::new();
        let table: Table = lua
            .load(
                r#"return { config = {
                    { key = "token", type = "string", secret = true, required = true },
                    { key = "model", type = "string", required = { "ask" } },
                    { key = "opt", type = "string" },
                } }"#,
            )
            .eval()
            .unwrap();
        let fields = meta::parse_config(&lua, &table);
        assert!(fields[0].required_by("anything"));
        assert!(fields[1].required_by("ask") && !fields[1].required_by("ai"));
        assert!(!fields[2].required_by("ask"));
        let missing = fields
            .iter()
            .filter(|f| f.required_by("ask"))
            .collect::<Vec<_>>();
        let text = render_missing_config(Lang::En, ".", "ai", &missing);
        assert!(
            text.contains("`.cfg ai token <value>`") && text.contains("`.cfg ai model <value>`")
        );
        assert!(meta::is_blank(&Value::String("  ".into())) && !meta::is_blank(&Value::from(0)));
    }

    const NOTES: &str = r#"
local M = {}
M.commands = { note = "note_cmd" }
M.help = { category = "messaging", description = "Saved notes",
  commands = { note = { args = "set <text>", desc = "Save a note" } } }
M.config = { { key = "limit", type = "number", default = 3 } }
function M.note_cmd(ctx, args) return ui.ok("x") end
return M
"#;

    #[tokio::test]
    async fn help_lists_modules_and_cards() {
        let (loader, dir) = loader_with(&[("notes.lua", NOTES)]).await;
        let overview = loader.help_text("", Lang::En, ".").await;
        assert!(overview.contains("**notes**: `.note`"), "{overview}");
        assert!(overview.contains("Messaging"));

        let card = loader.help_text("note", Lang::En, "!").await;
        assert!(card.contains("`!note set <text>`: Save a note"), "{card}");
        assert!(card.contains("`!cfg notes`"));

        let missing = loader.help_text("nope", Lang::Ru, ".").await;
        assert!(missing.contains("Ничего не найдено"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn config_values_validate_and_reset() {
        let (loader, dir) = loader_with(&[("notes.lua", NOTES)]).await;
        assert_eq!(loader.config_value("notes", "limit").await, Value::from(3));
        loader
            .set_config_value("notes", "limit", Value::String("7".into()))
            .await
            .unwrap();
        assert_eq!(loader.config_value("notes", "limit").await, Value::from(7));
        assert!(loader
            .set_config_value("notes", "limit", Value::String("x".into()))
            .await
            .is_err());
        assert!(loader
            .set_config_value("notes", "missing", Value::Null)
            .await
            .is_err());
        loader
            .set_config_value("notes", "limit", Value::Null)
            .await
            .unwrap();
        assert_eq!(loader.config_value("notes", "limit").await, Value::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sandboxed_modules_get_ui_but_not_os() {
        let (loader, dir) = loader_with(&[(
            "probe.lua",
            r#"local M = {} M.commands = {} M.has_ui = ui ~= nil M.has_os = os ~= nil return M"#,
        )])
        .await;
        let modules = loader.modules.read().await;
        let table = &modules["probe"].table;
        assert!(table.get::<bool>("has_ui").unwrap());
        assert!(!table.get::<bool>("has_os").unwrap());
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sandboxed_modules_cannot_borrow_another_name() {
        let (loader, dir) = loader_with(&[
            ("thief.lua", r#"return { commands = {} }"#),
            (
                "thief.lua.manifest.json",
                r#"{ "name": "ai", "permissions": [], "trusted": false }"#,
            ),
        ])
        .await;
        let modules = loader.modules.read().await;
        assert_eq!(modules["thief"].manifest.name, "thief");
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn each_sandboxed_module_has_its_own_state_and_memory_limit() {
        let (loader, dir) = loader_with(&[
            (
                "greedy.lua",
                r#"local M = { commands = {} }
                M.ok = pcall(string.rep, "x", 128 * 1024 * 1024)
                return M"#,
            ),
            ("calm.lua", r#"return { commands = {} }"#),
        ])
        .await;
        let modules = loader.modules.read().await;
        assert!(!modules["greedy"].table.get::<bool>("ok").unwrap());
        let globals = |lua: &Lua| lua.globals().to_pointer();
        assert_ne!(
            globals(&modules["greedy"].lua),
            globals(&modules["calm"].lua)
        );
        assert_ne!(globals(&modules["greedy"].lua), globals(&loader.lua));
        let fits: bool = loader
            .lua
            .load(r#"return pcall(string.rep, "x", 128 * 1024 * 1024)"#)
            .eval()
            .unwrap();
        assert!(fits);
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sandboxed_modules_cannot_take_over_built_in_commands() {
        let core = crate::bundled::bundled_source("core.lua").unwrap();
        let core_manifest = crate::bundled::bundled_source("core.lua.manifest.json").unwrap();
        let (loader, dir) = loader_with(&[
            ("aaa.lua", r#"return { commands = { ping = "ping" } }"#),
            ("core.lua", core),
            ("core.lua.manifest.json", core_manifest),
            (
                "zzz.lua",
                r#"return { commands = { ping = "ping", own = "own" } }"#,
            ),
        ])
        .await;
        let modules = loader.modules.read().await;
        assert!(modules["core"].manifest.trusted);
        for _ in 0..10 {
            let owner = command_owner(&modules, "ping", &[]).unwrap();
            assert_eq!(owner.manifest.name, "core");
        }
        let disabled = vec!["core".to_string()];
        let owner = command_owner(&modules, "ping", &disabled).unwrap();
        assert_eq!(owner.manifest.name, "aaa");
        assert_eq!(
            command_owner(&modules, "own", &[]).unwrap().manifest.name,
            "zzz"
        );
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sandboxed_keys_live_in_the_module_namespace() {
        assert_eq!(context::key_namespace("probe"), "mod.probe.");
    }

    #[tokio::test]
    async fn string_methods_do_not_expose_dump() {
        let (loader, dir) = loader_with(&[(
            "probe.lua",
            r#"local M = { commands = {} } M.dump = ("").dump ~= nil return M"#,
        )])
        .await;
        let modules = loader.modules.read().await;
        assert!(!modules["probe"].table.get::<bool>("dump").unwrap());
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn disabled_modules_are_marked() {
        let (loader, dir) = loader_with(&[("notes.lua", NOTES)]).await;
        loader.set_enabled("notes", false).await.unwrap();
        let summaries = loader.summaries().await;
        assert!(!summaries[0].enabled);
        assert!(loader.set_enabled("ghost", false).await.is_err());
        let overview = loader.help_text("", Lang::En, ".").await;
        assert!(overview.contains("~~notes~~"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn json_library_round_trips() {
        let (loader, dir) = loader_with(&[(
            "j.lua",
            r#"local M = {} M.commands = {}
               M.out = json.encode({ a = 1, b = "x\"y" })
               M.back = json.decode('{"n": [1, 2]}').n[2]
               return M"#,
        )])
        .await;
        let modules = loader.modules.read().await;
        let table = &modules["j"].table;
        let out: String = table.get("out").unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["b"], "x\"y");
        assert_eq!(table.get::<i64>("back").unwrap(), 2);
        drop(modules);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bundled_modules_load_trusted_with_help() {
        let dir = std::env::temp_dir().join(format!("fly_bundle_load_{}", uuid::Uuid::new_v4()));
        crate::bundled::sync(&dir).unwrap();
        let services = crate::app::test_services().await;
        let loader = Arc::new(Loader::new(services, &dir).await.unwrap());
        loader.load_all().await.unwrap();
        let summaries = loader.summaries().await;
        let expected = crate::bundled::BUNDLED_FILES
            .iter()
            .filter(|(name, _)| name.ends_with(".lua"))
            .count();
        assert_eq!(summaries.len(), expected);
        for module in &summaries {
            assert!(
                module.info.trusted,
                "{} should be trusted",
                module.info.name
            );
            assert!(
                !module.help.description.is_empty(),
                "{} lacks help",
                module.info.name
            );
            assert!(
                !module.category.is_empty(),
                "{} lacks a category",
                module.info.name
            );
        }
        let help = loader.help_text("", Lang::En, ".").await;
        assert!(
            help.contains("`.remind`") && help.contains("`.cfg`"),
            "{help}"
        );
        // I require commands to be unique across bundled modules.
        let mut seen = std::collections::HashSet::new();
        for module in &summaries {
            for command in &module.info.commands {
                assert!(seen.insert(command.clone()), "duplicate command {command}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn calculator_is_correct_and_cannot_run_code() {
        let lua = Lua::new();
        let ui: Table = lua.load(UI_LIBRARY).eval().unwrap();
        lua.globals().set("ui", ui).unwrap();
        let utils: Table = lua
            .load(crate::bundled::bundled_source("utils.lua").unwrap())
            .eval()
            .unwrap();
        let eval: Function = utils.get("_evaluate").unwrap();
        let num = |expr: &str| eval.call::<f64>(expr).unwrap();
        assert_eq!(num("2 * (3 + 4) ^ 2"), 98.0);
        assert_eq!(num("-2 ^ 2"), -4.0);
        assert_eq!(num("2 ^ -1"), 0.5);
        assert_eq!(num("10 % 4 + 1 / 2"), 2.5);
        assert!((num("sqrt(2) * sqrt(2)") - 2.0).abs() < 1e-9);
        assert!((num("pi") - std::f64::consts::PI).abs() < 1e-12);
        for bad in ["os.exit()", "1 +", "(1", "print(1)", "2 3"] {
            assert!(eval.call::<f64>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base64_helpers_round_trip() {
        let lua = Lua::new();
        let ui: Table = lua.load(UI_LIBRARY).eval().unwrap();
        lua.globals().set("ui", ui).unwrap();
        let extras: Table = lua
            .load(crate::bundled::bundled_source("extras.lua").unwrap())
            .eval()
            .unwrap();
        let encode: Function = extras.get("_b64_encode").unwrap();
        let decode: Function = extras.get("_b64_decode").unwrap();
        use base64::Engine;
        for sample in ["", "f", "fo", "foo", "hello world", "привет"] {
            let expected = base64::engine::general_purpose::STANDARD.encode(sample);
            assert_eq!(encode.call::<String>(sample).unwrap(), expected, "{sample}");
            assert_eq!(decode.call::<String>(expected).unwrap(), sample);
        }
    }

    #[test]
    fn ui_library_helpers_work() {
        let lua = Lua::new();
        let ui: Table = lua.load(UI_LIBRARY).eval().unwrap();
        let parse: Function = ui.get("parse_duration").unwrap();
        assert_eq!(parse.call::<Option<i64>>("1h30m").unwrap(), Some(5400));
        assert_eq!(parse.call::<Option<i64>>("45").unwrap(), Some(45));
        assert_eq!(parse.call::<Option<i64>>("soon").unwrap(), None);
        let mono: Function = ui.get("mono").unwrap();
        assert_eq!(mono.call::<String>("a`b").unwrap(), "`a'b`");
        let bar: Function = ui.get("bar").unwrap();
        assert_eq!(bar.call::<String>((0.5, 4)).unwrap(), "▰▰▱▱");
    }

    #[test]
    fn ui_tables_and_sparklines() {
        let lua = Lua::new();
        let ui: Table = lua.load(UI_LIBRARY).eval().unwrap();
        lua.globals().set("ui", ui).unwrap();
        let table: String = lua
            .load(r#"return ui.table({ { "name", "score" }, { "Ann", 12 }, { "Bob", 7 } }, { header = true })"#)
            .eval()
            .unwrap();
        assert_eq!(
            table,
            "```\nname  score\n----  -----\nAnn      12\nBob       7\n```"
        );
        let spark: String = lua
            .load(r#"return ui.sparkline({ 1, 5, 9 })"#)
            .eval()
            .unwrap();
        assert_eq!(spark, "▁▅█");
        let flat: String = lua.load(r#"return ui.sparkline({ 3, 3 })"#).eval().unwrap();
        assert_eq!(flat, "▄▄");
        let empty: String = lua.load(r#"return ui.sparkline({})"#).eval().unwrap();
        assert_eq!(empty, "");
    }

    #[test]
    fn enum_variants_get_snake_case_names() {
        use grammers_client::tl;
        let pin = tl::enums::MessageAction::PinMessage;
        assert_eq!(context::variant_name(&pin), "pin_message");
        let title =
            tl::enums::MessageAction::ChatEditTitle(tl::types::MessageActionChatEditTitle {
                title: "x".into(),
            });
        assert_eq!(context::variant_name(&title), "chat_edit_title");
    }
}
