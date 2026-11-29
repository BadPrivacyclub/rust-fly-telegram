---@meta
-- Type definitions of the fly-telegram module API for the Lua language server (LuaLS).
-- Place this file and .luarc.json next to the modules; `fly-telegram types` writes both.

---@class FlyMessage
---@field id integer
---@field chat_id integer Chat id in the Bot API format
---@field text string
---@field date integer Unix time
---@field outgoing boolean
---@field from_self boolean
---@field mentioned boolean
---@field is_private boolean
---@field is_saved boolean
---@field is_group boolean
---@field is_command boolean Starts with a configured prefix
---@field has_media boolean
---@field reply_to_id? integer
---@field sender_id? integer
---@field sender_name? string
---@field sender_username? string
---@field sender_is_bot? boolean
---@field chat_title? string
---@field action? "join"|"leave"|"other"
---@field action_type? string Service message kind, such as `pin_message` or `chat_edit_title`
---@field action_users? integer[]
---@field media_type? "photo"|"video"|"round"|"gif"|"voice"|"audio"|"document"|"sticker"|"poll"|"dice"|"contact"|"location"|"venue"|"webpage"|"other"
---@field entities FlyEntity[] Links, mentions, hashtags, and formatting
---@field forward_from? {sender_id?: integer, name?: string, date: integer}
---@field thread_id? integer Forum topic of the message
---@field custom_emoji table[]

---@class FlyEntity
---@field type string `url`, `text_url`, `mention`, `mention_name`, `hashtag`, `bold`, `code`, and so on
---@field offset integer In UTF-16 code units
---@field length integer
---@field text string The text the entity covers
---@field url? string For `text_url`
---@field user_id? integer For `mention_name`
---@field language? string For `pre`
---@field emoji_id? string For `custom_emoji`

---@class FlyPeer
---@field id integer
---@field type "user"|"bot"|"group"|"supergroup"|"channel"
---@field name? string
---@field username? string
---@field is_bot? boolean
---@field is_premium? boolean
---@field role? "creator"|"admin"|"member"|"banned"|"left" In `chat_members`
---@field unread? integer In `dialogs`

---@class FlyTextOptions
---@field parse? "markdown"|"html"|"plain" Markdown by default
---@field split? boolean Split a long text into several messages; true by default
---@field reply_to? integer
---@field silent? boolean
---@field link_preview? boolean
---@field schedule? integer Seconds from now, 10 to 365 days

---@class FlyKeptMessage
---@field id integer
---@field chat_id string
---@field sender_id? string
---@field text string

---@class FlyDeleteEvent
---@field chat_id? integer Known for channels and supergroups only
---@field ids integer[]
---@field messages? FlyKeptMessage[] What anti-delete kept; needs `telegram.deleted`

---@class FlyMembershipEvent
---@field chat_id integer
---@field user_ids integer[]
---@field by_link boolean

---@class FlyReactionCount
---@field emoji string Emoji, `custom:<id>`, or `paid`
---@field count integer

---@class FlyReactionEvent
---@field chat_id integer
---@field message_id integer
---@field reactions FlyReactionCount[]

---@class FlyPollEvent
---@field kind "results"|"vote"
---@field poll_id string
---@field question? string With `results` when Telegram sends the poll along
---@field closed? boolean
---@field quiz? boolean
---@field total_voters? integer
---@field results? {option: integer, voters: integer, chosen: boolean, correct: boolean}[]
---@field user_id? integer With `vote`
---@field options? integer[] With `vote`: the chosen options, counting from 1

---@class FlyStatusEvent
---@field user_id integer
---@field status "online"|"offline"|"recently"|"last_week"|"last_month"|"unknown"
---@field online boolean
---@field last_seen? integer Unix time, when offline
---@field expires? integer Unix time, when online

---@class FlyProfileEvent
---@field user_id integer
---@field field "name"|"username" The first field that changed
---@field old? string
---@field new? string
---@field changes {field: string, old?: string, new?: string}[]

---@class FlyChatActionEvent
---@field chat_id integer
---@field message_id integer
---@field action_type string Such as `pin_message`, `chat_edit_title`, `phone_call`
---@field actor_id? integer
---@field title? string With `chat_edit_title`
---@field pinned_id? integer With `pin_message`

