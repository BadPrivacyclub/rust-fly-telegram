//! The second half of the `ctx` API: history, richer sending, polls, entities, moderation,
//! module calls, the event bus, timers, and module files.

use grammers_client::tl;
use grammers_session::types::PeerRef;
use mlua::{UserDataMethods, Value};

use super::{rt, Action, Ctx};
use crate::telegram::{self, Parse, TextOptions};

/// Where a call sends or reads: the current chat, Saved Messages, or another chat.
pub(super) struct Target {
    pub peer: PeerRef,
    pub chat_id: i64,
    /// The current chat or Saved Messages, which need no permission to write to.
    pub own: bool,
}

impl Ctx {
    /// Resolves `chat`: `nil` or `"here"` for the current chat, `"me"` for Saved Messages,
    /// `"@username"`, or a chat id.
    pub(super) async fn target(&self, chat: &Value) -> mlua::Result<Target> {
        let spec = match chat {
            Value::Nil => "here".to_string(),
            Value::Integer(id) => id.to_string(),
            Value::Number(id) => (*id as i64).to_string(),
            Value::String(name) => name.to_str()?.trim().to_string(),
            _ => {
                return Err(mlua::Error::runtime(
                    "a chat is nil, \"here\", \"me\", \"@username\", or a chat id",
                ))
            }
        };
        if spec.eq_ignore_ascii_case("here") {
            let peer = self.current_peer().await.map_err(rt)?;
            return Ok(Target {
                chat_id: peer.id.bot_api_dialog_id(),
                peer,
                own: true,
            });
        }
        if spec.eq_ignore_ascii_case("me") || spec.eq_ignore_ascii_case("saved") {
            let peer = telegram::saved_messages();
            return Ok(Target {
                chat_id: self.own_user_id.map_or(0, |id| id.bot_api_dialog_id()),
                peer,
                own: true,
            });
        }
        let services = &self.loader.services;
        let handle = services
            .accounts
            .by_session(&self.session_file)
            .await
            .ok_or_else(|| mlua::Error::runtime("this account is not connected"))?;
        let peer = services
            .automations
            .resolve_chat(&handle, &spec)
            .await
            .map_err(rt)?;
        let chat_id = peer.id.bot_api_dialog_id();
        Ok(Target {
            peer,
            chat_id,
            own: self.chat_id == Some(chat_id),
        })
    }

    /// Resolves `chat` and checks `permission` for it, unless it is the current chat or Saved
    /// Messages.
    pub(super) async fn target_with(&self, chat: &Value, permission: &str) -> mlua::Result<Target> {
        let target = self.target(chat).await?;
        if !target.own {
            self.require(permission, None, Some(target.chat_id)).await?;
        }
        Ok(target)
    }
}

/// Reads `{ parse, split, reply_to, silent, link_preview, schedule }`.
pub(super) fn text_options(opts: Option<&mlua::Table>) -> mlua::Result<TextOptions> {
    let mut options = TextOptions::default();
    let Some(opts) = opts else {
        return Ok(options);
    };
    if let Some(parse) = opts.get::<Option<String>>("parse")? {
        options.parse = Parse::from_name(&parse.to_ascii_lowercase())
            .ok_or_else(|| mlua::Error::runtime("parse is \"markdown\", \"html\", or \"plain\""))?;
    }
    if let Some(split) = opts.get::<Option<bool>>("split")? {
        options.split = split;
    }
    options.reply_to = opts.get::<Option<i32>>("reply_to")?;
    options.silent = opts.get::<Option<bool>>("silent")?.unwrap_or(false);
    options.link_preview = opts.get::<Option<bool>>("link_preview")?;
    if let Some(seconds) = opts.get::<Option<u64>>("schedule")? {
        if !(10..=super::MAX_SCHEDULE_SECONDS).contains(&seconds) {
            return Err(mlua::Error::runtime(
                "schedule is between 10 seconds and 365 days",
            ));
        }
        options.schedule =
            Some(std::time::SystemTime::now() + std::time::Duration::from_secs(seconds));
    }
    Ok(options)
}

