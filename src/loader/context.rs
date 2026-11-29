use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message as TelegramMessage};
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_client::update::Message;
use grammers_client::Client;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use mlua::{LuaSerdeExt, UserData, UserDataMethods};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::config::{db_key, env_key};
use crate::database::Database;
use crate::runtime::RuntimeState;
use crate::telegram;

use super::manifest::ModuleManifest;
mod ext;
mod platform;
mod read;

use super::quota::{self, Action};
use super::scope::Scope;
use super::{http, installer, Account, Loader};

const GROUP_INFO_SCAN_LIMIT: usize = 20_000;
const GROUP_INFO_SEARCH_PAGE_LIMIT: i32 = 100;

/// Namespace of a sandboxed module in the database: `mod.<module>.<key>`. A sandboxed module
/// sees only its own keys, so it cannot read or change data of other modules or the core.
pub(crate) const SANDBOX_KEY_PREFIX: &str = "mod.";

pub(crate) fn key_namespace(module: &str) -> String {
    format!("{SANDBOX_KEY_PREFIX}{module}.")
}

/// Whether a sandboxed module may use `path`, relative to the data directory `base`. The text
/// of the path must name a file inside an allowed directory, and when the file exists its real
/// location must too, so a symbolic link inside the directory cannot point elsewhere.
fn sandbox_file_allowed(base: &Path, path: &str, extra: Option<&str>) -> bool {
    let normalized = path.replace('\\', "/");
    let Some(dir) = SANDBOX_FILE_DIRS
        .iter()
        .copied()
        .chain(extra)
        .find(|dir| normalized.starts_with(*dir))
    else {
        return false;
    };
    if normalized.split('/').any(|part| part == "..") {
        return false;
    }
    match std::fs::canonicalize(base.join(&normalized)) {
        Ok(real) => std::fs::canonicalize(base.join(dir)).is_ok_and(|root| real.starts_with(root)),
        Err(_) => true,
    }
}
/// Where a sandboxed module may read files from: what it downloaded itself. Everything else in
/// the data directory is sessions, keys, the database, or archives.
const SANDBOX_FILE_DIRS: &[&str] = &["data/downloads/"];
/// Environment variables I keep from sandboxed modules even with the `secrets` permission.
const CORE_SECRETS: &[&str] = &[env_key::TELOXIDE_TOKEN, env_key::FLY_MASTER_PASSWORD];

/// I cap scheduled messages at the longest delay Telegram accepts.
const MAX_SCHEDULE_SECONDS: u64 = 365 * 24 * 60 * 60;

#[derive(Clone)]
pub struct Ctx {
    pub client: Client,
    pub db: Arc<Database>,
    pub runtime: Arc<RuntimeState>,
    pub(super) modules_dir: std::path::PathBuf,
    loader: Arc<Loader>,
    session_file: String,
    own_user_id: Option<PeerId>,
    module_name: String,
    permissions: Vec<String>,
    scopes: std::collections::BTreeMap<String, Scope>,
    trusted: bool,
    /// The chat of the message the call is about, in the Bot API format.
    chat_id: Option<i64>,
    /// A command the owner just sent, which may wait for a permission answer.
    interactive: bool,
    /// How many `ctx:call` levels led to this call.
    call_depth: u8,
    pub message: Arc<Mutex<Option<Message>>>,
}

impl Ctx {
    pub fn new(loader: Arc<Loader>, account: &Account, manifest: &ModuleManifest) -> Self {
        Self {
            client: account.client.clone(),
            db: Arc::clone(&loader.services.db),
            runtime: Arc::clone(&loader.services.runtime),
            modules_dir: loader.modules_dir().to_path_buf(),
            session_file: account.session_file.clone(),
            own_user_id: account.own_user_id.get().copied(),
            loader,
            module_name: manifest.name.clone(),
            permissions: manifest.permissions.clone(),
            scopes: manifest.scopes.clone(),
            trusted: manifest.trusted,
            chat_id: None,
            interactive: false,
            call_depth: 0,
            message: Arc::new(Mutex::new(None)),
        }
    }

    /// The chat an event is about, for chat scopes, when there is no message for it.
    pub fn with_chat(self, chat: Option<i64>) -> Self {
        Self {
            chat_id: chat,
            ..self
        }
    }

    /// The depth of a call made through `ctx:call`.
    pub fn with_depth(self, depth: u8) -> Self {
        Self {
            call_depth: depth,
            ..self
        }
    }

    /// Marks the call as a command, which may wait for a permission answer.
    pub fn interactive(self) -> Self {
        Self {
            interactive: true,
            ..self
        }
    }

    pub fn with_message(self, msg: Message) -> Self {
        Self {
            chat_id: Some(msg.peer_id().bot_api_dialog_id()),
            message: Arc::new(Mutex::new(Some(msg))),
            ..self
        }
    }

    fn has_permission(&self, permission: &str, chat: Option<i64>) -> bool {
        super::scope::allows(
            self.trusted,
            &self.permissions,
            &self.scopes,
            permission,
            &self.session_file,
            chat,
        )
    }

    async fn require_permission(&self, permission: &str) -> mlua::Result<()> {
        self.require(permission, None, self.chat_id).await
    }

    /// `network` for a request to `url`, so a host scope applies and a request can offer to
    /// allow just that host.
    async fn require_network(&self, url: &str) -> mlua::Result<()> {
        self.require("network", Some(http::host_of(url)), self.chat_id)
            .await
    }

    /// Checks a permission. When it is missing, a sandboxed module asks the owner through the
    /// inbox: a command waits for the answer, a background call fails at once.
    async fn require(
        &self,
        permission: &str,
        host: Option<String>,
        chat: Option<i64>,
    ) -> mlua::Result<()> {
        let in_host_scope = || match (&host, self.scopes.get(permission)) {
            (Some(host), Some(scope)) if !scope.hosts.is_empty() => scope
                .hosts
                .iter()
                .any(|pattern| super::scope::host_matches(pattern, host)),
            _ => true,
        };
        let allowed = self.has_permission(permission, chat) && (self.trusted || in_host_scope());
        if self.trusted {
            return Ok(());
        }
        let requests = &self.loader.requests;
        let allowed =
            allowed || requests.allowed_once(&self.module_name, permission, host.as_deref());
        self.loader
            .usage
            .record(&self.module_name, permission, allowed);
        if allowed {
            return Ok(());
        }
        let refusal = |detail: String| {
            let target = host
                .as_deref()
                .map(|host| format!(" for {host}"))
                .unwrap_or_default();
            mlua::Error::runtime(format!(
                "module '{}' needs permission '{permission}'{target}{detail}",
                self.module_name
            ))
        };
        let denied = super::requests::denied_set(&self.db.get(super::requests::DENIED_KEY).await);
        if denied.contains(&super::requests::denied_entry(
            &self.module_name,
            permission,
        )) {
            return Err(refusal(", which the owner refused".to_string()));
        }
        let subject = super::requests::Subject {
            module: self.module_name.clone(),
            permission: permission.to_string(),
            host: host.clone(),
            chat,
            account: self.session_file.clone(),
        };
        let (id, mut answer) = match requests.open(subject.clone()) {
            super::requests::Opened::New(id, answer) => {
                self.loader.post_request(id, &subject).await;
                (id, answer)
            }
            super::requests::Opened::Existing(id, answer) => (id, answer),
        };
        let prefix = self.prefix().await;
        let waiting =
            format!(". Request #{id} waits in the panel inbox, or send {prefix}grant {id}");
        if !self.interactive {
            return Err(refusal(waiting));
        }
        let _ = edit_current_message(
            self,
            &format!(
                "{} `{}` asks for `{permission}`{}. Answer in the panel inbox or with `{prefix}grant {id}`.",
                crate::premium::icon("wait"),
                self.module_name,
                host.as_deref().map(|h| format!(" ({h})")).unwrap_or_default()
            ),
        )
        .await;
        let decision = tokio::time::timeout(super::requests::WAIT, async {
            loop {
                let current = *answer.borrow_and_update();
                if current != super::requests::Decision::Pending {
                    return current;
                }
                if answer.changed().await.is_err() {
                    return super::requests::Decision::Denied;
                }
            }
        })
        .await;
        match decision {
            Ok(super::requests::Decision::Allowed) => Ok(()),
            Ok(_) => Err(refusal(", which the owner refused".to_string())),
            Err(_) => Err(refusal(waiting)),
        }
    }

    async fn check_quota(&self, key: &str, value: &serde_json::Value) -> mlua::Result<()> {
        let size = serde_json::to_string(value).map_or(0, |text| text.len());
        if size > quota::MAX_VALUE_BYTES {
            return Err(mlua::Error::runtime(format!(
                "module '{}' tried to store {size} bytes under one key, the limit is {}",
                self.module_name,
                quota::MAX_VALUE_BYTES
            )));
        }
        if self.db.get(key).await.is_null()
            && self.db.keys_with_prefix(&self.key_namespace()).await.len() >= quota::MAX_KEYS
        {
            return Err(mlua::Error::runtime(format!(
                "module '{}' already keeps {} keys, delete some before adding more",
                self.module_name,
                quota::MAX_KEYS
            )));
        }
        Ok(())
    }

    fn throttle(&self, action: Action) -> mlua::Result<()> {
        if self.trusted {
            return Ok(());
        }
        self.loader
            .rate
            .take(&self.module_name, action)
            .map_err(mlua::Error::runtime)
    }

    fn reach(&self) -> http::Reach {
        if self.trusted {
            return http::Reach::Any;
        }
        match self.scopes.get("network") {
            Some(scope) if !scope.hosts.is_empty() => {
                match self.loader.requests.once_hosts(&self.module_name) {
                    None => http::Reach::Public,
                    Some(extra) => {
                        let mut hosts = scope.hosts.clone();
                        hosts.extend(extra);
                        http::Reach::Hosts(hosts.into())
                    }
                }
            }
            _ => http::Reach::Public,
        }
    }

    async fn require_admin(&self) -> mlua::Result<()> {
        self.require_permission("core.admin").await
    }

    /// Database key behind a module key: unchanged for trusted modules, inside the module
    /// namespace for sandboxed ones.
    fn storage_key(&self, key: &str) -> String {
        format!("{}{key}", self.key_namespace())
    }

    fn key_namespace(&self) -> String {
        if self.trusted {
            String::new()
        } else {
            key_namespace(&self.module_name)
        }
    }

    fn check_file(&self, path: &str) -> mlua::Result<()> {
        let own = platform::module_dir(&self.module_name);
        if self.trusted || sandbox_file_allowed(Path::new("."), path, Some(&own)) {
            return Ok(());
        }
        Err(mlua::Error::runtime(format!(
            "module '{}' may only read files from {} and {own}",
            self.module_name,
            SANDBOX_FILE_DIRS.join(", ")
        )))
    }