---@class FlyPanel
---@field title? string Navigation label; the module name by default
---@field icon? string A panel icon name such as `chart` or `bolt`
---@field render? string Function returning the components of the page
---@field widget? string Function returning the components of an Overview card
---@field refresh? integer Seconds between automatic refreshes, at least 5

---A component of a panel page. A bare string is a line of text.
---@class FlyComponent
---@field type "text"|"heading"|"stat"|"stats"|"table"|"list"|"button"|"form"|"chart"|"progress"|"alert"|"code"|"divider"|"link"|"row"|"card"
---@field text? string `text`, `heading`, `alert`, `code`, `link`
---@field style? string `text`: normal, muted, mono, bold; `button`: normal, primary, danger
---@field label? string `stat`, `button`, `progress`
---@field value? any `stat`; `progress` from 0 to 1
---@field hint? string `stat`
---@field items? any[] `stats` (stat tables) or `list` (strings)
---@field columns? string[] `table`
---@field rows? any[][] `table`, up to 500
---@field action? string `button` and `form`: passed to `M.on_panel`
---@field confirm? string `button`: asks before running
---@field fields? {name: string, type?: "text"|"number"|"textarea"|"select"|"checkbox", label?: string, value?: any, options?: any[], placeholder?: string}[] `form`
---@field submit? string `form` button label
---@field kind? string `chart`: line or bar; `alert`: info, ok, warn, error
---@field labels? string[] `chart`
---@field series? {name?: string, values: number[]}[] `chart`, up to 8
---@field url? string `link`, http or https only
---@field title? string `card`
---@field children? FlyComponent[] `row` and `card`

---@class FlyFetchOptions
---@field method? string
---@field headers? table<string, string>
---@field query? table<string, string|number>
---@field body? string
---@field json? table
---@field timeout? integer Seconds, at most 120

---@class FlyFetchResult
---@field ok boolean
---@field status? integer
---@field reason? string
---@field url? string
---@field content_type? string
---@field text? string
---@field json? any
---@field error? string

---@class FlyHelp
---@field category? string
---@field description? string
---@field commands? table<string, string|{args?: string, desc?: string}>

---@class FlyConfigField
---@field key string
---@field type "string"|"number"|"bool"|"choice"
---@field default? any
---@field description? string
---@field secret? boolean
---@field required? boolean|string[]
---@field choices? string[]
---@field min? number
---@field max? number

---A module returns this table.
---@class FlyModule
---@field commands? table<string, string> Command name to handler name
---@field help? FlyHelp
---@field config? FlyConfigField[]
---@field every? table<string, string> Interval such as `10m` or `2h` to handler name
---@field at? table<string, string> `09:30`, `mon-fri 09:30`, or a cron expression such as `0 9 * * 1-5`, to handler name
---@field exports? table<string, string|function> Functions other modules may call with `ctx:call`
---@field on_event? table<string, string|fun(ctx: Ctx, data: any, ev: {name: string, from: string})> Bus events to handlers
---@field on_message? fun(ctx: Ctx, msg: FlyMessage) Needs `telegram.read`
---@field on_edit? fun(ctx: Ctx, msg: FlyMessage) Needs `telegram.read`
---@field on_delete? fun(ctx: Ctx, ev: FlyDeleteEvent) Needs `telegram.read`
---@field on_join? fun(ctx: Ctx, ev: FlyMembershipEvent) Needs `telegram.read`
---@field on_leave? fun(ctx: Ctx, ev: FlyMembershipEvent) Needs `telegram.read`
---@field on_reaction? fun(ctx: Ctx, ev: FlyReactionEvent) Needs `telegram.read`
---@field on_poll? fun(ctx: Ctx, ev: FlyPollEvent) Needs `telegram.read`
---@field on_status? fun(ctx: Ctx, ev: FlyStatusEvent) Needs `telegram.presence`
---@field on_typing? fun(ctx: Ctx, ev: {chat_id: integer, user_id: integer, action: string}) Needs `telegram.presence`; at most every 5 seconds per chat and person
---@field on_profile? fun(ctx: Ctx, ev: FlyProfileEvent) Needs `telegram.read`
---@field on_read? fun(ctx: Ctx, ev: {chat_id: integer, max_id: integer}) The other side read up to `max_id`; needs `telegram.read`
---@field on_story? fun(ctx: Ctx, ev: {chat_id: integer, story_id: integer, deleted: boolean}) Needs `telegram.read`
---@field on_chat_action? fun(ctx: Ctx, ev: FlyChatActionEvent) Service messages other than joins and leaves; needs `telegram.read`
---@field panel? FlyPanel A page and an Overview widget in the web panel; sandboxed modules need `panel.ui`
---@field on_panel? fun(ctx: Ctx, action: string, values: table): {toast?: string, error?: string, refresh?: boolean}? A button or form of the panel page was used
---@field on_callback? fun(ctx: Ctx, data: string, ev: {event_id: integer, label: string}) A button of `ctx:notify` was pressed in the inbox
---@field on_load? fun()
---@field on_unload? fun()