fn typing_action(name: &str) -> Option<tl::enums::SendMessageAction> {
    use tl::enums::SendMessageAction as A;
    use tl::types as t;
    Some(match name {
        "typing" => A::SendMessageTypingAction,
        "cancel" => A::SendMessageCancelAction,
        "record_audio" => A::SendMessageRecordAudioAction,
        "record_video" => A::SendMessageRecordVideoAction,
        "record_round" => A::SendMessageRecordRoundAction,
        "choose_sticker" => A::SendMessageChooseStickerAction,
        "upload_photo" => {
            A::SendMessageUploadPhotoAction(t::SendMessageUploadPhotoAction { progress: 0 })
        }
        "upload_video" => {
            A::SendMessageUploadVideoAction(t::SendMessageUploadVideoAction { progress: 0 })
        }
        "upload_audio" => {
            A::SendMessageUploadAudioAction(t::SendMessageUploadAudioAction { progress: 0 })
        }
        "upload_document" => {
            A::SendMessageUploadDocumentAction(t::SendMessageUploadDocumentAction { progress: 0 })
        }
        _ => return None,
    })
}

/// Picks the text for the current language from `{ en = ..., ru = ... }`: the language
/// itself, then English, then any entry.
pub(super) fn pick_language(table: &mlua::Table, lang: &str) -> mlua::Result<Value> {
    for key in [lang, "en"] {
        let value = table.get::<Value>(key)?;
        if !value.is_nil() {
            return Ok(value);
        }
    }
    Ok(table
        .pairs::<Value, Value>()
        .flatten()
        .next()
        .map(|(_, value)| value)
        .unwrap_or(Value::Nil))
}

/// How `send_file` sends a file.
fn file_media(
    kind: &str,
    file: tl::enums::InputFile,
    name: &str,
    spoiler: bool,
) -> mlua::Result<Option<tl::enums::InputMedia>> {
    use tl::enums::DocumentAttribute as Attr;
    use tl::types as t;
    let document = |mime: &str, attributes: Vec<Attr>, force_file: bool| {
        Some(tl::enums::InputMedia::UploadedDocument(
            t::InputMediaUploadedDocument {
                nosound_video: false,
                force_file,
                spoiler,
                file: file.clone(),
                thumb: None,
                mime_type: mime.to_string(),
                attributes,
                stickers: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
            },
        ))
    };
    let filename = Attr::Filename(t::DocumentAttributeFilename {
        file_name: name.to_string(),
    });
    let video = |round: bool| {
        Attr::Video(t::DocumentAttributeVideo {
            round_message: round,
            supports_streaming: true,
            nosound: false,
            duration: 0.0,
            w: if round { 384 } else { 0 },
            h: if round { 384 } else { 0 },
            preload_prefix_size: None,
            video_start_ts: None,
            video_codec: None,
        })
    };
    let audio = |voice: bool| {
        Attr::Audio(t::DocumentAttributeAudio {
            voice,
            duration: 0,
            title: None,
            performer: None,
            waveform: None,
        })
    };
    Ok(match kind {
        "auto" => None,
        "photo" => Some(tl::enums::InputMedia::UploadedPhoto(t::InputMediaUploadedPhoto {
            spoiler,
            file: file.clone(),
            stickers: None,
            ttl_seconds: None,
        })),
        "document" => document("application/octet-stream", vec![filename], true),
        "video" => document("video/mp4", vec![video(false), filename], false),
        "round" => document("video/mp4", vec![video(true)], false),
        "voice" => document("audio/ogg", vec![audio(true)], false),
        "audio" => document("audio/mpeg", vec![audio(false), filename], false),
        "sticker" => document("image/webp", vec![filename], false),
        other => {
            return Err(mlua::Error::runtime(format!(
                "send_file 'as' is photo, document, video, round, voice, audio, or sticker, not '{other}'"
            )))
        }
    })
}