    async fn current_message(&self) -> Option<Message> {
        self.message.lock().await.as_ref().cloned()
    }

    async fn current_peer(&self) -> anyhow::Result<PeerRef> {
        let msg = self
            .current_message()
            .await
            .ok_or_else(|| anyhow::anyhow!("no message context"))?;
        telegram::resolve_message_peer(&self.client, &msg).await
    }

    async fn account_handle(&self) -> anyhow::Result<crate::account_tools::AccountHandle> {
        self.loader
            .services
            .accounts
            .by_session(&self.session_file)
            .await
            .ok_or_else(|| anyhow::anyhow!("this account is not registered yet"))
    }

    async fn lang(&self) -> crate::i18n::Lang {
        crate::core_settings::language(&self.db).await
    }

    async fn prefix(&self) -> String {
        crate::core_settings::prefixes(&self.db)
            .await
            .into_iter()
            .next()
            .unwrap_or_else(|| ".".to_string())
    }
}

fn rt<E: std::fmt::Display>(error: E) -> mlua::Error {
    mlua::Error::runtime(error.to_string())
}

fn custom_emoji_table(
    lua: &mlua::Lua,
    text: &str,
    entities: Option<&Vec<tl::enums::MessageEntity>>,
) -> mlua::Result<mlua::Table> {
    let list = lua.create_table()?;
    for (index, (id, emoji)) in crate::premium::custom_emoji_in(text, entities)
        .into_iter()
        .enumerate()
    {
        let item = lua.create_table()?;
        item.set("id", id.to_string())?;
        item.set("emoji", emoji)?;
        list.set(index + 1, item)?;
    }
    Ok(list)
}

/// I build the Lua view of a message for `ctx:message()` and `on_message` handlers.
pub fn message_table(
    lua: &mlua::Lua,
    msg: &grammers_client::message::Message,
    own_user_id: Option<PeerId>,
    is_command: bool,
) -> mlua::Result<mlua::Table> {
    let table = lua.create_table()?;
    let kind = msg.peer_id().kind();
    table.set("id", msg.id())?;
    table.set("chat_id", msg.peer_id().bot_api_dialog_id())?;
    table.set("text", msg.text())?;
    table.set("outgoing", msg.outgoing())?;
    table.set("mentioned", msg.mentioned())?;
    table.set(
        "is_private",
        matches!(kind, PeerKind::User | PeerKind::UserSelf),
    )?;
    table.set("is_saved", matches!(kind, PeerKind::UserSelf))?;
    table.set(
        "is_group",
        matches!(kind, PeerKind::Chat | PeerKind::Channel),
    )?;
    table.set("is_command", is_command)?;
    table.set("date", msg.date().timestamp())?;
    table.set("has_media", msg.media().is_some())?;
    if let Some(media) = msg.media() {
        table.set("media_type", media_type(&media))?;
    }
    table.set("entities", entities_table(lua, msg)?)?;
    if let Some(tl::enums::MessageFwdHeader::Header(header)) = msg.forward_header() {
        let forward = lua.create_table()?;
        if let Some(from) = &header.from_id {
            forward.set("sender_id", super::events::peer_chat_id(from))?;
        }
        if let Some(name) = &header.from_name {
            forward.set("name", name.as_str())?;
        }
        forward.set("date", header.date)?;
        table.set("forward_from", forward)?;
    }
    if let Some(tl::enums::MessageReplyHeader::Header(header)) = msg.reply_header() {
        if header.forum_topic {
            if let Some(thread) = header.reply_to_top_id.or(header.reply_to_msg_id) {
                table.set("thread_id", thread)?;
            }
        }
    }
    table.set(
        "custom_emoji",
        custom_emoji_table(lua, msg.text(), msg.fmt_entities())?,
    )?;
    if let Some(reply_to) = msg.reply_to_message_id() {
        table.set("reply_to_id", reply_to)?;
    }
    if let Some(sender_id) = msg.sender_id() {
        table.set("sender_id", sender_id.bot_api_dialog_id())?;
        table.set(
            "from_self",
            Some(sender_id) == own_user_id || msg.outgoing(),
        )?;
    } else {
        table.set("from_self", msg.outgoing())?;
    }
    if let Some(sender) = msg.sender() {
        if let Some(name) = sender.name() {
            table.set("sender_name", name)?;
        }
        if let Some(username) = sender.username() {
            table.set("sender_username", username)?;
        }
        if let Peer::User(user) = sender {
            table.set("sender_is_bot", user.is_bot())?;
        }
    }
    if let Some(peer) = msg.peer() {
        if let Some(name) = peer.name() {
            table.set("chat_title", name)?;
        }
    }
    if let Some(action) = msg.action() {
        let (name, users) = match action {
            tl::enums::MessageAction::ChatAddUser(add) => ("join", add.users.clone()),
            tl::enums::MessageAction::ChatJoinedByLink(_)
            | tl::enums::MessageAction::ChatJoinedByRequest => (
                "join",
                msg.sender_id()
                    .map(|id| id.bot_api_dialog_id())
                    .into_iter()
                    .collect(),
            ),
            tl::enums::MessageAction::ChatDeleteUser(left) => ("leave", vec![left.user_id]),
            _ => ("other", Vec::new()),
        };
        table.set("action", name)?;
        table.set("action_type", variant_name(action))?;
        table.set("action_users", users)?;
    }
    Ok(table)
}

/// `snake_case` name of an enum variant from its `Debug` form, such as `chat_edit_title`.
pub(crate) fn variant_name<T: std::fmt::Debug>(value: &T) -> String {
    let debug = format!("{value:?}");
    let name = debug.split(['(', ' ', '{']).next().unwrap_or_default();
    let mut out = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn media_type(media: &Media) -> &'static str {
    match media {
        Media::Photo(_) => "photo",
        Media::Sticker(_) => "sticker",
        Media::Contact(_) => "contact",
        Media::Poll(_) => "poll",
        Media::Geo(_) | Media::GeoLive(_) => "location",
        Media::Dice(_) => "dice",
        Media::Venue(_) => "venue",
        Media::WebPage(_) => "webpage",
        Media::Document(document) => document_kind(&document.raw),
        _ => "other",
    }
}

fn document_kind(raw: &tl::types::MessageMediaDocument) -> &'static str {
    let Some(tl::enums::Document::Document(document)) = &raw.document else {
        return "document";
    };
    let mut kind = "document";
    for attribute in &document.attributes {
        match attribute {
            tl::enums::DocumentAttribute::Audio(audio) => {
                kind = if audio.voice { "voice" } else { "audio" };
            }
            tl::enums::DocumentAttribute::Video(video) => {
                if kind == "document" {
                    kind = if video.round_message {
                        "round"
                    } else {
                        "video"
                    };
                }
            }
            tl::enums::DocumentAttribute::Animated => kind = "gif",
            tl::enums::DocumentAttribute::Sticker(_) => kind = "sticker",
            _ => {}
        }
    }
    kind
}

/// Links, mentions, hashtags, and formatting of a message, with the text they cover.
fn entities_table(
    lua: &mlua::Lua,
    msg: &grammers_client::message::Message,
) -> mlua::Result<mlua::Table> {
    use tl::enums::MessageEntity as E;
    let list = lua.create_table()?;
    let Some(entities) = msg.fmt_entities() else {
        return Ok(list);
    };
    let utf16 = msg.text().encode_utf16().collect::<Vec<u16>>();
    for (index, entity) in entities.iter().enumerate() {
        let (offset, length) = match entity {
            E::Unknown(e) => (e.offset, e.length),
            E::Mention(e) => (e.offset, e.length),
            E::Hashtag(e) => (e.offset, e.length),
            E::BotCommand(e) => (e.offset, e.length),
            E::Url(e) => (e.offset, e.length),
            E::Email(e) => (e.offset, e.length),
            E::Bold(e) => (e.offset, e.length),
            E::Italic(e) => (e.offset, e.length),
            E::Code(e) => (e.offset, e.length),
            E::Pre(e) => (e.offset, e.length),
            E::TextUrl(e) => (e.offset, e.length),
            E::MentionName(e) => (e.offset, e.length),
            E::InputMessageEntityMentionName(e) => (e.offset, e.length),
            E::Phone(e) => (e.offset, e.length),
            E::Cashtag(e) => (e.offset, e.length),
            E::Underline(e) => (e.offset, e.length),
            E::Strike(e) => (e.offset, e.length),
            E::BankCard(e) => (e.offset, e.length),
            E::Spoiler(e) => (e.offset, e.length),
            E::CustomEmoji(e) => (e.offset, e.length),
            E::Blockquote(e) => (e.offset, e.length),
            #[allow(unreachable_patterns)]
            _ => continue,
        };
        let item = lua.create_table()?;
        let kind = variant_name(entity);
        item.set("type", kind.as_str())?;
        item.set("offset", offset)?;
        item.set("length", length)?;
        let start = (offset.max(0) as usize).min(utf16.len());
        let end = (start + length.max(0) as usize).min(utf16.len());
        item.set("text", String::from_utf16_lossy(&utf16[start..end]))?;
        match entity {
            E::TextUrl(e) => item.set("url", e.url.as_str())?,
            E::MentionName(e) => item.set("user_id", e.user_id)?,
            E::Pre(e) => item.set("language", e.language.as_str())?,
            E::CustomEmoji(e) => item.set("emoji_id", e.document_id.to_string())?,
            _ => {}
        }
        list.set(index + 1, item)?;
    }
    Ok(list)
}

impl UserData for Ctx {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        ext::add_methods(methods);
        read::add_methods(methods);
        platform::add_methods(methods);

        // `reply`, `answer`, and `edit` take `{ parse, split, silent, link_preview }` and return
        // the id of the last message sent, so a module can edit it later.
        methods.add_async_method(
            "reply",
            |_, ctx, (text, opts): (String, Option<mlua::Table>)| async move {
                ctx.throttle(Action::Message)?;
                let options = ext::text_options(opts.as_ref())?;
                match ctx.current_message().await {
                    Some(msg) => telegram::msg_respond_with(&ctx.runtime, &msg, &text, &options)
                        .await
                        .map_err(rt),
                    None => Ok(None),
                }
            },
        );

