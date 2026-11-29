//! Reading Telegram from modules: history, search, entities, members, dialogs, and
//! moderation. Reads count against the `History` quota by the number of messages.

use grammers_client::peer::{Peer, Role};
use grammers_client::tl;
use grammers_session::types::PeerRef;
use mlua::{Lua, UserDataMethods, Value};

use super::{rt, Ctx};
use crate::loader::quota::Action;

/// Most messages one call returns.
pub const MAX_PER_CALL: usize = 200;
/// Messages scanned at most to find those of one sender.
const MAX_SCANNED: usize = 2000;

impl Ctx {
    fn take_reads(&self, count: usize) -> mlua::Result<()> {
        if self.trusted || count == 0 {
            return Ok(());
        }
        self.loader
            .rate
            .take_many(&self.module_name, Action::History, count as f64)
            .map_err(mlua::Error::runtime)
    }

    /// Whether `permission` is limited to some chats for this module.
    fn chat_scoped(&self, permission: &str) -> bool {
        !self.trusted
            && self
                .scopes
                .get(permission)
                .is_some_and(|scope| !scope.chats.is_empty())
    }

    fn messages_table(
        &self,
        lua: &Lua,
        messages: &[grammers_client::message::Message],
    ) -> mlua::Result<mlua::Table> {
        let list = lua.create_table()?;
        for (index, msg) in messages.iter().enumerate() {
            list.set(
                index + 1,
                super::message_table(lua, msg, self.own_user_id, false)?,
            )?;
        }
        Ok(list)
    }

    /// A user to moderate: `"reply"` or `nil` for the sender of the replied message,
    /// `"@username"`, or an id seen in a chat of this account.
    async fn user_ref(&self, chat: PeerRef, user: &Value) -> mlua::Result<(PeerRef, i64)> {
        let from_peer = |peer: PeerRef| (peer, peer.id.bot_api_dialog_id());
        match user {
            Value::Nil => self.replied_sender().await.map(from_peer),
            Value::String(text) if text.to_str()?.eq_ignore_ascii_case("reply") => {
                self.replied_sender().await.map(from_peer)
            }
            Value::String(text) if text.to_str()?.starts_with('@') => {
                let name = text.to_str()?.trim_start_matches('@').to_string();
                let peer = self
                    .client
                    .resolve_username(&name)
                    .await
                    .map_err(rt)?
                    .ok_or_else(|| mlua::Error::runtime(format!("@{name} not found")))?;
                let peer = peer
                    .to_ref()
                    .await
                    .ok_or_else(|| mlua::Error::runtime(format!("cannot reach @{name}")))?;
                Ok(from_peer(peer))
            }
            Value::Integer(_) | Value::Number(_) | Value::String(_) => {
                let id = match user {
                    Value::Integer(id) => *id,
                    Value::Number(id) => *id as i64,
                    Value::String(text) => text.to_str()?.trim().parse().map_err(|_| {
                        mlua::Error::runtime("a user is \"reply\", \"@username\", or an id")
                    })?,
                    _ => unreachable!(),
                };
                if let Some(peer) = self.loader.peers.get(&self.session_file, id) {
                    return Ok((peer, id));
                }
                let mut members = self.client.iter_participants(chat);
                let mut scanned = 0;
                while let Some(member) = members.next().await.map_err(rt)? {
                    scanned += 1;
                    if scanned > MAX_SCANNED {
                        break;
                    }
                    if member.user.id().bot_api_dialog_id() == id {
                        if let Some(peer) = member.user.to_ref().await {
                            return Ok((peer, id));
                        }
                    }
                }
                Err(mlua::Error::runtime(format!(
                    "user {id} was not seen yet; use \"@username\" or reply to a message of theirs"
                )))
            }
            _ => Err(mlua::Error::runtime(
                "a user is \"reply\", \"@username\", or an id",
            )),
        }
    }