---The context of a command, an event, or a scheduled call.
---@class Ctx
local Ctx = {}

---Sends a message to the current chat.
---@param text string
---@param opts? FlyTextOptions
---@return integer? message_id
function Ctx:reply(text, opts) end

---Replies to the current message.
---@param text string
---@param opts? FlyTextOptions
---@return integer? message_id
function Ctx:answer(text, opts) end

---Edits the command message, or replies when it cannot be edited.
---@param text string
---@param opts? FlyTextOptions
function Ctx:edit(text, opts) end

---Messages of a chat, newest first. Needs `telegram.history`. At most 200 per call; reads
---count against a quota.
---@param chat? integer|string
---@param opts? {limit?: integer, offset_id?: integer, from?: integer, search?: string}
---@return FlyMessage[]
function Ctx:history(chat, opts) end

---Messages by id. Needs `telegram.history`.
---@param chat? integer|string
---@param ids integer[]
---@return FlyMessage[]
function Ctx:get_messages(chat, ids) end

---Searches all chats of the account. Needs `telegram.history`; a chat scope filters the results.
---@param query string
---@param limit? integer
---@return FlyMessage[]
function Ctx:search_global(query, limit) end

---Details of a user, group, or channel.
---@param chat integer|string `"@username"`, a chat id, `"me"`, or `"here"`
---@return FlyPeer
function Ctx:resolve(chat) end

---Members of a group or channel. Needs `telegram.history`.
---@param chat? integer|string
---@param opts? {limit?: integer, filter?: "recent"|"admins"|"bots"|"search", query?: string}
---@return FlyPeer[]
function Ctx:chat_members(chat, opts) end

---Chats of the account. Needs `telegram.history`; a chat scope filters the list.
---@param opts? {limit?: integer, filter?: "all"|"unread"|"users"|"groups"|"channels"}
---@return FlyPeer[]
function Ctx:dialogs(opts) end

---Marks a chat as read. Needs `telegram.history`.
---@param chat? integer|string
function Ctx:mark_read(chat) end

---Bans a user from a group; `seconds` of 0 or nil is for good. Needs `telegram.moderate`.
---@param chat? integer|string
---@param user? integer|string `"reply"` or nil for the sender of the replied message, `"@username"`, or an id
---@param seconds? integer
function Ctx:ban(chat, user, seconds) end

---Stops a user from writing. Needs `telegram.moderate`.
---@param chat? integer|string
---@param user? integer|string
---@param seconds? integer
function Ctx:mute(chat, user, seconds) end

---Lifts a ban or a mute. Needs `telegram.moderate`.
---@param chat? integer|string
---@param user? integer|string
function Ctx:unrestrict(chat, user) end

---Removes a user from a group; they can join again. Needs `telegram.moderate`.
---@param chat? integer|string
---@param user? integer|string
function Ctx:kick(chat, user) end

---Picks the text for the current language: the language itself, then English, then any.
---@param texts table<string, any> Such as `{ en = "Done", ru = "Готово" }`
---@return any
function Ctx:i18n(texts) end