        methods.add_async_method(
            "answer",
            |_, ctx, (text, opts): (String, Option<mlua::Table>)| async move {
                ctx.throttle(Action::Message)?;
                let mut options = ext::text_options(opts.as_ref())?;
                let Some(msg) = ctx.current_message().await else {
                    return Ok(None);
                };
                options.reply_to = Some(msg.id());
                options.sender = ctx.own_user_id.map(|id| id.bot_api_dialog_id());
                telegram::msg_respond_with(&ctx.runtime, &msg, &text, &options)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method(
            "edit",
            |_, ctx, (text, opts): (String, Option<mlua::Table>)| async move {
                ctx.throttle(Action::Message)?;
                let options = ext::text_options(opts.as_ref())?;
                if let Some(msg) = ctx.current_message().await {
                    telegram::msg_edit_or_respond_with(&ctx.runtime, &msg, &text, &options)
                        .await
                        .map_err(rt)?;
                }
                Ok(())
            },
        );

        methods.add_async_method("delete", |_, ctx, ()| async move {
            if let Some(msg) = ctx.current_message().await {
                ctx.runtime.wait_for_telegram_send().await;
                msg.delete().await.map_err(rt)?;
            }
            Ok(())
        });

        methods.add_async_method("message", |lua, ctx, ()| async move {
            match ctx.current_message().await {
                Some(msg) => Ok(Some(message_table(&lua, &msg, ctx.own_user_id, false)?)),
                None => Ok(None),
            }
        });

        methods.add_async_method("replied", |lua, ctx, ()| async move {
            let Some(msg) = ctx.current_message().await else {
                return Ok(None);
            };
            let reply = msg.get_reply().await.map_err(rt)?;
            match reply {
                Some(reply) => {
                    let table = lua.create_table()?;
                    table.set("id", reply.id())?;
                    table.set("text", reply.text())?;
                    table.set("outgoing", reply.outgoing())?;
                    table.set("has_media", reply.media().is_some())?;
                    table.set(
                        "custom_emoji",
                        custom_emoji_table(&lua, reply.text(), reply.fmt_entities())?,
                    )?;
                    if let Some(sender_id) = reply.sender_id() {
                        table.set("sender_id", sender_id.bot_api_dialog_id())?;
                    }
                    if let Some(sender) = reply.sender() {
                        if let Some(name) = sender.name() {
                            table.set("sender_name", name)?;
                        }
                        if let Some(username) = sender.username() {
                            table.set("sender_username", username)?;
                        }
                    }
                    Ok(Some(table))
                }
                None => Ok(None),
            }
        });

        methods.add_async_method(
            "schedule",
            |_, ctx, (seconds, text, target): (u64, String, Option<String>)| async move {
                ctx.throttle(Action::Message)?;
                if !(10..=MAX_SCHEDULE_SECONDS).contains(&seconds) {
                    return Err(mlua::Error::runtime(
                        "schedule delay must be between 10 seconds and 365 days",
                    ));
                }
                let peer = match target.as_deref().unwrap_or("here") {
                    "me" | "saved" => telegram::saved_messages(),
                    _ => ctx.current_peer().await.map_err(rt)?,
                };
                let at = SystemTime::now() + Duration::from_secs(seconds);
                telegram::send_scheduled(&ctx.client, &ctx.runtime, peer, &text, at)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method("send_saved", |_, ctx, text: String| async move {
            ctx.throttle(Action::Message)?;
            telegram::send_markdown(&ctx.client, &ctx.runtime, telegram::saved_messages(), &text)
                .await
                .map_err(rt)
        });

        methods.add_async_method("pin", |_, ctx, ()| async move {
            ctx.throttle(Action::Message)?;
            ctx.require_permission("telegram.history").await?;
            let msg = ctx
                .current_message()
                .await
                .ok_or_else(|| rt("no message"))?;
            let reply = msg
                .get_reply()
                .await
                .map_err(rt)?
                .ok_or_else(|| rt("reply to the message to pin"))?;
            ctx.runtime.wait_for_telegram_send().await;
            reply.pin().await.map_err(rt)
        });

        methods.add_async_method("unpin", |_, ctx, ()| async move {
            ctx.throttle(Action::Message)?;
            ctx.require_permission("telegram.history").await?;
            let msg = ctx
                .current_message()
                .await
                .ok_or_else(|| rt("no message"))?;
            let reply = msg
                .get_reply()
                .await
                .map_err(rt)?
                .ok_or_else(|| rt("reply to the message to unpin"))?;
            ctx.runtime.wait_for_telegram_send().await;
            reply.unpin().await.map_err(rt)
        });

        methods.add_async_method("purge", |_, ctx, ()| async move {
            ctx.require_permission("telegram.history").await?;
            purge_from_reply(ctx.clone()).await.map_err(rt)
        });

        methods.add_async_method(
            "tag_all",
            |_, ctx, (text, limit): (Option<String>, Option<usize>)| async move {
                ctx.throttle(Action::Message)?;
                ctx.require_permission("telegram.history").await?;
                tag_all(ctx.clone(), text.unwrap_or_default(), limit.unwrap_or(100))
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method("react", |_, ctx, emoji: String| async move {
            ctx.throttle(Action::Message)?;
            let msg = ctx
                .current_message()
                .await
                .ok_or_else(|| rt("no message"))?;
            ctx.runtime.wait_for_telegram_send().await;
            let reaction = tl::enums::Reaction::Emoji(tl::types::ReactionEmoji { emoticon: emoji });
            msg.react(vec![reaction]).await.map_err(rt)
        });

        methods.add_async_method(
            "perm_decide",
            |_, ctx, (id, choice): (u64, String)| async move {
                ctx.require_admin().await?;
                ctx.loader
                    .decide_request(id, choice.trim())
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method("cfg", |lua, ctx, key: String| async move {
            let value = ctx.loader.config_value(&ctx.module_name, &key).await;
            super::to_lua(&lua, &value)
        });

        methods.add_async_method(
            "cfg_set",
            |lua, ctx, (key, value): (String, mlua::Value)| async move {
                let json = if value.is_nil() {
                    serde_json::Value::Null
                } else {
                    lua_to_json(&lua, value)?
                };
                let stored = ctx
                    .loader
                    .set_config_value(&ctx.module_name, &key, json)
                    .await
                    .map_err(rt)?;
                super::to_lua(&lua, &stored)
            },
        );

        methods.add_async_method("lang", |_, ctx, ()| async move {
            Ok(ctx.lang().await.code().to_string())
        });

        methods.add_async_method("prefix", |_, ctx, ()| async move { Ok(ctx.prefix().await) });

        methods.add_async_method("help", |_, ctx, query: Option<String>| async move {
            let lang = ctx.lang().await;
            let prefix = ctx.prefix().await;
            Ok(ctx
                .loader
                .help_text(query.as_deref().unwrap_or(""), lang, &prefix)
                .await)
        });

        // `opts.buttons` adds buttons to the inbox event: `{ { "Label", "data" }, ... }`. A press
        // calls `M.on_callback(ctx, data, ev)` of the module.
        methods.add_async_method(
            "notify",
            |_, ctx, (text, opts): (String, Option<mlua::Table>)| async move {
                ctx.throttle(Action::Message)?;
                let html = format!(
                    "<b>{}</b>\n{}",
                    crate::notify::escape_html(&ctx.module_name),
                    crate::notify::escape_html(&text)
                );
                let buttons = match &opts {
                    Some(opts) => opts.get::<Option<Vec<Vec<String>>>>("buttons")?,
                    None => None,
                }
                .unwrap_or_default();
                let actions = super::module_buttons(&ctx.module_name, &buttons)
                    .map_err(mlua::Error::runtime)?;
                ctx.loader
                    .services
                    .notifier
                    .send_with_actions(crate::notify::Topic::Module, &html, actions)
                    .await;
                Ok(())
            },
        );

        methods.add_async_method(
            "install_module",
            |_, ctx, (source, name): (String, Option<String>)| async move {
                ctx.require_permission("modules.install").await?;
                installer::install_module(&ctx, source, name).await
            },
        );

        methods.add_async_method(
            "install_replied_module",
            |_, ctx, name: Option<String>| async move {
                ctx.require_permission("modules.install").await?;
                installer::install_replied_module(ctx.clone(), name)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method(
            "install_plugin",
            |_, ctx, (source, name): (String, Option<String>)| async move {
                ctx.require_permission("modules.install").await?;
                installer::install_module(&ctx, source, name).await
            },
        );

        methods.add_async_method(
            "install_replied_plugin",
            |_, ctx, name: Option<String>| async move {
                ctx.require_permission("modules.install").await?;
                installer::install_replied_module(ctx.clone(), name)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_method("module_info", |lua, ctx, ()| {
            let info = serde_json::json!({
                "name": ctx.module_name.clone(),
                "permissions": ctx.permissions.clone(),
                "trusted": ctx.trusted,
            });
            super::to_lua(lua, &info)
        });

        methods.add_async_method("premium_status", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let mut status = crate::premium::status(&ctx.db).await;
            if let Some(id) = ctx.own_user_id {
                status["account_premium"] =
                    serde_json::json!(crate::premium::account_premium(id.bot_api_dialog_id()));
            }
            super::to_lua(&lua, &status)
        });

        methods.add_async_method(
            "premium_set",
            |_, ctx, (what, value, extra): (String, Option<String>, Option<String>)| async move {
                ctx.require_admin().await?;
                let value = value.unwrap_or_default();
                let result = match what.as_str() {
                    "mode" => crate::premium::set_mode(&ctx.db, &value).await.map(|_| 0),
                    "pack" => crate::premium::use_pack(&ctx.db, &ctx.client, &value).await,
                    "icon" => {
                        let id = extra.as_deref().and_then(|v| v.trim().parse::<i64>().ok());
                        crate::premium::set_icon(&ctx.db, &value, id)
                            .await
                            .map(|_| 0)
                    }
                    _ => Err(anyhow::anyhow!("unknown premium setting {what}")),
                };
                let count = result.map_err(rt)?;
                ctx.loader.refresh_premium().await.map_err(rt)?;
                Ok(count)
            },
        );

        methods.add_async_method("modules_list", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let summaries = ctx.loader.summaries().await;
            let list = summaries
                .iter()
                .map(|module| {
                    serde_json::json!({
                        "name": module.info.name,
                        "version": module.info.version,
                        "enabled": module.enabled,
                        "trusted": module.info.trusted,
                        "bundled": module.bundled,
                        "category": module.category,
                        "description": if module.help.description.is_empty() { &module.info.description } else { &module.help.description },
                        "commands": module.info.commands,
                        "settings": module.config.len(),
                    })
                })
                .collect::<Vec<_>>();
            super::to_lua(&lua, &list)
        });

        methods.add_async_method(
            "module_set_enabled",
            |_, ctx, (name, enabled): (String, bool)| async move {
                ctx.require_admin().await?;
                ctx.loader.set_enabled(&name, enabled).await.map_err(rt)
            },
        );

        methods.add_async_method("module_reload", |_, ctx, name: String| async move {
            ctx.require_admin().await?;
            ctx.loader.reload(&name).await.map_err(rt)
        });

        methods.add_async_method("module_remove", |_, ctx, name: String| async move {
            ctx.require_admin().await?;
            ctx.loader.remove(&name).await.map_err(rt)
        });

        methods.add_async_method(
            "module_restore",
            |lua, ctx, name: Option<String>| async move {
                ctx.require_admin().await?;
                let restored =
                    crate::bundled::restore(&ctx.modules_dir, name.as_deref()).map_err(rt)?;
                super::to_lua(&lua, &restored)
            },
        );

        methods.add_async_method("module_config", |lua, ctx, name: String| async move {
            ctx.require_admin().await?;
            let summary = ctx
                .loader
                .summaries()
                .await
                .into_iter()
                .find(|module| module.info.name == name)
                .ok_or_else(|| rt(format!("unknown module '{name}'")))?;
            let entries = summary
                .config
                .iter()
                .map(|entry| {
                    let shown = if entry.field.secret {
                        crate::loader::meta::display_value(&entry.field, &if entry.is_set { serde_json::Value::Bool(true) } else { serde_json::Value::Null })
                    } else {
                        crate::loader::meta::display_value(&entry.field, &entry.value)
                    };
                    serde_json::json!({
                        "key": entry.field.key,
                        "type": entry.field.kind,
                        "value": shown,
                        "default": crate::loader::meta::display_value(&entry.field, &entry.field.default),
                        "description": entry.field.description,
                        "options": entry.field.options,
                        "secret": entry.field.secret,
                        "required": entry.field.required,
                        "is_set": !crate::loader::meta::is_blank(&entry.value),
                    })
                })
                .collect::<Vec<_>>();
            super::to_lua(&lua, &entries)
        });

        methods.add_async_method(
            "module_config_set",
            |_, ctx, (name, key, value): (String, String, Option<String>)| async move {
                ctx.require_admin().await?;
                let raw = value
                    .map(serde_json::Value::String)
                    .unwrap_or(serde_json::Value::Null);
                let stored = ctx
                    .loader
                    .set_config_value(&name, &key, raw)
                    .await
                    .map_err(rt)?;
                let field = ctx
                    .loader
                    .config_fields(&name)
                    .await
                    .and_then(|fields| fields.into_iter().find(|field| field.key == key));
                Ok(match field {
                    Some(field) => crate::loader::meta::display_value(&field, &stored),
                    None => stored.to_string(),
                })
            },
        );

        methods.add_async_method("prefixes", |lua, ctx, ()| async move {
            super::to_lua(&lua, &crate::core_settings::prefixes(&ctx.db).await)
        });

        methods.add_async_method("set_prefixes", |lua, ctx, values: Vec<String>| async move {
            ctx.require_admin().await?;
            let stored = crate::core_settings::set_prefixes(&ctx.db, &values)
                .await
                .map_err(rt)?;
            super::to_lua(&lua, &stored)
        });

        methods.add_async_method("set_lang", |_, ctx, code: String| async move {
            ctx.require_admin().await?;
            let lang = crate::i18n::Lang::parse(&code);
            crate::core_settings::set_language(&ctx.db, lang)
                .await
                .map_err(rt)?;
            Ok(lang.code().to_string())
        });

        methods.add_async_method("sudo_list", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            super::to_lua(&lua, &crate::core_settings::sudo_users(&ctx.db).await)
        });

        methods.add_async_method("sudo_set", |_, ctx, users: Vec<i64>| async move {
            ctx.require_admin().await?;
            crate::core_settings::set_sudo_users(&ctx.db, &users)
                .await
                .map_err(rt)
        });

        methods.add_async_method("panel_link", |_, ctx, ()| async move {
            ctx.require_admin().await?;
            Ok(ctx.loader.services.panel_link().await)
        });

        methods.add_async_method("restart", |_, ctx, ()| async move {
            ctx.require_admin().await?;
            request_restart(&ctx).await.map_err(rt)?;
            Ok(())
        });

        methods.add_async_method("check_update", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let source = crate::updater::is_source_checkout();
            let info = if source {
                serde_json::json!({ "current": crate::VERSION, "source_checkout": true })
            } else {
                let release = crate::updater::latest_release().await.map_err(rt)?;
                serde_json::json!({
                    "current": crate::VERSION,
                    "latest": release.version,
                    "newer": crate::updater::is_newer(&release.version, crate::VERSION),
                    "notes": release.notes,
                    "url": release.page_url,
                    "has_binary": release.binary_url.is_some(),
                    "source_checkout": false,
                })
            };
            super::to_lua(&lua, &info)
        });

        methods.add_async_method("self_update", |_, ctx, ()| async move {
            ctx.require_admin().await?;
            let release = crate::updater::latest_release().await.map_err(rt)?;
            if !crate::updater::is_newer(&release.version, crate::VERSION) {
                return Ok(false);
            }
            crate::updater::install(&release).await.map_err(rt)?;
            request_restart(&ctx).await.map_err(rt)?;
            Ok(true)
        });

        methods.add_async_method("account", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let handle = ctx.account_handle().await.map_err(rt)?;
            super::to_lua(
                &lua,
                &serde_json::json!({
                    "id": handle.user_id,
                    "name": handle.name,
                    "session": handle.session_file,
                }),
            )
        });

        methods.add_async_method("account_counts", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let handle = ctx.account_handle().await.map_err(rt)?;
            let counts = crate::account_tools::counts(&handle).await.map_err(rt)?;
            super::to_lua(&lua, &counts)
        });

        methods.add_async_method(
            "cleanup_preview",
            |lua, ctx, options: mlua::Value| async move {
                ctx.require_admin().await?;
                let options: crate::account_tools::CleanupOptions = lua.from_value(options)?;
                if options.is_empty() {
                    return Err(rt(
                        "choose at least one of: contacts, groups, channels, private_chats, bots",
                    ));
                }
                let handle = ctx.account_handle().await.map_err(rt)?;
                let plan = crate::account_tools::plan_cleanup(&handle, &options)
                    .await
                    .map_err(rt)?;
                use crate::account_tools::DialogKind as K;
                let sample = plan
                    .dialogs
                    .iter()
                    .take(15)
                    .map(|d| d.title.clone())
                    .collect::<Vec<_>>();
                let summary = serde_json::json!({
                    "contacts": plan.contacts.len(),
                    "users": plan.count(K::User),
                    "bots": plan.count(K::Bot),
                    "groups": plan.count(K::Group) + plan.count(K::Supergroup),
                    "channels": plan.count(K::Channel),
                    "kept": plan.kept,
                    "owned": plan.owned_skipped,
                    "total": plan.total(),
                    "sample": sample,
                });
                let code = ctx
                    .loader
                    .services
                    .accounts
                    .store_plan(handle.user_id, options, plan)
                    .await;
                let mut summary = summary;
                summary["code"] = serde_json::Value::String(code);
                super::to_lua(&lua, &summary)
            },
        );

        methods.add_async_method("cleanup_run", |_, ctx, code: String| async move {
            ctx.require_admin().await?;
            let services = Arc::clone(&ctx.loader.services);
            let (user_id, options, plan) = services
                .accounts
                .take_plan(&code)
                .await
                .ok_or_else(|| rt("unknown or expired confirmation code; run a new preview"))?;
            let handle = services
                .accounts
                .get(user_id)
                .await
                .ok_or_else(|| rt("that account is no longer connected"))?;
            let job = services
                .jobs
                .start("cleanup", "Account cleanup", &handle.name)
                .await;
            let id = job.id().to_string();
            services.spawn_job(
                job.clone(),
                crate::account_tools::run_cleanup(handle, plan, options, job),
            );
            Ok(id)
        });

        methods.add_async_method(
            "account_bulk",
            |_, ctx, (action, days): (String, Option<u32>)| async move {
                ctx.require_admin().await?;
                let action = crate::account_tools::BulkAction::parse(&action).ok_or_else(|| {
                    rt("unknown action; use read_all, archive_inactive, mute_all, export")
                })?;
                let handle = ctx.account_handle().await.map_err(rt)?;
                let services = Arc::clone(&ctx.loader.services);
                let job = services
                    .jobs
                    .start("bulk", action.title(), &handle.name)
                    .await;
                let id = job.id().to_string();
                services.spawn_job(
                    job.clone(),
                    crate::account_tools::run_bulk(handle, action, days.unwrap_or(30), job),
                );
                Ok(id)
            },
        );

        methods.add_async_method("persona_kinds", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let lang = ctx.lang().await;
            let list = crate::persona::Kind::ALL
                .iter()
                .map(|kind| {
                    serde_json::json!({
                        "key": kind.key(),
                        "title": kind.title(lang),
                        "emoji": kind.emoji(),
                    })
                })
                .collect::<Vec<_>>();
            super::to_lua(&lua, &list)
        });

        methods.add_async_method("persona_check", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let handle = ctx.account_handle().await.map_err(rt)?;
            let check = crate::persona::check(&handle, &ctx.db).await.map_err(rt)?;
            super::to_lua(&lua, &check)
        });

        methods.add_async_method("persona_apply", |lua, ctx, kind: String| async move {
            ctx.require_admin().await?;
            let kind = crate::persona::Kind::parse(&kind).ok_or_else(|| {
                rt("unknown persona; use anime, tiktok, osint, anon, music, art or random")
            })?;
            let handle = ctx.account_handle().await.map_err(rt)?;
            let report = crate::persona::apply(&handle, &ctx.db, kind)
                .await
                .map_err(|error| rt(format!("{error:#}")))?;
            ctx.loader
                .services
                .accounts
                .forget_avatar(handle.user_id)
                .await;
            super::to_lua(&lua, &report)
        });

        methods.add_async_method("persona_restore", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let handle = ctx.account_handle().await.map_err(rt)?;
            let report = crate::persona::restore(&handle, &ctx.db)
                .await
                .map_err(|error| rt(format!("{error:#}")))?;
            ctx.loader
                .services
                .accounts
                .forget_avatar(handle.user_id)
                .await;
            super::to_lua(&lua, &report)
        });

        methods.add_async_method("persona_status", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let handle = ctx.account_handle().await.map_err(rt)?;
            match crate::persona::status(&ctx.db, handle.user_id).await {
                Some(status) => super::to_lua(&lua, &status),
                None => Ok(mlua::Value::Nil),
            }
        });

        methods.add_async_method("jobs", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let mut jobs = ctx.loader.services.jobs.list().await;
            jobs.truncate(10);
            for job in &mut jobs {
                let keep = job.log.len().saturating_sub(5);
                job.log.drain(..keep);
            }
            super::to_lua(&lua, &jobs)
        });

        methods.add_async_method("job_cancel", |_, ctx, id: String| async move {
            ctx.require_admin().await?;
            Ok(ctx.loader.services.jobs.cancel(id.trim()).await)
        });

        methods.add_async_method(
            "profile_update",
            |lua, ctx, update: mlua::Value| async move {
                ctx.require_admin().await?;
                let update: crate::account_tools::ProfileUpdate = lua.from_value(update)?;
                let handle = ctx.account_handle().await.map_err(rt)?;
                crate::account_tools::update_profile(&handle, &update)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method("auto_rules", |lua, ctx, ()| async move {
            ctx.require_admin().await?;
            let rules = crate::automations::load_rules(&ctx.loader.services).await;
            super::to_lua(&lua, &rules)
        });

        methods.add_async_method("auto_save", |lua, ctx, rule: mlua::Value| async move {
            ctx.require_admin().await?;
            let mut rule: crate::automations::Rule = lua.from_value(rule)?;
            if rule.accounts.is_empty() {
                if let Ok(handle) = ctx.account_handle().await {
                    rule.accounts = vec![handle.user_id];
                }
            }
            let saved = crate::automations::upsert_rule(&ctx.loader.services, rule)
                .await
                .map_err(rt)?;
            super::to_lua(&lua, &saved)
        });

        methods.add_async_method(
            "auto_toggle",
            |_, ctx, (id, enabled): (String, bool)| async move {
                ctx.require_admin().await?;
                crate::automations::set_enabled(&ctx.loader.services, &id, enabled)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method("auto_delete", |_, ctx, id: String| async move {
            ctx.require_admin().await?;
            crate::automations::delete_rule(&ctx.loader.services, &id)
                .await
                .map_err(rt)
        });

        methods.add_async_method("uptime_seconds", |_, ctx, ()| async move {
            Ok(ctx.runtime.uptime_seconds())
        });

        methods.add_method("sha256", |_, _, text: mlua::String| {
            Ok(crate::loader::manifest::source_sha256(
                &text.to_string_lossy(),
            ))
        });

        methods.add_method("uuid", |_, _, ()| Ok(uuid::Uuid::new_v4().to_string()));

        methods.add_method("now_ms", |_, _, ()| {
            Ok(SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0))
        });

        methods.add_async_method("runtime_stats", |lua, ctx, ()| async move {
            let accounts = ctx.runtime.accounts().await;
            let stats = serde_json::json!({
                "version": crate::VERSION,
                "uptime_seconds": ctx.runtime.uptime_seconds(),
                "cpu_percent": ctx.runtime.process_cpu_percent().await,
                "memory_bytes": crate::runtime::process_memory_bytes(),
                "updates_seen": ctx.runtime.updates_seen(),
                "commands_seen": ctx.runtime.commands_seen(),
                "errors_seen": ctx.runtime.errors_seen(),
                "modules": ctx.loader.module_names().await.len(),
                "accounts": accounts.len(),
                "top_commands": ctx.runtime.top_commands(5),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "session": ctx.session_file.clone(),
            });
            super::to_lua(&lua, &stats)
        });

        methods.add_async_method("sanitize", |_, ctx, text: String| async move {
            Ok(sanitize_text(&ctx, &text).await)
        });

        methods.add_async_method("message_text", |_, ctx, ()| async move {
            let guard = ctx.message.lock().await;
            Ok(guard
                .as_ref()
                .map(|message| message.text().to_string())
                .unwrap_or_default())
        });

        methods.add_async_method("replied_text", |_, ctx, ()| async move {
            let guard = ctx.message.lock().await;
            let Some(message) = guard.as_ref() else {
                return Ok(String::new());
            };
            let reply = message.get_reply().await.map_err(rt)?;
            Ok(reply
                .as_ref()
                .map(|message| message.text().to_string())
                .unwrap_or_default())
        });

        methods.add_async_method("http_get", |_, ctx, url: String| async move {
            ctx.throttle(Action::Network)?;
            ctx.require_network(&url).await?;
            http::text(ctx.reach(), "GET", &url, None, Vec::new())
                .await
                .map_err(rt)
        });

        methods.add_async_method("http_json_get", |lua, ctx, url: String| async move {
            ctx.throttle(Action::Network)?;
            ctx.require_network(&url).await?;
            let value = http::json(ctx.reach(), "GET", &url, None, Vec::new())
                .await
                .map_err(rt)?;
            super::to_lua(&lua, &value)
        });

        methods.add_async_method(
            "http_request",
            |_,
             ctx,
             (method, url, body, headers): (
                String,
                String,
                Option<String>,
                Option<mlua::Table>,
            )| async move {
                ctx.throttle(Action::Network)?;
                ctx.require_network(&url).await?;
                let headers = header_pairs(headers)?;
                http::text(ctx.reach(), &method, &url, body, headers)
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method(
            "http_json_request",
            |lua,
             ctx,
             (method, url, body, headers): (
                String,
                String,
                Option<String>,
                Option<mlua::Table>,
            )| async move {
                ctx.throttle(Action::Network)?;
                ctx.require_network(&url).await?;
                let headers = header_pairs(headers)?;
                let value = http::json(ctx.reach(), &method, &url, body, headers)
                    .await
                    .map_err(rt)?;
                super::to_lua(&lua, &value)
            },
        );

        methods.add_async_method(
            "http_json_multipart_file_request",
            |lua,
             ctx,
             (method, url, file_field, path, fields, headers): (
                String,
                String,
                String,
                String,
                Option<mlua::Table>,
                Option<mlua::Table>,
            )| async move {
                ctx.throttle(Action::Network)?;
                ctx.require_network(&url).await?;
                ctx.require_permission("telegram.media").await?;
                ctx.check_file(&path)?;
                let fields = field_pairs(fields)?;
                let headers = header_pairs(headers)?;
                let value = http_multipart_json(
                    ctx.reach(),
                    &method,
                    &url,
                    &file_field,
                    &path,
                    fields,
                    headers,
                )
                .await
                .map_err(rt)?;
                super::to_lua(&lua, &value)
            },
        );

        // I never raise for network problems or HTTP statuses: modules check `res.ok` and `res.error`.
        methods.add_async_method(
            "fetch",
            |lua, ctx, (url, opts): (String, Option<mlua::Table>)| async move {
                ctx.throttle(Action::Network)?;
                ctx.require_network(&url).await?;
                let mut request = fetch_request(&lua, url, opts)?;
                request.reach = ctx.reach();
                let result = lua.create_table()?;
                match http::send(request).await {
                    Ok(response) => {
                        result.set("ok", response.ok())?;
                        result.set("status", response.status)?;
                        result.set("reason", response.reason.as_str())?;
                        result.set("url", response.url.as_str())?;
                        result.set("content_type", response.content_type.as_str())?;
                        if let Some(error) = response.status_error() {
                            result.set("error", error)?;
                        }
                        if let Ok(value) = response.json() {
                            result.set("json", super::to_lua(&lua, &value)?)?;
                        }
                        result.set("text", lua.create_string(&response.body)?)?;
                    }
                    Err(error) => {
                        result.set("ok", false)?;
                        result.set("status", 0)?;
                        result.set("error", error.to_string())?;
                        result.set("text", "")?;
                    }
                }
                Ok(result)
            },
        );

        methods.add_async_method("env_get", |_, ctx, key: String| async move {
            ctx.require_permission("secrets").await?;
            if !ctx.trusted && CORE_SECRETS.contains(&key.as_str()) {
                return Err(mlua::Error::runtime(format!(
                    "module '{}' may not read {key}",
                    ctx.module_name
                )));
            }
            Ok(std::env::var(key).ok())
        });

        methods.add_async_method(
            "download_replied_media",
            |_, ctx, name: Option<String>| async move {
                ctx.require_permission("telegram.media").await?;
                download_replied_media(ctx.clone(), name).await.map_err(rt)
            },
        );

        methods.add_async_method(
            "download_url",
            |_, ctx, (url, name): (String, Option<String>)| async move {
                ctx.throttle(Action::Network)?;
                ctx.require_network(&url).await?;
                ctx.require_permission("telegram.media").await?;
                download_url_to_file(ctx.reach(), &url, name.as_deref())
                    .await
                    .map_err(rt)
            },
        );

        methods.add_async_method("run_term", |_, ctx, command: String| async move {
            ctx.require_permission("shell").await?;
            run_shell_command(ctx.clone(), command).await.map_err(rt)
        });

        methods.add_async_method(
            "run_process",
            |_, ctx, (program, args): (String, Vec<String>)| async move {
                ctx.require_permission("shell").await?;
                run_process(ctx.clone(), program, args).await.map_err(rt)
            },
        );

        methods.add_async_method("update_project", |_, ctx, ()| async move {
            ctx.require_permission("shell").await?;
            update_project(ctx.clone()).await.map_err(rt)
        });

        methods.add_async_method("backup", |_, ctx, ()| async move {
            ctx.require_admin().await?;
            crate::backup::send_backup(&ctx).await.map_err(rt)
        });

        methods.add_async_method("restore_backup", |_, ctx, ()| async move {
            ctx.require_admin().await?;
            crate::backup::restore_from_reply(&ctx).await.map_err(rt)
        });

        methods.add_async_method("delete_last_own", |_, ctx, count: u32| async move {
            ctx.require_permission("telegram.history").await?;
            delete_last_own_messages(ctx.clone(), count)
                .await
                .map_err(rt)
        });

        methods.add_async_method("message_info", |_, ctx, ()| async move {
            ctx.require_permission("telegram.history").await?;
            build_message_info(ctx.clone()).await.map_err(rt)
        });

        methods.add_async_method("sleep", |_, _, seconds: u64| async move {
            tokio::time::sleep(Duration::from_secs(seconds.min(86_400))).await;
            Ok(())
        });

        methods.add_async_method("sleep_ms", |_, _, millis: u64| async move {
            tokio::time::sleep(Duration::from_millis(millis.min(86_400_000))).await;
            Ok(())
        });
    }
}

pub(crate) fn lua_to_json(lua: &mlua::Lua, value: mlua::Value) -> mlua::Result<serde_json::Value> {
    // I let empty Lua tables serialize as empty objects, which is fine for stored state.
    lua.from_value::<serde_json::Value>(value)
}

/// I persist where to report completion, edit the command message, and re-execute.
pub async fn request_restart(ctx: &Ctx) -> anyhow::Result<()> {
    let lang = ctx.lang().await;
    if let Some(msg) = ctx.current_message().await {
        let peer = telegram::resolve_message_peer(&ctx.client, &msg).await?;
        crate::restart::save_notice(
            &ctx.db,
            &crate::restart::RestartNotice {
                session_file: ctx.session_file.clone(),
                peer: telegram::StoredPeer::from_ref(peer),
                message_id: msg.id(),
                requested_at_ms: crate::restart::now_ms(),
            },
        )
        .await;
        let text = format!("🔄 __{}__", crate::i18n::tr(lang, "restart.running"));
        let _ = telegram::msg_edit_or_respond(&ctx.runtime, &msg, &text).await;
    }
    crate::restart::restart_now()
}

/// I send help as an inline result from the control bot, so it has navigation buttons.
/// I return false when no bot runs or inline mode is off for it.
async fn purge_from_reply(ctx: Ctx) -> anyhow::Result<usize> {
    let msg = ctx
        .current_message()
        .await
        .ok_or_else(|| anyhow::anyhow!("no message context"))?;
    let reply_id = msg
        .reply_to_message_id()
        .ok_or_else(|| anyhow::anyhow!("reply to the first message to delete"))?;
    let peer = telegram::resolve_message_peer(&ctx.client, &msg).await?;
    let mut ids = Vec::new();
    let mut iter = ctx.client.iter_messages(peer).offset_id(msg.id() + 1);
    while let Some(message) = iter.next().await? {
        if message.id() < reply_id {
            break;
        }
        ids.push(message.id());
        if ids.len() >= 1000 {
            break;
        }
    }
    let count = ids.len();
    for chunk in ids.chunks(100) {
        telegram::delete_messages(&ctx.client, &ctx.runtime, peer, chunk).await?;
    }
    Ok(count)
}

async fn tag_all(ctx: Ctx, text: String, limit: usize) -> anyhow::Result<usize> {
    let msg = ctx
        .current_message()
        .await
        .ok_or_else(|| anyhow::anyhow!("no message context"))?;
    let peer = telegram::resolve_message_peer(&ctx.client, &msg).await?;
    if !matches!(peer.id.kind(), PeerKind::Chat | PeerKind::Channel) {
        anyhow::bail!("tagging works in groups only");
    }
    let limit = limit.clamp(1, 500);
    let mut mentions = Vec::new();
    let mut participants = ctx.client.iter_participants(peer);
    while let Some(participant) = participants.next().await? {
        let user = participant.user;
        if user.is_bot() || user.deleted() || Some(user.id()) == ctx.own_user_id {
            continue;
        }
        let Some(user_ref) = user.to_ref().await else {
            continue;
        };
        let name = user
            .first_name()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("user")
            .chars()
            .take(24)
            .collect::<String>();
        mentions.push((name, user_ref));
        if mentions.len() >= limit {
            break;
        }
    }

    // I send five mentions per message, which keeps Telegram from flagging the batch as spam.
    let total = mentions.len();
    for batch in mentions.chunks(5) {
        let mut body = if text.trim().is_empty() {
            String::new()
        } else {
            format!("{}\n", text.trim())
        };
        let mut entities = Vec::new();
        for (index, (name, user_ref)) in batch.iter().enumerate() {
            if index > 0 {
                body.push_str(", ");
            }
            let offset = body.encode_utf16().count() as i32;
            body.push_str(name);
            entities.push(tl::enums::MessageEntity::InputMessageEntityMentionName(
                tl::types::InputMessageEntityMentionName {
                    offset,
                    length: name.encode_utf16().count() as i32,
                    user_id: (*user_ref).into(),
                },
            ));
        }
        ctx.runtime.wait_for_telegram_send().await;
        ctx.client
            .send_message(peer, InputMessage::new().text(body).fmt_entities(entities))
            .await?;
    }
    Ok(total)
}

async fn run_process(ctx: Ctx, program: String, args: Vec<String>) -> anyhow::Result<()> {
    let program = program.trim().to_string();
    if program.is_empty() || program.contains(['/', '\\']) && !Path::new(&program).exists() {
        anyhow::bail!("invalid program");
    }
    let shown = std::iter::once(program.clone())
        .chain(args.iter().cloned())
        .collect::<Vec<_>>()
        .join(" ");
    edit_current_message(
        &ctx,
        &format!(
            "{} `{}`",
            crate::premium::icon("wait"),
            shown.replace('`', "'")
        ),
    )
    .await?;
    let output = Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .await?;
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let text = sanitize_text(&ctx, &text).await;
    let body = if text.trim().is_empty() {
        "(no output)".to_string()
    } else {
        text.chars()
            .rev()
            .take(3500)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    };
    let status = output
        .status
        .code()
        .map_or("signal".to_string(), |code| code.to_string());
    edit_current_message(
        &ctx,
        &format!(
            "{} **Exit** `{status}`\n\n```text\n{}\n```",
            crate::premium::icon(if output.status.success() { "ok" } else { "err" }),
            escape_code_block(&body)
        ),
    )
    .await
}

async fn download_replied_media(ctx: Ctx, name: Option<String>) -> anyhow::Result<String> {
    let guard = ctx.message.lock().await;
    let Some(message) = guard.as_ref() else {
        anyhow::bail!("No message context.");
    };
    let Some(reply) = message.get_reply().await? else {
        anyhow::bail!("Reply to a message with downloadable media.");
    };
    let file_name = name
        .as_deref()
        .map(safe_file_name)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("media-{}.bin", uuid::Uuid::new_v4()));
    let path = Path::new("data").join("downloads").join(file_name);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if !reply.download_media(&path).await? {
        anyhow::bail!("Replied message has no downloadable media.");
    }
    Ok(path.to_string_lossy().to_string())
}

async fn download_url_to_file(
    reach: http::Reach,
    url: &str,
    name: Option<&str>,
) -> anyhow::Result<String> {
    let url = url.trim();
    http::check_url(url)?;
    let file_name = name
        .map(safe_file_name)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            url.rsplit('/')
                .next()
                .map(safe_file_name)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| format!("download-{}.bin", uuid::Uuid::new_v4()));
    let path = Path::new("data").join("downloads").join(file_name);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    http::download(reach, url, &path).await?;
    Ok(path.to_string_lossy().to_string())
}

pub(super) fn safe_data_path(path: &str) -> anyhow::Result<PathBuf> {
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        anyhow::bail!("path must be relative and must not contain '..'");
    }
    Ok(path.to_path_buf())
}

fn safe_file_name(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// I build a request from `ctx:fetch(url, { method, headers, query, body, json, timeout })`.
fn fetch_request(
    lua: &mlua::Lua,
    url: String,
    opts: Option<mlua::Table>,
) -> mlua::Result<http::Request> {
    let mut request = http::Request {
        method: "GET".into(),
        url,
        ..http::Request::default()
    };
    let Some(opts) = opts else {
        return Ok(request);
    };
    let method = opts.get::<Option<String>>("method")?;
    request.headers = header_pairs(opts.get::<Option<mlua::Table>>("headers")?)?;
    request.timeout = opts.get::<Option<u64>>("timeout")?;

    if let Some(query) = opts.get::<Option<mlua::Table>>("query")? {
        let mut parsed = http::check_url(&request.url).map_err(rt)?;
        {
            let mut pairs = parsed.query_pairs_mut();
            for pair in query.pairs::<String, mlua::Value>() {
                let (key, value) = pair?;
                let value = match value {
                    mlua::Value::String(text) => text.to_str()?.to_string(),
                    mlua::Value::Integer(number) => number.to_string(),
                    mlua::Value::Number(number) => number.to_string(),
                    mlua::Value::Boolean(flag) => flag.to_string(),
                    _ => continue,
                };
                pairs.append_pair(&key, &value);
            }
        }
        request.url = parsed.to_string();
    }

    let json = opts.get::<mlua::Value>("json")?;
    if !json.is_nil() {
        let body = serde_json::to_string(&lua_to_json(lua, json)?).map_err(rt)?;
        if !request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            request
                .headers
                .push(("Content-Type".into(), "application/json".into()));
        }
        request.body = Some(http::Body::Text(body));
        request.method = method.unwrap_or_else(|| "POST".into());
    } else {
        if let Some(body) = opts.get::<Option<String>>("body")? {
            request.body = Some(http::Body::Text(body));
        }
        if let Some(method) = method {
            request.method = method;
        }
    }
    Ok(request)
}

fn header_pairs(headers: Option<mlua::Table>) -> mlua::Result<Vec<(String, String)>> {
    let Some(headers) = headers else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for pair in headers.pairs::<String, String>() {
        pairs.push(pair?);
    }
    Ok(pairs)
}

fn field_pairs(fields: Option<mlua::Table>) -> mlua::Result<Vec<(String, String)>> {
    let Some(fields) = fields else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for pair in fields.pairs::<String, String>() {
        pairs.push(pair?);
    }
    Ok(pairs)
}

async fn http_multipart_json(
    reach: http::Reach,
    method: &str,
    url: &str,
    file_field: &str,
    path: &str,
    fields: Vec<(String, String)>,
    headers: Vec<(String, String)>,
) -> anyhow::Result<serde_json::Value> {
    http::check_url(url)?;
    let path = safe_data_path(path)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("upload.bin")
        .to_string();
    let bytes = tokio::fs::read(&path).await?;
    if bytes.len() > 25 * 1024 * 1024 {
        anyhow::bail!("multipart upload is larger than 25 MiB");
    }

    let mut form = reqwest::multipart::Form::new().part(
        file_field.to_string(),
        reqwest::multipart::Part::bytes(bytes).file_name(file_name),
    );
    for (name, value) in fields {
        form = form.text(name, value);
    }
    http::multipart_json(reach, method, url, form, headers).await
}

async fn sanitize_text(ctx: &Ctx, text: &str) -> String {
    let mut output = text.to_string();
    for key in [db_key::API_HASH, db_key::PROXY_URL] {
        if let Some(secret) = ctx.db.get(key).await.as_str() {
            mask_secret(&mut output, secret);
        }
    }
    for key in [env_key::TELOXIDE_TOKEN, env_key::FLY_MASTER_PASSWORD] {
        if let Ok(secret) = std::env::var(key) {
            mask_secret(&mut output, &secret);
        }
    }
    output
}

fn mask_secret(output: &mut String, secret: &str) {
    let secret = secret.trim();
    if secret.len() >= 8 {
        *output = output.replace(secret, "*****");
    }
}

async fn run_shell_command(ctx: Ctx, command: String) -> anyhow::Result<()> {
    if command.trim().is_empty() {
        edit_current_message(&ctx, "**Usage**  \n`.term <command>`").await?;
        return Ok(());
    }

    edit_current_message(&ctx, "**Running...**").await?;

    let mut child = shell_command(&command)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let stdout = child.stdout.take().map(BufReader::new);
    let stderr = child.stderr.take().map(BufReader::new);
    let mut stdout_lines = stdout.map(|reader| reader.lines());
    let mut stderr_lines = stderr.map(|reader| reader.lines());
    let mut output = String::new();
    let mut interval = tokio::time::interval(Duration::from_millis(1200));
    let mut stdout_done = stdout_lines.is_none();
    let mut stderr_done = stderr_lines.is_none();

    loop {
        tokio::select! {
            line = async {
                match stdout_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => Ok(None),
                }
            }, if !stdout_done => {
                match line? {
                    Some(line) => push_output_line(&mut output, &line),
                    None => stdout_done = true,
                }
            }
            line = async {
                match stderr_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => Ok(None),
                }
            }, if !stderr_done => {
                match line? {
                    Some(line) => push_output_line(&mut output, &line),
                    None => stderr_done = true,
                }
            }
            _ = interval.tick() => {
                let text = format_term_output(&sanitize_text(&ctx, &output).await, false);
                let _ = edit_current_message_only(&ctx, &preview_text(&text)).await;
            }
            status = child.wait(), if stdout_done && stderr_done => {
                let status = status?;
                let mut final_output = sanitize_text(&ctx, &output).await;
                if final_output.trim().is_empty() {
                    final_output = "(no output)".to_string();
                }
                let text = format!(
                    "**Exit:** `{}`\n\n{}",
                    status.code().map_or("signal".to_string(), |code| code.to_string()),
                    format_term_output(&final_output, true),
                );
                edit_current_message(&ctx, &text).await?;
                break;
            }
        }
    }

