//! Events modules can handle besides commands: `on_edit`, `on_delete`, `on_join`, `on_leave`,
//! `on_reaction`, `on_poll`, `on_profile`, `on_read`, `on_story`, and `on_chat_action` need
//! `telegram.read`; `on_status` and `on_typing` need `telegram.presence`, since they tell when
//! people are online. Every event honours the chat and account scopes of its permission.

use grammers_client::tl;
use mlua::{Lua, Table};

/// Every event handler a module can define.
pub const HANDLERS: &[&str] = &[
    "on_message",
    "on_edit",
    "on_delete",
    "on_join",
    "on_leave",
    "on_reaction",
    "on_poll",
    "on_status",
    "on_typing",
    "on_profile",
    "on_read",
    "on_story",
    "on_chat_action",
];

/// Lets an event with the same key through at most once every [`Gate::EVERY`].
#[derive(Default)]
pub struct Gate {
    last: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

impl Gate {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(5);

    pub fn pass(&self, key: &str) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if last.len() > 10_000 {
            last.retain(|_, at| now.duration_since(*at) < Self::EVERY);
        }
        match last.get(key) {
            Some(at) if now.duration_since(*at) < Self::EVERY => false,
            _ => {
                last.insert(key.to_string(), now);
                true
            }
        }
    }
}

/// Presence events need this permission instead of `telegram.read`.
pub const PRESENCE_PERMISSION: &str = "telegram.presence";

/// An event read from a raw update, with its data as JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct RawEvent {
    pub handler: &'static str,
    pub permission: &'static str,
    pub chat: Option<i64>,
    pub data: serde_json::Value,
    /// Events with the same key are delivered at most once every few seconds.
    pub throttle: Option<String>,
}

fn status_json(status: &tl::enums::UserStatus) -> serde_json::Value {
    use tl::enums::UserStatus as S;
    let (name, online, last_seen) = match status {
        S::Online(online) => ("online", true, Some(online.expires)),
        S::Offline(offline) => ("offline", false, Some(offline.was_online)),
        S::Recently(_) => ("recently", false, None),
        S::LastWeek(_) => ("last_week", false, None),
        S::LastMonth(_) => ("last_month", false, None),
        S::Empty => ("unknown", false, None),
    };
    let mut data = serde_json::json!({ "status": name, "online": online });
    if let Some(at) = last_seen {
        data[if online { "expires" } else { "last_seen" }] = serde_json::json!(at);
    }
    data
}

/// The name of a chat action such as `typing` or `record_audio`.
fn action_name(action: &tl::enums::SendMessageAction) -> String {
    let name = crate::loader::context::variant_name(action);
    let name = name
        .strip_prefix("send_message_")
        .unwrap_or(&name)
        .to_string();
    name.strip_suffix("_action").unwrap_or(&name).to_string()
}

fn poll_option(option: &[u8]) -> i64 {
    option.first().map_or(0, |byte| i64::from(*byte) + 1)
}