/// A poll as Telegram expects it. `correct` counts from 1.
fn poll_media(
    question: &str,
    options: &[String],
    quiz: bool,
    correct: Option<usize>,
    anonymous: bool,
    multiple: bool,
    solution: Option<String>,
) -> mlua::Result<tl::enums::InputMedia> {
    use tl::types as t;
    if !(2..=10).contains(&options.len()) {
        return Err(mlua::Error::runtime("a poll has 2 to 10 options"));
    }
    let text = |value: &str| {
        tl::enums::TextWithEntities::Entities(t::TextWithEntities {
            text: value.to_string(),
            entities: Vec::new(),
        })
    };
    let answers = options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            tl::enums::PollAnswer::Answer(t::PollAnswer {
                text: text(option),
                option: vec![index as u8],
            })
        })
        .collect();
    let correct_answers = if quiz {
        let correct = correct
            .filter(|c| (1..=options.len()).contains(c))
            .ok_or_else(|| {
                mlua::Error::runtime("a quiz needs `correct`, the number of the right option")
            })?;
        Some(vec![vec![(correct - 1) as u8]])
    } else {
        None
    };
    Ok(tl::enums::InputMedia::Poll(t::InputMediaPoll {
        poll: tl::enums::Poll::Poll(t::Poll {
            id: rand::random::<i64>(),
            closed: false,
            public_voters: !anonymous,
            multiple_choice: multiple && !quiz,
            quiz,
            question: text(question),
            answers,
            close_period: None,
            close_date: None,
        }),
        correct_answers,
        solution_entities: solution.as_ref().map(|_| Vec::new()),
        solution,
    }))
}

fn message_ids(value: Value) -> mlua::Result<Vec<i32>> {
    match value {
        Value::Integer(id) => Ok(vec![id as i32]),
        Value::Number(id) => Ok(vec![id as i32]),
        Value::Table(list) => list.sequence_values::<i32>().collect(),
        _ => Err(mlua::Error::runtime(
            "message ids are a number or a list of numbers",
        )),
    }
}