    Ok(())
}

async fn update_project(ctx: Ctx) -> anyhow::Result<()> {
    edit_current_message(&ctx, "Checking for updates...").await?;

    let old_head = run_command_capture("git rev-parse HEAD").await?;
    let pull_output = run_command_capture("git pull").await?;
    let new_head = run_command_capture("git rev-parse HEAD").await?;

    if old_head.trim() == new_head.trim() {
        let text = format!(
            "**Already up to date.**\n\n```text\n{}\n```",
            pull_output.trim()
        );
        edit_current_message(&ctx, &sanitize_text(&ctx, &text).await).await?;
        return Ok(());
    }

    let diff_command = format!(
        "git diff --name-only {} {}",
        old_head.trim(),
        new_head.trim()
    );
    let changed_files = run_command_capture(&diff_command).await?;
    let rust_changed = changed_files.lines().any(is_rust_project_file);
    let lua_changed = changed_files
        .lines()
        .any(|path| path.starts_with("modules/") || path.starts_with("rust-fly-telegram/modules/"));

    if rust_changed {
        edit_current_message(&ctx, "**Rust changes found.**  \nBuilding release...").await?;
        let build_output = run_command_capture("cargo build --release").await?;
        let text = format!(
            "**Updated and built release.**\n\n```text\n{}\n```\n\n**Restarting...**",
            sanitize_text(&ctx, &build_output).await
        );
        edit_current_message(&ctx, &text).await?;
        request_restart(&ctx).await?;
    }

    let text = if lua_changed {
        "**Lua modules updated.**  \nWatcher will reload changed scripts."
    } else {
        "**Updated.**  \nNo Rust or Lua module changes detected."
    };
    edit_current_message(&ctx, text).await?;
    Ok(())
}