/// Reads the raw updates that become module events.
pub fn raw_event(update: &tl::enums::Update) -> Option<RawEvent> {
    use tl::enums::Update as U;
    let read = |handler, chat: Option<i64>, data| RawEvent {
        handler,
        permission: "telegram.read",
        chat,
        data,
        throttle: None,
    };
    Some(match update {
        U::MessagePoll(poll) => {
            let tl::enums::PollResults::Results(results) = &poll.results;
            let options = results
                .results
                .iter()
                .flatten()
                .map(|voters| {
                    let tl::enums::PollAnswerVoters::Voters(v) = voters;
                    serde_json::json!({
                        "option": poll_option(&v.option),
                        "voters": v.voters,
                        "chosen": v.chosen,
                        "correct": v.correct,
                    })
                })
                .collect::<Vec<_>>();
            let mut data = serde_json::json!({
                "kind": "results",
                "poll_id": poll.poll_id.to_string(),
                "total_voters": results.total_voters,
                "results": options,
            });
            if let Some(tl::enums::Poll::Poll(details)) = &poll.poll {
                let tl::enums::TextWithEntities::Entities(question) = &details.question;
                data["question"] = serde_json::json!(question.text);
                data["closed"] = serde_json::json!(details.closed);
                data["quiz"] = serde_json::json!(details.quiz);
            }
            read("on_poll", None, data)
        }
        U::MessagePollVote(vote) => {
            let user = peer_chat_id(&vote.peer);
            read(
                "on_poll",
                Some(user),
                serde_json::json!({
                    "kind": "vote",
                    "poll_id": vote.poll_id.to_string(),
                    "user_id": user,
                    "options": vote.options.iter().map(|o| poll_option(o)).collect::<Vec<_>>(),
                }),
            )
        }
        U::UserStatus(status) => {
            let mut data = status_json(&status.status);
            data["user_id"] = serde_json::json!(status.user_id);
            RawEvent {
                handler: "on_status",
                permission: PRESENCE_PERMISSION,
                chat: Some(status.user_id),
                data,
                throttle: None,
            }
        }
        U::UserTyping(typing) => typing_event(typing.user_id, typing.user_id, &typing.action),
        U::ChatUserTyping(typing) => typing_event(
            -typing.chat_id,
            peer_chat_id(&typing.from_id),
            &typing.action,
        ),
        U::ChannelUserTyping(typing) => typing_event(
            -1_000_000_000_000 - typing.channel_id,
            peer_chat_id(&typing.from_id),
            &typing.action,
        ),
        U::UserName(name) => {
            let full = format!("{} {}", name.first_name, name.last_name)
                .trim()
                .to_string();
            let username = name.usernames.iter().find_map(|u| {
                let tl::enums::Username::Username(u) = u;
                u.active.then(|| u.username.clone())
            });
            read(
                "on_profile",
                Some(name.user_id),
                serde_json::json!({ "user_id": name.user_id, "name": full, "username": username }),
            )
        }
        U::ReadHistoryOutbox(read_up_to) => {
            let chat = peer_chat_id(&read_up_to.peer);
            read(
                "on_read",
                Some(chat),
                serde_json::json!({ "chat_id": chat, "max_id": read_up_to.max_id }),
            )
        }
        U::Story(story) => {
            let chat = peer_chat_id(&story.peer);
            let (id, deleted) = match &story.story {
                tl::enums::StoryItem::Deleted(item) => (item.id, true),
                tl::enums::StoryItem::Skipped(item) => (item.id, false),
                tl::enums::StoryItem::Item(item) => (item.id, false),
            };
            read(
                "on_story",
                Some(chat),
                serde_json::json!({ "chat_id": chat, "story_id": id, "deleted": deleted }),
            )
        }
        _ => return None,
    })
}

fn typing_event(chat: i64, user: i64, action: &tl::enums::SendMessageAction) -> RawEvent {
    RawEvent {
        handler: "on_typing",
        permission: PRESENCE_PERMISSION,
        chat: Some(chat),
        data: serde_json::json!({ "chat_id": chat, "user_id": user, "action": action_name(action) }),
        throttle: Some(format!("{chat}:{user}")),
    }
}

/// A service message other than members joining or leaving, for `on_chat_action`.
pub fn chat_action(msg: &grammers_client::message::Message) -> Option<serde_json::Value> {
    let action = msg.action()?;
    if membership(msg).is_some() {
        return None;
    }
    let mut data = serde_json::json!({
        "chat_id": msg.peer_id().bot_api_dialog_id(),
        "message_id": msg.id(),
        "action_type": crate::loader::context::variant_name(action),
    });
    if let Some(sender) = msg.sender_id() {
        data["actor_id"] = serde_json::json!(sender.bot_api_dialog_id());
    }
    match action {
        tl::enums::MessageAction::ChatEditTitle(edit) => {
            data["title"] = serde_json::json!(edit.title)
        }
        tl::enums::MessageAction::PinMessage => {
            if let Some(id) = msg.reply_to_message_id() {
                data["pinned_id"] = serde_json::json!(id);
            }
        }
        _ => {}
    }
    Some(data)
}