---Shows a chat action such as "typing". Chats other than the current one or `me` need `telegram.send`.
---@param chat? integer|string `nil` or `"here"`, `"me"`, `"@username"`, or a chat id
---@param action? "typing"|"cancel"|"record_audio"|"record_video"|"record_round"|"choose_sticker"|"upload_photo"|"upload_video"|"upload_audio"|"upload_document"
function Ctx:typing(chat, action) end

---Deletes the current message.
function Ctx:delete() end

---The current message.
---@return FlyMessage?
function Ctx:message() end

---The message the current one replies to.
---@return FlyMessage?
function Ctx:replied() end

---Text of the current message.
---@return string
function Ctx:message_text() end

---Text of the replied message.
---@return string
function Ctx:replied_text() end

---Schedules a message in Telegram, 10 seconds to 365 days ahead.
---@param seconds integer
---@param text string
---@param target? "here"|"me"
function Ctx:schedule(seconds, text, target) end

---Sends a message. Chats other than the current one or `me` need `telegram.send`.
---@param chat? integer|string `nil` or `"here"`, `"me"`, `"@username"`, or a chat id
---@param text string
---@param opts? FlyTextOptions
---@return integer? message_id The id of the last message sent
function Ctx:send(chat, text, opts) end

---Edits a message this account sent. Needs `telegram.send` outside the current chat and `me`.
---@param chat? integer|string
---@param id integer
---@param text string
---@param opts? FlyTextOptions
function Ctx:edit_message(chat, id, text, opts) end

---Deletes messages. Needs `telegram.history`.
---@param chat? integer|string
---@param ids integer|integer[]
function Ctx:delete_messages(chat, ids) end

---Forwards messages. Needs `telegram.history` for the source and `telegram.send` for the target.
---@param from_chat? integer|string
---@param ids integer|integer[]
---@param to_chat? integer|string
---@return (integer|nil)[] new_ids
function Ctx:forward(from_chat, ids, to_chat) end

---Sends a poll. Needs `telegram.send` outside the current chat and `me`.
---@param chat? integer|string
---@param question string
---@param options string[] 2 to 10 options
---@param opts? {quiz?: boolean, correct?: integer, anonymous?: boolean, multiple?: boolean, solution?: string}
---@return integer message_id
function Ctx:send_poll(chat, question, options, opts) end

---Throws a die (or another animated emoji game) and returns the result Telegram chose.
---@param chat? integer|string
---@param emoji? string One of the dice emoji; a die by default
---@return integer? value, integer message_id
function Ctx:send_dice(chat, emoji) end

---Sends to Saved Messages.
---@param text string
function Ctx:send_saved(text) end

---Pins the replied message. Needs `telegram.history`.
function Ctx:pin() end

---Unpins the replied message. Needs `telegram.history`.
function Ctx:unpin() end

---Deletes messages from the replied one up to the command. Needs `telegram.history`.
---@return integer deleted
function Ctx:purge() end

---Mentions group members. Needs `telegram.history`.
---@param text? string
---@param limit? integer
---@return integer mentioned
function Ctx:tag_all(text, limit) end

---Reacts to the current message.
---@param emoji string
function Ctx:react(emoji) end

---Deletes the last own messages in the chat. Needs `telegram.history`.
---@param count integer
function Ctx:delete_last_own(count) end

---Details of the current or replied message. Needs `telegram.history`.
function Ctx:message_info() end

---A stored value. A sandboxed module sees only its own keys.
---@param key string
---@return any
function Ctx:db_get(key) end

---Stores a value; `nil` deletes the key. Sandboxed modules: at most 1000 keys, 256 KiB each.
---@param key string
---@param value any
---@param opts? {ttl?: integer} `ttl` makes the value expire after that many seconds
function Ctx:db_set(key, value, opts) end

---Adds to a number in one step, so parallel calls lose no increment. A missing key counts as 0.
---@param key string
---@param by? number 1 by default
---@return number
function Ctx:db_incr(key, by) end

---Calls an export of another module, which runs with its own permissions. Needs `module.call:<module>`.
---@param module string
---@param export string
---@return any
function Ctx:call(module, export, ...) end

---Sends an event to every module whose `M.on_event` handles `name`.
---@param name string
---@param data? any
---@return integer listeners
function Ctx:emit(name, data) end