async fn run_command_capture(command: &str) -> anyhow::Result<String> {
    let output = shell_command(command).output().await?;
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    text.push_str(&String::from_utf8_lossy(&output.stderr));

    if output.status.success() {
        Ok(text)
    } else {
        anyhow::bail!("command failed: {command}\n{text}")
    }
}

fn is_rust_project_file(path: &str) -> bool {
    matches!(path, "Cargo.toml" | "Cargo.lock")
        || path.starts_with("src/")
        || path.starts_with("rust-fly-telegram/src/")
        || path == "rust-fly-telegram/Cargo.toml"
        || path == "rust-fly-telegram/Cargo.lock"
}

fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", command]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

fn push_output_line(output: &mut String, line: &str) {
    output.push_str(line);
    output.push('\n');
    if output.len() > 20_000 {
        let keep_from = output.len().saturating_sub(20_000);
        output.replace_range(..keep_from, "");
    }
}

fn format_term_output(output: &str, done: bool) -> String {
    let prefix = if done { "Done" } else { "Running" };
    format!(
        "**{prefix}**\n\n```text\n{}\n```",
        escape_code_block(output)
    )
}

fn escape_code_block(text: &str) -> String {
    text.replace("```", "`\u{200b}``")
}

fn preview_text(text: &str) -> String {
    let mut preview = text.chars().rev().take(3800).collect::<String>();
    preview = preview.chars().rev().collect();
    if preview.len() < text.len() {
        format!("... trimmed live output ...\n{preview}")
    } else {
        preview
    }
}