/// The text of deleted messages, which anti-delete keeps, needs its own permission.
pub const DELETED_PERMISSION: &str = "telegram.deleted";

/// A chat id in the Bot API format from a raw peer.
pub fn peer_chat_id(peer: &tl::enums::Peer) -> i64 {
    match peer {
        tl::enums::Peer::User(user) => user.user_id,
        tl::enums::Peer::Chat(chat) => -chat.chat_id,
        tl::enums::Peer::Channel(channel) => -1_000_000_000_000 - channel.channel_id,
    }
}

/// Members added to or removed from a group, read from a service message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Membership {
    pub joined: bool,
    pub user_ids: Vec<i64>,
    pub by_link: bool,
}

pub fn membership(msg: &grammers_client::message::Message) -> Option<Membership> {
    let sender = msg
        .sender_id()
        .map(|id| id.bot_api_dialog_id())
        .into_iter()
        .collect::<Vec<_>>();
    let (joined, user_ids, by_link) = match msg.action()? {
        tl::enums::MessageAction::ChatAddUser(add) => (true, add.users.clone(), false),
        tl::enums::MessageAction::ChatJoinedByLink(_) => (true, sender, true),
        tl::enums::MessageAction::ChatJoinedByRequest => (true, sender, true),
        tl::enums::MessageAction::ChatDeleteUser(delete) => (false, vec![delete.user_id], false),
        _ => return None,
    };
    Some(Membership {
        joined,
        user_ids,
        by_link,
    })
}

pub fn membership_table(lua: &Lua, chat_id: i64, membership: &Membership) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("chat_id", chat_id)?;
    table.set("user_ids", membership.user_ids.clone())?;
    table.set("by_link", membership.by_link)?;
    Ok(table)
}

/// Reactions on a message, read from a raw update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reactions {
    pub chat_id: i64,
    pub message_id: i32,
    /// Emoji (or `custom:<id>`, or `paid`) and how many chose it.
    pub counts: Vec<(String, i32)>,
}

pub fn reactions(update: &tl::enums::Update) -> Option<Reactions> {
    let tl::enums::Update::MessageReactions(update) = update else {
        return None;
    };
    let tl::enums::MessageReactions::Reactions(reactions) = &update.reactions;
    let counts = reactions
        .results
        .iter()
        .map(|result| {
            let tl::enums::ReactionCount::Count(count) = result;
            let name = match &count.reaction {
                tl::enums::Reaction::Emoji(emoji) => emoji.emoticon.clone(),
                tl::enums::Reaction::CustomEmoji(custom) => {
                    format!("custom:{}", custom.document_id)
                }
                tl::enums::Reaction::Paid => "paid".to_string(),
                tl::enums::Reaction::Empty => String::new(),
            };
            (name, count.count)
        })
        .filter(|(name, _)| !name.is_empty())
        .collect();
    Some(Reactions {
        chat_id: peer_chat_id(&update.peer),
        message_id: update.msg_id,
        counts,
    })
}

pub fn reactions_table(lua: &Lua, reactions: &Reactions) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("chat_id", reactions.chat_id)?;
    table.set("message_id", reactions.message_id)?;
    let counts = lua.create_table()?;
    for (index, (emoji, count)) in reactions.counts.iter().enumerate() {
        let item = lua.create_table()?;
        item.set("emoji", emoji.as_str())?;
        item.set("count", *count)?;
        counts.set(index + 1, item)?;
    }
    table.set("reactions", counts)?;
    Ok(table)
}

/// Deleted messages: their ids, the chat when Telegram names it (channels and supergroups),
/// and what anti-delete kept of them.
#[derive(Clone, Debug, Default)]
pub struct Deletion {
    pub chat_id: Option<i64>,
    pub ids: Vec<i32>,
    pub kept: Vec<KeptMessage>,
}

#[derive(Clone, Debug)]
pub struct KeptMessage {
    pub id: i32,
    pub chat_id: String,
    pub sender_id: Option<String>,
    pub text: String,
}