---Calls `handler(ctx, data)` once, 1 second to 30 days from now, also after a restart.
---@param seconds integer
---@param handler string Name of a function in the module table
---@param data? any
---@return string id
function Ctx:after(seconds, handler, data) end

---@param id string
---@return boolean cancelled
function Ctx:cancel_timer(id) end

---Pending timers of this module.
---@return {id: string, handler: string, at: integer}[]
function Ctx:timers() end

---Writes a file into `data/modules/<module>/`. Sandboxed modules: 10 MiB per file, 50 MiB in all.
---@param name string Letters, digits, `.`, `_`, and `-`
---@param data string
---@return string path For `send_file`
function Ctx:file_write(name, data) end

---@param name string
---@return string? data
function Ctx:file_read(name) end

---@param name string
---@return boolean deleted
function Ctx:file_delete(name) end

---@return {name: string, path: string, size: integer}[]
function Ctx:file_list() end

---Sorted keys that start with `prefix`.
---@param prefix string
---@return string[]
function Ctx:db_keys(prefix) end

---A setting of this module from `M.config`.
---@param key string
---@return any
function Ctx:cfg(key) end

---Changes a setting of this module; `nil` resets it.
---@param key string
---@param value any
---@return any stored
function Ctx:cfg_set(key, value) end

---@return "en"|"ru"
function Ctx:lang() end

---The first command prefix.
---@return string
function Ctx:prefix() end

---Help text for everything, a module, or a command.
---@param query? string
---@return string
function Ctx:help(query) end

---Adds a notification to the panel inbox. With buttons, a press calls `M.on_callback`.
---@param text string
---@param opts? {buttons?: {[1]: string, [2]: string}[]} Up to 6 `{ label, data }` pairs; data up to 64 bytes
function Ctx:notify(text, opts) end

---Name, version, permissions, and trust of this module.
---@return {name: string, version: string, permissions: string[], trusted: boolean}
function Ctx:module_info() end

---@return number
function Ctx:uptime_seconds() end

---@param text string
---@return string hex
function Ctx:sha256(text) end

---@return string
function Ctx:uuid() end

---@return integer
function Ctx:now_ms() end

---Version, uptime, CPU, memory, counters, modules, and accounts.
---@return table
function Ctx:runtime_stats() end

---Masks secrets such as tokens and API hashes in a text.
---@param text string
---@return string
function Ctx:sanitize(text) end

---Waits without holding the Lua state.
---@param seconds number
function Ctx:sleep(seconds) end

---@param millis integer
function Ctx:sleep_ms(millis) end

---Text of a URL. Needs `network`.
---@param url string
---@return string
function Ctx:http_get(url) end

---Decoded JSON of a URL. Needs `network`.
---@param url string
---@return any
function Ctx:http_json_get(url) end

---Needs `network`.
---@param method string
---@param url string
---@param body? string
---@param headers? table<string, string>
---@return string
function Ctx:http_request(method, url, body, headers) end

---Needs `network`.
---@param method string
---@param url string
---@param body? string
---@param headers? table<string, string>
---@return any
function Ctx:http_json_request(method, url, body, headers) end

---Uploads a file from `data/downloads/` as multipart. Needs `network` and `telegram.media`.
---@param method string
---@param url string
---@param file_field string
---@param path string
---@param fields? table<string, string>
---@param headers? table<string, string>
---@return any
function Ctx:http_json_multipart_file_request(method, url, file_field, path, fields, headers) end

---An HTTP request that never raises for network problems or statuses. Needs `network`.
---@param url string
---@param opts? FlyFetchOptions
---@return FlyFetchResult
function Ctx:fetch(url, opts) end

---Downloads the media of the replied message to `data/downloads/`. Needs `telegram.media`.
---@param name? string
---@return string path
function Ctx:download_replied_media(name) end

---Downloads a URL to `data/downloads/`. Needs `network` and `telegram.media`.
---@param url string
---@param name? string
---@return string path
function Ctx:download_url(url, name) end

---Sends a file from `data/downloads/` or the module folder. Needs `telegram.media`, and
---`telegram.send` for a chat other than the current one or `me`.
---@param path string
---@param caption? string
---@param opts? FlyTextOptions|{chat?: integer|string, as?: "photo"|"document"|"video"|"round"|"voice"|"audio"|"sticker", spoiler?: boolean}
---@return integer message_id
function Ctx:send_file(path, caption, opts) end