async fn edit_current_message(ctx: &Ctx, text: &str) -> anyhow::Result<()> {
    let msg = {
        let guard = ctx.message.lock().await;
        guard.as_ref().cloned()
    };
    let Some(msg) = msg else {
        return Ok(());
    };
    telegram::msg_edit_or_respond(&ctx.runtime, &msg, text).await
}

async fn edit_current_message_only(ctx: &Ctx, text: &str) -> anyhow::Result<()> {
    let msg = {
        let guard = ctx.message.lock().await;
        guard.as_ref().cloned()
    };
    let Some(msg) = msg else {
        return Ok(());
    };
    telegram::msg_edit_only(&ctx.runtime, &msg, text).await
}

async fn delete_last_own_messages(ctx: Ctx, count: u32) -> anyhow::Result<()> {
    let guard = ctx.message.lock().await;
    let Some(msg) = guard.as_ref() else {
        return Ok(());
    };
    let peer_ref = telegram::resolve_message_peer(&ctx.client, msg).await?;
    let mut messages = ctx
        .client
        .search_messages(peer_ref)
        .sent_by_self()
        .offset_id(msg.id() + 1);
    let mut ids = Vec::new();
    while ids.len() < count as usize {
        let Some(message) = messages.next().await? else {
            break;
        };
        ids.push(message.id());
    }
    if ids.is_empty() {
        edit_current_message(&ctx, "**Delete**  \nNo own messages found.").await?;
        return Ok(());
    }
    telegram::delete_messages(&ctx.client, &ctx.runtime, peer_ref, &ids).await?;
    Ok(())
}