    async fn replied_sender(&self) -> mlua::Result<PeerRef> {
        let msg = self
            .current_message()
            .await
            .ok_or_else(|| mlua::Error::runtime("reply to a message of the user"))?;
        let reply = msg
            .get_reply()
            .await
            .map_err(rt)?
            .ok_or_else(|| mlua::Error::runtime("reply to a message of the user"))?;
        let sender = reply
            .sender()
            .ok_or_else(|| mlua::Error::runtime("the replied message has no sender"))?;
        sender
            .to_ref()
            .await
            .ok_or_else(|| mlua::Error::runtime("cannot reach the sender"))
    }
}

/// Peer details as modules see them.
pub fn peer_table(lua: &Lua, peer: &Peer) -> mlua::Result<mlua::Table> {
    let table = lua.create_table()?;
    table.set("id", peer.id().bot_api_dialog_id())?;
    if let Some(name) = peer.name() {
        table.set("name", name)?;
    }
    if let Some(username) = peer.username() {
        table.set("username", username)?;
    }
    let kind = match peer {
        Peer::User(user) => {
            table.set("is_bot", user.is_bot())?;
            table.set("is_premium", user.is_premium())?;
            if user.is_bot() {
                "bot"
            } else {
                "user"
            }
        }
        Peer::Group(_) => "group",
        Peer::Channel(channel) => match channel.kind() {
            Some(
                grammers_session::types::ChannelKind::Megagroup
                | grammers_session::types::ChannelKind::Gigagroup,
            ) => "supergroup",
            _ => "channel",
        },
    };
    table.set("type", kind)?;
    Ok(table)
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::Creator(_) => "creator",
        Role::Admin(_) => "admin",
        Role::Banned(_) => "banned",
        Role::Left(_) => "left",
        _ => "member",
    }
}

fn opt<T: mlua::FromLua>(opts: &Option<mlua::Table>, key: &str) -> mlua::Result<Option<T>> {
    match opts {
        Some(opts) => opts.get::<Option<T>>(key),
        None => Ok(None),
    }
}

fn limit(opts: &Option<mlua::Table>, default: usize) -> mlua::Result<usize> {
    Ok(opt::<usize>(opts, "limit")?
        .unwrap_or(default)
        .clamp(1, MAX_PER_CALL))
}