---An environment variable. Needs `secrets`.
---@param key string
---@return string?
function Ctx:env_get(key) end

---Runs a shell command and streams its output. Needs `shell`.
---@param command string
function Ctx:run_term(command) end

---Runs a program with arguments. Needs `shell`.
---@param program string
---@param args string[]
function Ctx:run_process(program, args) end

---Installs a module from a URL or path. Needs `modules.install`.
---@param source string
---@param name? string
function Ctx:install_module(source, name) end

---Installs the replied `.lua` file. Needs `modules.install`.
---@param name? string
function Ctx:install_replied_module(name) end

---Same as `install_module`. Needs `modules.install`.
---@param source string
---@param name? string
function Ctx:install_plugin(source, name) end

---Same as `install_replied_module`. Needs `modules.install`.
---@param name? string
function Ctx:install_replied_plugin(name) end

---Answers a permission request with `once`, `scope`, `always`, or `deny`. Needs `core.admin`.
---@param id integer
---@param choice "once"|"scope"|"always"|"deny"
---@return string outcome
function Ctx:perm_decide(id, choice) end

---Needs `core.admin`.
---@return table
function Ctx:premium_status() end

---Needs `core.admin`.
---@param what string
---@param value? string
---@param extra? string
function Ctx:premium_set(what, value, extra) end

---Needs `core.admin`.
---@return table[]
function Ctx:modules_list() end

---Needs `core.admin`.
---@param name string
---@param enabled boolean
function Ctx:module_set_enabled(name, enabled) end

---Needs `core.admin`.
---@param name string
function Ctx:module_reload(name) end

---Needs `core.admin`.
---@param name string
function Ctx:module_remove(name) end

---Needs `core.admin`.
---@param name? string
function Ctx:module_restore(name) end

---Needs `core.admin`.
---@param name string
---@return table
function Ctx:module_config(name) end

---Needs `core.admin`.
---@param name string
---@param key string
---@param value? string
function Ctx:module_config_set(name, key, value) end

---Needs `core.admin`.
---@return string[]
function Ctx:prefixes() end

---Needs `core.admin`.
---@param values string[]
function Ctx:set_prefixes(values) end

---Needs `core.admin`.
---@param code "en"|"ru"
function Ctx:set_lang(code) end

---Needs `core.admin`.
---@return integer[]
function Ctx:sudo_list() end

---Needs `core.admin`.
---@param users integer[]
function Ctx:sudo_set(users) end

---A one-time login link for the panel. Needs `core.admin`.
---@return string
function Ctx:panel_link() end

---Needs `core.admin`.
function Ctx:restart() end

---Needs `core.admin`.
---@return table
function Ctx:check_update() end

---Needs `core.admin`.
function Ctx:self_update() end

---Needs `core.admin`.
function Ctx:update_project() end

---Sends a backup to Saved Messages. Needs `core.admin`.
function Ctx:backup() end

---Restores the replied backup. Needs `core.admin`.
function Ctx:restore_backup() end

---The account of this call. Needs `core.admin`.
---@return table
function Ctx:account() end

---Needs `core.admin`.
---@return table
function Ctx:account_counts() end

---Needs `core.admin`.
---@param options table
---@return table
function Ctx:cleanup_preview(options) end

---Needs `core.admin`.
---@param code string
function Ctx:cleanup_run(code) end

---Needs `core.admin`.
---@param action string
---@param days? integer
function Ctx:account_bulk(action, days) end

---Needs `core.admin`.
---@return string[]
function Ctx:persona_kinds() end

---Needs `core.admin`.
---@return table
function Ctx:persona_check() end

---Needs `core.admin`.
---@param kind string
---@return table
function Ctx:persona_apply(kind) end

---Needs `core.admin`.
---@return table
function Ctx:persona_restore() end

---Needs `core.admin`.
---@return table
function Ctx:persona_status() end

---Needs `core.admin`.
---@return table[]
function Ctx:jobs() end

---Needs `core.admin`.
---@param id string
function Ctx:job_cancel(id) end