async fn build_message_info(ctx: Ctx) -> anyhow::Result<String> {
    let guard = ctx.message.lock().await;
    let Some(msg) = guard.as_ref() else {
        return Ok("**Info**  \nNo message context.".to_string());
    };
    let reply = msg.get_reply().await?;
    let target = reply.as_ref().unwrap_or(msg);
    let peer_ref = telegram::resolve_message_peer(&ctx.client, msg).await?;
    let sender_id = target.sender_id();
    let sender_ref = target.sender_ref().await;
    let target_is_own = target.outgoing();

    let mut lines = Vec::new();
    lines.push("**Info**".to_string());
    lines.push(format!("**Chat ID:** `{}`", format_peer_id(peer_ref.id)));
    lines.push(format!("**Message ID:** `{}`", target.id()));
    lines.push(format!(
        "**Target:** `{}`",
        if reply.is_some() { "reply" } else { "current" }
    ));

    if !matches!(peer_ref.id.kind(), PeerKind::UserSelf) {
        let chat_dc = chat_dc_id(&ctx.client, msg, peer_ref)
            .await?
            .map(|dc_id| dc_id.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        lines.push(format!("**DC:** `{chat_dc}`"));
    }

    if let Some(sender_id) = sender_id.filter(|_| !target_is_own) {
        lines.push(format!("**Sender ID:** `{}`", format_peer_id(sender_id)));
        lines.push(format!(
            "**Estimated registration:** `{}`",
            estimate_telegram_registration(sender_id)
        ));
    }

    if let Some(peer) = target.sender().filter(|_| !target_is_own) {
        append_peer_identity(&mut lines, peer);
    }

    if let Some(file_dc) = message_file_dc_id(target) {
        let file_dc = file_dc
            .map(|dc_id| dc_id.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        lines.push(format!("**File DC:** `{file_dc}`"));
    }

    if is_group_peer(peer_ref.id) && !target_is_own {
        if let Some(sender_id) = sender_id {
            let stats =
                collect_group_sender_stats(&ctx.client, peer_ref, sender_id, sender_ref).await?;
            lines.push(format!("**Group messages by user:** `{}`", stats.count));
            if let Some(first_seen) = stats.first_seen {
                lines.push(format!("**First group message:** `{first_seen}`"));
            }
            if stats.truncated {
                lines.push(format!(
                    "**Group scan:** `first {GROUP_INFO_SCAN_LIMIT} messages only`"
                ));
            }
        }
    }

    Ok(lines.join("  \n"))
}

fn format_peer_id(peer_id: PeerId) -> i64 {
    peer_id.bot_api_dialog_id()
}

fn is_group_peer(peer_id: PeerId) -> bool {
    matches!(peer_id.kind(), PeerKind::Chat | PeerKind::Channel)
}

fn append_peer_identity(lines: &mut Vec<String>, peer: &Peer) {
    if let Some(name) = peer.name().filter(|name| !name.is_empty()) {
        lines.push(format!("**Nickname:** `{}`", escape_inline_code(name)));
    }
    if let Some(username) = peer.username().filter(|username| !username.is_empty()) {
        lines.push(format!("**Username:** `@{}`", escape_inline_code(username)));
    }
}

fn escape_inline_code(text: &str) -> String {
    text.replace('`', "'")
}

async fn chat_dc_id(
    client: &Client,
    msg: &Message,
    peer_ref: PeerRef,
) -> anyhow::Result<Option<i32>> {
    if matches!(peer_ref.id.kind(), PeerKind::UserSelf) {
        return Ok(None);
    }

    if let Some(dc_id) = msg.peer().and_then(peer_profile_dc_id) {
        return Ok(Some(dc_id));
    }

    match client.resolve_peer(peer_ref).await {
        Ok(peer) => Ok(peer_profile_dc_id(&peer)),
        Err(_) => Ok(None),
    }
}

fn peer_profile_dc_id(peer: &Peer) -> Option<i32> {
    match peer {
        Peer::User(user) => user.photo().map(|photo| photo.dc_id),
        Peer::Group(group) => group.photo().map(|photo| photo.dc_id),
        Peer::Channel(channel) => channel.photo().map(|photo| photo.dc_id),
    }
}

fn message_file_dc_id(message: &TelegramMessage) -> Option<Option<i32>> {
    match message.media()? {
        Media::Photo(photo) => Some(photo.raw.photo.as_ref().and_then(photo_dc_id)),
        Media::Document(document) => Some(document.raw.document.as_ref().and_then(document_dc_id)),
        Media::Sticker(sticker) => Some(
            sticker
                .document
                .raw
                .document
                .as_ref()
                .and_then(document_dc_id),
        ),
        _ => None,
    }
}

fn photo_dc_id(photo: &tl::enums::Photo) -> Option<i32> {
    match photo {
        tl::enums::Photo::Photo(photo) => Some(photo.dc_id),
        tl::enums::Photo::Empty(_) => None,
    }
}

fn document_dc_id(document: &tl::enums::Document) -> Option<i32> {
    match document {
        tl::enums::Document::Document(document) => Some(document.dc_id),
        tl::enums::Document::Empty(_) => None,
    }
}

#[derive(Debug, Default)]
struct GroupSenderStats {
    count: usize,
    first_seen: Option<String>,
    truncated: bool,
}

async fn collect_group_sender_stats(
    client: &Client,
    peer_ref: PeerRef,
    sender_id: PeerId,
    sender_ref: Option<PeerRef>,
) -> anyhow::Result<GroupSenderStats> {
    if let Some(sender_ref) = sender_ref {
        if let Some(stats) = search_group_sender_stats(client, peer_ref, sender_ref).await? {
            return Ok(stats);
        }
    }

    scan_group_sender_stats(client, peer_ref, sender_id).await
}

async fn search_group_sender_stats(
    client: &Client,
    peer_ref: PeerRef,
    sender_ref: PeerRef,
) -> anyhow::Result<Option<GroupSenderStats>> {
    if !matches!(sender_ref.id.kind(), PeerKind::User | PeerKind::UserSelf) {
        return Ok(None);
    }

    let mut request = tl::functions::messages::Search {
        peer: peer_ref.into(),
        q: String::new(),
        from_id: Some(sender_ref.into()),
        saved_peer_id: None,
        saved_reaction: None,
        top_msg_id: None,
        filter: tl::enums::MessagesFilter::InputMessagesFilterEmpty,
        min_date: 0,
        max_date: 0,
        offset_id: 0,
        add_offset: 0,
        limit: GROUP_INFO_SEARCH_PAGE_LIMIT,
        max_id: 0,
        min_id: 0,
        hash: 0,
    };
    let mut stats = GroupSenderStats::default();
    let mut scanned = 0usize;

    loop {
        let response = client.invoke(&request).await?;
        let (messages, total) = search_messages_and_total(response);
        if let Some(total) = total {
            stats.count = total;
        }

        if messages.is_empty() {
            return Ok(Some(stats));
        }

        for message in &messages {
            if let Some(timestamp) = raw_message_timestamp(message) {
                stats.first_seen = Some(format_unix_timestamp(timestamp));
            }
        }
        scanned += messages.len();

        let Some(last_id) = messages.last().map(|message| message.id()) else {
            return Ok(Some(stats));
        };
        if messages.len() < GROUP_INFO_SEARCH_PAGE_LIMIT as usize || last_id <= 1 {
            return Ok(Some(stats));
        }
        if scanned >= GROUP_INFO_SCAN_LIMIT {
            stats.truncated = true;
            return Ok(Some(stats));
        }

        request.offset_id = last_id;
    }
}

fn search_messages_and_total(
    response: tl::enums::messages::Messages,
) -> (Vec<tl::enums::Message>, Option<usize>) {
    match response {
        tl::enums::messages::Messages::Messages(messages) => {
            let total = messages.messages.len();
            (messages.messages, Some(total))
        }
        tl::enums::messages::Messages::Slice(messages) => {
            (messages.messages, Some(messages.count as usize))
        }
        tl::enums::messages::Messages::ChannelMessages(messages) => {
            (messages.messages, Some(messages.count as usize))
        }
        tl::enums::messages::Messages::NotModified(messages) => {
            (Vec::new(), Some(messages.count as usize))
        }
    }
}

fn raw_message_timestamp(message: &tl::enums::Message) -> Option<i32> {
    match message {
        tl::enums::Message::Message(message) => Some(message.date),
        tl::enums::Message::Service(message) => Some(message.date),
        tl::enums::Message::Empty(_) => None,
    }
}

async fn scan_group_sender_stats(
    client: &Client,
    peer_ref: PeerRef,
    sender_id: PeerId,
) -> anyhow::Result<GroupSenderStats> {
    let mut messages = client.iter_messages(peer_ref);
    let mut stats = GroupSenderStats::default();
    let mut scanned = 0usize;

    while scanned < GROUP_INFO_SCAN_LIMIT {
        let Some(message) = messages.next().await? else {
            return Ok(stats);
        };
        scanned += 1;

        if message.sender_id() == Some(sender_id) {
            stats.count += 1;
            stats.first_seen = Some(format_message_date(&message));
        }
    }

    stats.truncated = messages.next().await?.is_some();
    Ok(stats)
}

fn format_message_date(message: &TelegramMessage) -> String {
    message.date().format("%Y-%m-%d %H:%M:%S UTC").to_string()
}

fn format_unix_timestamp(timestamp: i32) -> String {
    let days = i64::from(timestamp).div_euclid(86_400);
    let seconds = i64::from(timestamp).rem_euclid(86_400);
    let (year, month, day) = date_from_days_since_epoch(days);
    let hour = seconds / 3600;
    let minute = seconds % 3600 / 60;
    let second = seconds % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn estimate_telegram_registration(peer_id: PeerId) -> String {
    if !matches!(peer_id.kind(), PeerKind::User | PeerKind::UserSelf) {
        return "not a user".to_string();
    }

    match estimate_registration_month(peer_id.bot_api_dialog_id()) {
        RegistrationEstimate::Date { year, month } => format!("{} {year}", month_name(month)),
        RegistrationEstimate::TooEarly => "error: first account IDs started around 100".to_string(),
        RegistrationEstimate::SkippedRange => {
            "error: Telegram skipped this range during 64-bit migration".to_string()
        }
        RegistrationEstimate::TooLarge => "ID is too large, likely from the future".to_string(),
        RegistrationEstimate::Unknown => "unknown".to_string(),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RegistrationEstimate {
    Date { year: i32, month: u8 },
    TooEarly,
    SkippedRange,
    TooLarge,
    Unknown,
}

fn estimate_registration_month(target_id: i64) -> RegistrationEstimate {
    const ANCHORS: &[(i64, i32, u8, u8)] = &[
        (100, 2013, 8, 14),
        (35_000_000, 2014, 1, 1),
        (100_000_000, 2015, 1, 1),
        (250_000_000, 2016, 1, 1),
        (400_000_000, 2017, 1, 1),
        (550_000_000, 2018, 1, 1),
        (750_000_000, 2019, 1, 1),
        (1_000_000_000, 2020, 1, 1),
        (1_500_000_000, 2021, 1, 1),
        (2_147_483_647, 2021, 12, 1),
        (5_000_000_000, 2022, 1, 1),
        (5_650_000_000, 2023, 1, 1),
        (6_300_000_000, 2024, 1, 1),
        (7_200_000_000, 2025, 1, 1),
        (8_100_000_000, 2026, 1, 1),
        (9_000_000_000, 2027, 1, 1),
    ];

    if target_id < 100 {
        return RegistrationEstimate::TooEarly;
    }
    if 2_147_483_647 < target_id && target_id < 5_000_000_000 {
        return RegistrationEstimate::SkippedRange;
    }
    if target_id > ANCHORS[ANCHORS.len() - 1].0 {
        return RegistrationEstimate::TooLarge;
    }

    for window in ANCHORS.windows(2) {
        let (start_id, start_year, start_month, start_day) = window[0];
        let (end_id, end_year, end_month, end_day) = window[1];
        if start_id <= target_id && target_id <= end_id {
            let start_days = days_since_epoch(start_year, start_month, start_day);
            let end_days = days_since_epoch(end_year, end_month, end_day);
            let ratio = (target_id - start_id) as f64 / (end_id - start_id) as f64;
            let estimated_days =
                start_days + ((end_days - start_days) as f64 * ratio).round() as i64;
            let (year, month, _) = date_from_days_since_epoch(estimated_days);
            return RegistrationEstimate::Date { year, month };
        }
    }

    RegistrationEstimate::Unknown
}

fn month_name(month: u8) -> &'static str {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    MONTHS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Unknown")
}

fn days_since_epoch(year: i32, month: u8, day: u8) -> i64 {
    let year = year - (month <= 2) as i32;
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = month as i32;
    let day = day as i32;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    (era * 146_097 + day_of_era - 719_468) as i64
}

fn date_from_days_since_epoch(days: i64) -> (i32, u8, u8) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era as i32 + era as i32 * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += (month <= 2) as i32;
    (year, month as u8, day as u8)
}

#[cfg(test)]
mod info_tests {
    use super::{estimate_registration_month, RegistrationEstimate};

    #[test]
    fn estimate_registration_rejects_skipped_range() {
        assert_eq!(
            estimate_registration_month(3_000_000_000),
            RegistrationEstimate::SkippedRange
        );
    }

    #[test]
    fn estimate_registration_interpolates_anchor_month() {
        assert_eq!(
            estimate_registration_month(5_000_000_000),
            RegistrationEstimate::Date {
                year: 2022,
                month: 1,
            }
        );
    }
}

#[cfg(test)]
mod fetch_tests {
    use super::*;

    #[test]
    fn fetch_options_build_the_request() {
        let lua = mlua::Lua::new();
        let opts: mlua::Table = lua
            .load(r#"return { query = { q = "new york", n = 2 }, json = { a = 1 }, headers = { ["X-Key"] = "k" }, timeout = 5 }"#)
            .eval()
            .unwrap();
        let request =
            fetch_request(&lua, "https://api.example.com/s?x=1".into(), Some(opts)).unwrap();
        assert_eq!(request.method, "POST");
        assert!(request.url.starts_with("https://api.example.com/s?x=1&"));
        assert!(request.url.contains("q=new+york") && request.url.contains("n=2"));
        assert_eq!(request.timeout, Some(5));
        assert!(request
            .headers
            .iter()
            .any(|(k, v)| k == "Content-Type" && v == "application/json"));
        assert!(matches!(request.body, Some(http::Body::Text(ref b)) if b == r#"{"a":1}"#));

        let plain = fetch_request(&lua, "https://example.com".into(), None).unwrap();
        assert_eq!(plain.method, "GET");
        assert!(plain.body.is_none());
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    fn sandbox_file_allowed_for_test(base: &Path, path: &str) -> bool {
        sandbox_file_allowed(base, path, Some("data/modules/m/"))
    }

    #[test]
    fn sandboxed_files_stay_inside_downloads() {
        let base = std::env::temp_dir().join(format!("fly_files_{}", uuid::Uuid::new_v4()));
        let downloads = base.join("data").join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::write(downloads.join("ok.txt"), "ok").unwrap();
        std::fs::write(base.join("database.json"), "{}").unwrap();

        assert!(sandbox_file_allowed_for_test(
            &base,
            "data/downloads/ok.txt"
        ));
        assert!(sandbox_file_allowed_for_test(
            &base,
            r"data\downloads\ok.txt"
        ));
        assert!(sandbox_file_allowed_for_test(
            &base,
            "data/downloads/not-yet.bin"
        ));
        assert!(!sandbox_file_allowed_for_test(&base, "database.json"));
        assert!(!sandbox_file_allowed_for_test(
            &base,
            "data/downloads/../../database.json"
        ));

        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(base.join("database.json"), downloads.join("link"));
        #[cfg(windows)]
        let linked =
            std::os::windows::fs::symlink_file(base.join("database.json"), downloads.join("link"));
        if linked.is_ok() {
            assert!(!sandbox_file_allowed_for_test(&base, "data/downloads/link"));
        }
        let _ = std::fs::remove_dir_all(base);
    }
}