/// The `on_delete` table. `with_text` adds what anti-delete kept, for modules with
/// [`DELETED_PERMISSION`].
pub fn deletion_table(lua: &Lua, deletion: &Deletion, with_text: bool) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    if let Some(chat_id) = deletion.chat_id {
        table.set("chat_id", chat_id)?;
    }
    table.set("ids", deletion.ids.clone())?;
    if with_text {
        let kept = lua.create_table()?;
        for (index, message) in deletion.kept.iter().enumerate() {
            let item = lua.create_table()?;
            item.set("id", message.id)?;
            item.set("chat_id", message.chat_id.as_str())?;
            if let Some(sender) = &message.sender_id {
                item.set("sender_id", sender.as_str())?;
            }
            item.set("text", message.text.as_str())?;
            kept.set(index + 1, item)?;
        }
        table.set("messages", kept)?;
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_updates_become_events() {
        let status = tl::enums::Update::UserStatus(tl::types::UpdateUserStatus {
            user_id: 7,
            status: tl::enums::UserStatus::Offline(tl::types::UserStatusOffline {
                was_online: 100,
            }),
        });
        let event = raw_event(&status).unwrap();
        assert_eq!(event.handler, "on_status");
        assert_eq!(event.permission, PRESENCE_PERMISSION);
        assert_eq!(event.data["last_seen"], 100);
        assert_eq!(event.data["online"], false);

        let typing = tl::enums::Update::ChatUserTyping(tl::types::UpdateChatUserTyping {
            chat_id: 5,
            from_id: tl::enums::Peer::User(tl::types::PeerUser { user_id: 9 }),
            action: tl::enums::SendMessageAction::SendMessageRecordAudioAction,
        });
        let event = raw_event(&typing).unwrap();
        assert_eq!(event.chat, Some(-5));
        assert_eq!(event.data["action"], "record_audio");
        assert_eq!(event.throttle.as_deref(), Some("-5:9"));

        let vote = tl::enums::Update::MessagePollVote(tl::types::UpdateMessagePollVote {
            poll_id: 1,
            peer: tl::enums::Peer::User(tl::types::PeerUser { user_id: 3 }),
            options: vec![vec![1]],
            qts: 0,
        });
        let event = raw_event(&vote).unwrap();
        assert_eq!(event.data["options"], serde_json::json!([2]));

        let read = tl::enums::Update::ReadHistoryOutbox(tl::types::UpdateReadHistoryOutbox {
            peer: tl::enums::Peer::User(tl::types::PeerUser { user_id: 4 }),
            max_id: 50,
            pts: 0,
            pts_count: 0,
        });
        assert_eq!(raw_event(&read).unwrap().data["max_id"], 50);
        assert!(raw_event(&tl::enums::Update::Config).is_none());
    }

    #[test]
    fn raw_peers_become_bot_api_ids() {
        let user = tl::enums::Peer::User(tl::types::PeerUser { user_id: 5 });
        let chat = tl::enums::Peer::Chat(tl::types::PeerChat { chat_id: 7 });
        let channel = tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 123 });
        assert_eq!(peer_chat_id(&user), 5);
        assert_eq!(peer_chat_id(&chat), -7);
        assert_eq!(peer_chat_id(&channel), -1_000_000_000_123);
    }

    #[test]
    fn deletion_text_is_only_given_with_the_permission() {
        let lua = Lua::new();
        let deletion = Deletion {
            chat_id: Some(-100),
            ids: vec![1, 2],
            kept: vec![KeptMessage {
                id: 1,
                chat_id: "-100".into(),
                sender_id: Some("9".into()),
                text: "secret".into(),
            }],
        };
        let plain = deletion_table(&lua, &deletion, false).unwrap();
        assert!(plain.get::<Option<Table>>("messages").unwrap().is_none());
        assert_eq!(plain.get::<Vec<i32>>("ids").unwrap(), vec![1, 2]);
        let full = deletion_table(&lua, &deletion, true).unwrap();
        let messages = full.get::<Table>("messages").unwrap();
        assert_eq!(
            messages
                .get::<Table>(1)
                .unwrap()
                .get::<String>("text")
                .unwrap(),
            "secret"
        );
    }
}