pub(super) fn add_methods<M: UserDataMethods<Ctx>>(methods: &mut M) {
    methods.add_async_method(
        "send",
        |_, ctx, (chat, text, opts): (Value, String, Option<mlua::Table>)| async move {
            ctx.throttle(Action::Message)?;
            let mut options = text_options(opts.as_ref())?;
            options.sender = ctx.own_user_id.map(|id| id.bot_api_dialog_id());
            let target = ctx.target_with(&chat, "telegram.send").await?;
            telegram::send_with(&ctx.client, &ctx.runtime, target.peer, &text, &options)
                .await
                .map_err(rt)
        },
    );

    methods.add_async_method(
        "edit_message",
        |_, ctx, (chat, id, text, opts): (Value, i32, String, Option<mlua::Table>)| async move {
            ctx.throttle(Action::Message)?;
            let mut options = text_options(opts.as_ref())?;
            options.split = false;
            let target = ctx.target_with(&chat, "telegram.send").await?;
            ctx.runtime.wait_for_telegram_send().await;
            let sender = ctx.own_user_id.map(|id| id.bot_api_dialog_id());
            match ctx
                .client
                .edit_message(target.peer, id, options.input(&text, sender, false))
                .await
            {
                Err(error) if !error.to_string().contains("MESSAGE_NOT_MODIFIED") => Err(rt(error)),
                _ => Ok(()),
            }
        },
    );

    methods.add_async_method(
        "delete_messages",
        |_, ctx, (chat, ids): (Value, Value)| async move {
            ctx.throttle(Action::Message)?;
            let ids = message_ids(ids)?;
            let target = ctx.target(&chat).await?;
            ctx.require("telegram.history", None, Some(target.chat_id))
                .await?;
            ctx.runtime.wait_for_telegram_send().await;
            ctx.client
                .delete_messages(target.peer, &ids)
                .await
                .map_err(rt)
        },
    );

    methods.add_async_method(
        "forward",
        |_, ctx, (from, ids, to): (Value, Value, Value)| async move {
            ctx.throttle(Action::Message)?;
            let ids = message_ids(ids)?;
            let source = ctx.target(&from).await?;
            ctx.require("telegram.history", None, Some(source.chat_id))
                .await?;
            let target = ctx.target_with(&to, "telegram.send").await?;
            ctx.runtime.wait_for_telegram_send().await;
            let sent = ctx
                .client
                .forward_messages(target.peer, &ids, source.peer)
                .await
                .map_err(rt)?;
            Ok(sent
                .into_iter()
                .map(|m| m.map(|m| m.id()))
                .collect::<Vec<_>>())
        },
    );

    methods.add_async_method(
        "send_file",
        |_, ctx, (path, caption, opts): (String, Option<String>, Option<mlua::Table>)| async move {
            ctx.throttle(Action::Message)?;
            ctx.require_permission("telegram.media").await?;
            ctx.check_file(&path)?;
            let chat = match &opts {
                Some(opts) => opts.get::<Value>("chat")?,
                None => Value::Nil,
            };
            let kind = match &opts {
                Some(opts) => opts.get::<Option<String>>("as")?,
                None => None,
            }
            .unwrap_or_else(|| "auto".to_string());
            let spoiler = match &opts {
                Some(opts) => opts.get::<Option<bool>>("spoiler")?.unwrap_or(false),
                None => false,
            };
            let mut options = text_options(opts.as_ref())?;
            options.split = false;
            let target = ctx.target_with(&chat, "telegram.send").await?;
            let path = super::safe_data_path(&path).map_err(rt)?;
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let uploaded = ctx.client.upload_file(&path).await.map_err(rt)?;
            let media = file_media(&kind, uploaded.raw.clone(), &name, spoiler)?;
            let sender = ctx.own_user_id.map(|id| id.bot_api_dialog_id());
            let input = options.input(caption.as_deref().unwrap_or(""), sender, true);
            let input = match media {
                Some(media) => input.media(media),
                None => input.file(uploaded),
            };
            ctx.runtime.wait_for_telegram_send().await;
            let sent = ctx
                .client
                .send_message(target.peer, input)
                .await
                .map_err(rt)?;
            Ok(sent.id())
        },
    );

    methods.add_async_method(
        "send_poll",
        |_, ctx, (chat, question, options, opts): (Value, String, Vec<String>, Option<mlua::Table>)| async move {
            ctx.throttle(Action::Message)?;
            let get_bool = |key: &str| -> mlua::Result<bool> {
                Ok(match &opts {
                    Some(opts) => opts.get::<Option<bool>>(key)?.unwrap_or(false),
                    None => false,
                })
            };
            let quiz = get_bool("quiz")?;
            let multiple = get_bool("multiple")?;
            let anonymous = match &opts {
                Some(opts) => opts.get::<Option<bool>>("anonymous")?.unwrap_or(true),
                None => true,
            };
            let correct = match &opts {
                Some(opts) => opts.get::<Option<usize>>("correct")?,
                None => None,
            };
            let solution = match &opts {
                Some(opts) => opts.get::<Option<String>>("solution")?,
                None => None,
            };
            let media = poll_media(&question, &options, quiz, correct, anonymous, multiple, solution)?;
            let target = ctx.target_with(&chat, "telegram.send").await?;
            ctx.runtime.wait_for_telegram_send().await;
            let sent = ctx
                .client
                .send_message(
                    target.peer,
                    grammers_client::message::InputMessage::new().media(media),
                )
                .await
                .map_err(rt)?;
            Ok(sent.id())
        },
    );

    methods.add_async_method(
        "send_dice",
        |_, ctx, (chat, emoji): (Value, Option<String>)| async move {
            ctx.throttle(Action::Message)?;
            let target = ctx.target_with(&chat, "telegram.send").await?;
            let emoticon = emoji.unwrap_or_else(|| "\u{1F3B2}".to_string());
            ctx.runtime.wait_for_telegram_send().await;
            let sent = ctx
                .client
                .send_message(
                    target.peer,
                    grammers_client::message::InputMessage::new().media(
                        tl::enums::InputMedia::Dice(tl::types::InputMediaDice { emoticon }),
                    ),
                )
                .await
                .map_err(rt)?;
            let value = match sent.media() {
                Some(grammers_client::media::Media::Dice(dice)) => Some(dice.value()),
                _ => None,
            };
            Ok((value, sent.id()))
        },
    );

    methods.add_async_method("i18n", |_, ctx, table: mlua::Table| async move {
        let lang = ctx.lang().await;
        pick_language(&table, lang.code())
    });

    methods.add_async_method(
        "typing",
        |_, ctx, (chat, action): (Value, Option<String>)| async move {
            let action = action.unwrap_or_else(|| "typing".to_string());
            let action = typing_action(&action)
                .ok_or_else(|| mlua::Error::runtime(format!("unknown chat action '{action}'")))?;
            let target = ctx.target_with(&chat, "telegram.send").await?;
            ctx.client
                .action(target.peer)
                .oneshot(action)
                .await
                .map_err(rt)
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_options_are_read_and_checked() {
        let lua = mlua::Lua::new();
        let table: mlua::Table = lua
            .load(r#"return { parse = "HTML", split = false, reply_to = 7, silent = true, link_preview = false }"#)
            .eval()
            .unwrap();
        let options = text_options(Some(&table)).unwrap();
        assert_eq!(options.parse, Parse::Html);
        assert!(!options.split && options.silent);
        assert_eq!(options.reply_to, Some(7));
        assert_eq!(options.link_preview, Some(false));
        let bad: mlua::Table = lua.load(r#"return { parse = "bbcode" }"#).eval().unwrap();
        assert!(text_options(Some(&bad)).is_err());
        let early: mlua::Table = lua.load(r#"return { schedule = 1 }"#).eval().unwrap();
        assert!(text_options(Some(&early)).is_err());
        assert!(text_options(None).unwrap().split);
    }

    #[test]
    fn polls_and_files_are_built_and_checked() {
        let options = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let quiz = poll_media("q", &options, true, Some(2), false, false, None).unwrap();
        let tl::enums::InputMedia::Poll(poll) = quiz else {
            panic!("a poll");
        };
        assert_eq!(poll.correct_answers, Some(vec![vec![1]]));
        let tl::enums::Poll::Poll(inner) = &poll.poll;
        assert!(inner.quiz && inner.public_voters && !inner.multiple_choice);
        assert!(poll_media("q", &options, true, None, true, false, None).is_err());
        assert!(poll_media("q", &options[..1], false, None, true, false, None).is_err());

        let file = tl::enums::InputFile::File(tl::types::InputFile {
            id: 1,
            parts: 1,
            name: "x.ogg".into(),
            md5_checksum: String::new(),
        });
        assert!(file_media("auto", file.clone(), "x.ogg", false)
            .unwrap()
            .is_none());
        let Some(tl::enums::InputMedia::UploadedDocument(voice)) =
            file_media("voice", file.clone(), "x.ogg", false).unwrap()
        else {
            panic!("a document");
        };
        assert_eq!(voice.mime_type, "audio/ogg");
        assert!(matches!(
            file_media("photo", file.clone(), "x.jpg", true).unwrap(),
            Some(tl::enums::InputMedia::UploadedPhoto(
                tl::types::InputMediaUploadedPhoto { spoiler: true, .. }
            ))
        ));
        assert!(file_media("gif", file, "x", false).is_err());
        assert_eq!(message_ids(Value::Integer(5)).unwrap(), vec![5]);
    }

    #[test]
    fn languages_fall_back_to_english_then_anything() {
        let lua = mlua::Lua::new();
        let both: mlua::Table = lua
            .load(r#"return { en = "Hi", ru = "Привет" }"#)
            .eval()
            .unwrap();
        assert_eq!(
            pick_language(&both, "ru").unwrap().as_string().unwrap(),
            "Привет"
        );
        let en: mlua::Table = lua.load(r#"return { en = "Hi" }"#).eval().unwrap();
        assert_eq!(pick_language(&en, "ru").unwrap().as_string().unwrap(), "Hi");
        let other: mlua::Table = lua.load(r#"return { de = "Hallo" }"#).eval().unwrap();
        assert_eq!(
            pick_language(&other, "ru").unwrap().as_string().unwrap(),
            "Hallo"
        );
        assert!(typing_action("typing").is_some() && typing_action("dance").is_none());
    }
}