pub(super) fn add_methods<M: UserDataMethods<Ctx>>(methods: &mut M) {
    methods.add_async_method(
        "history",
        |lua, ctx, (chat, opts): (Value, Option<mlua::Table>)| async move {
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.history", None, Some(target.chat_id))
                .await?;
            let limit = limit(&opts, 50)?;
            let offset_id = opt::<i32>(&opts, "offset_id")?.unwrap_or(0);
            let from = opt::<i64>(&opts, "from")?;
            let search = opt::<String>(&opts, "search")?.filter(|s| !s.is_empty());
            let mut found = Vec::new();
            let mut scanned = 0;
            let keep = |msg: &grammers_client::message::Message| {
                from.is_none_or(|from| {
                    msg.sender_id().map(|id| id.bot_api_dialog_id()) == Some(from)
                })
            };
            if let Some(query) = search {
                let mut iter = ctx
                    .client
                    .search_messages(target.peer)
                    .query(&query)
                    .offset_id(offset_id);
                while let Some(msg) = iter.next().await.map_err(rt)? {
                    scanned += 1;
                    if keep(&msg) {
                        found.push(msg);
                    }
                    if found.len() >= limit || scanned >= MAX_SCANNED {
                        break;
                    }
                }
            } else {
                let mut iter = ctx.client.iter_messages(target.peer).offset_id(offset_id);
                while let Some(msg) = iter.next().await.map_err(rt)? {
                    scanned += 1;
                    if keep(&msg) {
                        found.push(msg);
                    }
                    if found.len() >= limit || scanned >= MAX_SCANNED {
                        break;
                    }
                }
            }
            ctx.take_reads(scanned)?;
            ctx.messages_table(&lua, &found)
        },
    );

    methods.add_async_method(
        "get_messages",
        |lua, ctx, (chat, ids): (Value, Vec<i32>)| async move {
            if ids.len() > MAX_PER_CALL {
                return Err(mlua::Error::runtime("at most 200 messages per call"));
            }
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.history", None, Some(target.chat_id))
                .await?;
            ctx.take_reads(ids.len())?;
            let found = ctx
                .client
                .get_messages_by_id(target.peer, &ids)
                .await
                .map_err(rt)?
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            ctx.messages_table(&lua, &found)
        },
    );

    methods.add_async_method(
        "search_global",
        |lua, ctx, (query, limit): (String, Option<usize>)| async move {
            let limit = limit.unwrap_or(50).clamp(1, MAX_PER_CALL);
            let scoped = ctx.chat_scoped("telegram.history");
            if !scoped {
                ctx.require("telegram.history", None, None).await?;
            }
            let mut iter = ctx.client.search_all_messages().query(&query);
            let mut found = Vec::new();
            let mut scanned = 0;
            while let Some(msg) = iter.next().await.map_err(rt)? {
                scanned += 1;
                let chat = msg.peer_id().bot_api_dialog_id();
                if !scoped || ctx.has_permission("telegram.history", Some(chat)) {
                    found.push(msg);
                }
                if found.len() >= limit || scanned >= MAX_SCANNED {
                    break;
                }
            }
            ctx.take_reads(scanned)?;
            ctx.messages_table(&lua, &found)
        },
    );

    methods.add_async_method("resolve", |lua, ctx, spec: Value| async move {
        ctx.take_reads(1)?;
        let peer = match &spec {
            Value::String(text) if text.to_str()?.starts_with('@') => {
                let name = text.to_str()?.trim_start_matches('@').to_string();
                ctx.client
                    .resolve_username(&name)
                    .await
                    .map_err(rt)?
                    .ok_or_else(|| mlua::Error::runtime(format!("@{name} not found")))?
            }
            _ => {
                let target = ctx.target(&spec).await?;
                ctx.client.resolve_peer(target.peer).await.map_err(rt)?
            }
        };
        peer_table(&lua, &peer)
    });

    methods.add_async_method(
        "chat_members",
        |lua, ctx, (chat, opts): (Value, Option<mlua::Table>)| async move {
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.history", None, Some(target.chat_id))
                .await?;
            let limit = limit(&opts, 100)?;
            let filter = opt::<String>(&opts, "filter")?;
            let query = opt::<String>(&opts, "query")?.unwrap_or_default();
            use tl::enums::ChannelParticipantsFilter as F;
            let filter = match filter.as_deref() {
                None | Some("recent") => F::ChannelParticipantsRecent,
                Some("admins") => F::ChannelParticipantsAdmins,
                Some("bots") => F::ChannelParticipantsBots,
                Some("search") => {
                    F::ChannelParticipantsSearch(tl::types::ChannelParticipantsSearch { q: query })
                }
                Some(other) => {
                    return Err(mlua::Error::runtime(format!(
                        "filter is recent, admins, bots, or search, not '{other}'"
                    )))
                }
            };
            let mut iter = ctx.client.iter_participants(target.peer).filter(filter);
            let list = lua.create_table()?;
            let mut count = 0;
            while let Some(member) = iter.next().await.map_err(rt)? {
                if count >= limit {
                    break;
                }
                count += 1;
                let item = peer_table(&lua, &Peer::User(member.user.clone()))?;
                item.set("role", role_name(&member.role))?;
                list.set(count, item)?;
            }
            ctx.take_reads(count)?;
            Ok(list)
        },
    );

    methods.add_async_method(
        "dialogs",
        |lua, ctx, opts: Option<mlua::Table>| async move {
            let scoped = ctx.chat_scoped("telegram.history");
            if !scoped {
                ctx.require("telegram.history", None, None).await?;
            }
            let limit = limit(&opts, 50)?;
            let filter = opt::<String>(&opts, "filter")?;
            let mut iter = ctx.client.iter_dialogs();
            let list = lua.create_table()?;
            let mut count = 0;
            let mut scanned = 0;
            while let Some(dialog) = iter.next().await.map_err(rt)? {
                scanned += 1;
                let peer = dialog.peer();
                let chat = peer.id().bot_api_dialog_id();
                let unread = match &dialog.raw {
                    tl::enums::Dialog::Dialog(raw) => raw.unread_count,
                    _ => 0,
                };
                let wanted = match filter.as_deref() {
                    None | Some("all") => true,
                    Some("unread") => unread > 0,
                    Some("users") => matches!(peer, Peer::User(_)),
                    Some("groups") => matches!(peer, Peer::Group(_))
                        || matches!(peer, Peer::Channel(c) if matches!(c.kind(), Some(grammers_session::types::ChannelKind::Megagroup))),
                    Some("channels") => matches!(peer, Peer::Channel(c) if !matches!(c.kind(), Some(grammers_session::types::ChannelKind::Megagroup))),
                    Some(other) => {
                        return Err(mlua::Error::runtime(format!(
                            "filter is all, unread, users, groups, or channels, not '{other}'"
                        )))
                    }
                };
                if wanted && (!scoped || ctx.has_permission("telegram.history", Some(chat))) {
                    count += 1;
                    let item = peer_table(&lua, peer)?;
                    item.set("unread", unread)?;
                    list.set(count, item)?;
                }
                if count >= limit || scanned >= MAX_SCANNED {
                    break;
                }
            }
            ctx.take_reads(scanned)?;
            Ok(list)
        },
    );

    methods.add_async_method("mark_read", |_, ctx, chat: Value| async move {
        let target = ctx.target(&chat).await?;
        ctx.require("telegram.history", None, Some(target.chat_id))
            .await?;
        ctx.client.mark_as_read(target.peer).await.map_err(rt)
    });

    // `seconds` of 0 or nil means for good.
    methods.add_async_method(
        "ban",
        |_, ctx, (chat, user, seconds): (Value, Value, Option<u64>)| async move {
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.moderate", None, Some(target.chat_id))
                .await?;
            let (user, _) = ctx.user_ref(target.peer, &user).await?;
            let mut rights = ctx
                .client
                .set_banned_rights(target.peer, user)
                .view_messages(false);
            if let Some(seconds) = seconds.filter(|s| *s > 0) {
                rights = rights.duration(std::time::Duration::from_secs(seconds));
            }
            rights.await.map_err(rt)
        },
    );

    methods.add_async_method(
        "mute",
        |_, ctx, (chat, user, seconds): (Value, Value, Option<u64>)| async move {
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.moderate", None, Some(target.chat_id))
                .await?;
            let (user, _) = ctx.user_ref(target.peer, &user).await?;
            let mut rights = ctx
                .client
                .set_banned_rights(target.peer, user)
                .send_messages(false);
            if let Some(seconds) = seconds.filter(|s| *s > 0) {
                rights = rights.duration(std::time::Duration::from_secs(seconds));
            }
            rights.await.map_err(rt)
        },
    );

    methods.add_async_method(
        "unrestrict",
        |_, ctx, (chat, user): (Value, Value)| async move {
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.moderate", None, Some(target.chat_id))
                .await?;
            let (user, _) = ctx.user_ref(target.peer, &user).await?;
            ctx.client
                .set_banned_rights(target.peer, user)
                .view_messages(true)
                .send_messages(true)
                .send_media(true)
                .send_stickers(true)
                .send_gifs(true)
                .send_polls(true)
                .await
                .map_err(rt)
        },
    );

    methods.add_async_method("kick", |_, ctx, (chat, user): (Value, Value)| async move {
        let target = ctx.target(&chat).await?;
        ctx.require("telegram.moderate", None, Some(target.chat_id))
            .await?;
        let (user, _) = ctx.user_ref(target.peer, &user).await?;
        ctx.client
            .kick_participant(target.peer, user)
            .await
            .map_err(rt)
    });
}