---Needs `core.admin`.
---@param update table
---@return table
function Ctx:profile_update(update) end

---Needs `core.admin`.
---@return table[]
function Ctx:auto_rules() end

---Needs `core.admin`.
---@param rule table
---@return table
function Ctx:auto_save(rule) end

---Needs `core.admin`.
---@param id string
---@param enabled boolean
function Ctx:auto_toggle(id, enabled) end

---Needs `core.admin`.
---@param id string
function Ctx:auto_delete(id) end

---Message formatting helpers.
---@class FlyUi
---@field icons table<string, string> Icons, premium emoji where available
---@field plain_icons table<string, string>
ui = {}

---@param id string|integer Premium emoji id
---@param fallback string
---@return string
function ui.emoji(id, fallback) end

---@param name string
---@return string
function ui.icon(name) end

---@param value any
---@return string
function ui.mono(value) end

---@param value any
---@return string
function ui.bold(value) end

---@param value any
---@return string
function ui.italic(value) end

---@param text string
---@param lang? string
---@return string
function ui.code(text, lang) end

---@param lines string[]
---@return string
function ui.join(lines) end

---@param icon string
---@param text string
---@return string
function ui.title(icon, text) end

---@param icon string
---@param title string
---@param lines string[]
---@param footer? string
---@return string
function ui.card(icon, title, lines, footer) end

---@param label string
---@param value any
---@return string
function ui.kv(label, value) end

---@param enabled boolean
---@param on_text? string
---@param off_text? string
---@return string
function ui.status(enabled, on_text, off_text) end

---@param title string
---@param enabled boolean
---@param detail? string
---@return string
function ui.toggle(title, enabled, detail) end

---@param title string
---@param detail? string
---@return string
function ui.ok(title, detail) end

---@param title string
---@param detail? string
---@return string
function ui.err(title, detail) end

---@param title string
---@param detail? string
---@return string
function ui.warn(title, detail) end

---@param title string
---@param detail? string
---@return string
function ui.info(title, detail) end

---@param title string
---@return string
function ui.wait(title) end

---@param prefix string
---@param command string
---@param variants string[]
---@param description? string
---@return string
function ui.usage(prefix, command, variants, description) end

---@param items string[]
---@param bullet? string
---@return string
function ui.list(items, bullet) end

---@param title string
---@param lines string[]
---@return string
function ui.section(title, lines) end

---@param fraction number
---@param width? integer
---@return string
function ui.bar(fraction, width) end

---@param seconds number
---@return string
function ui.duration(seconds) end

---@param value number
---@return string
function ui.bytes(value) end

---Seconds in a text such as `2h30m`.
---@param text string
---@return integer?
function ui.parse_duration(text) end

---@param user_id integer
---@param name string
---@return string
function ui.mention(user_id, name) end

---The first word and the rest.
---@param args string
---@return string first, string rest
function ui.split(args) end

---@param err any
---@return string
function ui.error_text(err) end

---Calls `fn` and returns its results, or `nil` and an error text.
---@param fn function
---@return any ...
function ui.try(fn, ...) end

---Words of an argument string.
---@param args string
---@return string[]
function ui.args(args) end

---@param value string
---@return string
function ui.trim(value) end

---A nested value by a dotted path.
---@param value table
---@param path string
---@param default? any
---@return any
function ui.get(value, path, default) end

---The first argument that is not `nil` or empty.
---@return any
function ui.first(...) end

---@param value number
---@param decimals? integer
---@return string
function ui.num(value, decimals) end

---@param value string
---@return string
function ui.urlencode(value) end

---@param params table<string, string|number>
---@return string
function ui.query(params) end

---@param text string
---@param max integer
---@return string
function ui.clip(text, max) end

---Rows aligned in a monospaced block.
---@param rows any[][]
---@param opts? {header?: boolean, align?: ("l"|"r")[]}
---@return string
function ui.table(rows, opts) end

---Bars for a list of numbers, such as `▁▅█`.
---@param values number[]
---@return string
function ui.sparkline(values) end

---JSON helpers; `null` decodes to `nil`.
json = {}

---@param value any
---@return string
function json.encode(value) end

---@param text string
---@return any
function json.decode(text) end
