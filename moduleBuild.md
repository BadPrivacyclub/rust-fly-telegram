# Module authoring guide

fly-telegram modules are Lua 5.4 scripts in the `modules/` directory of your data
directory. They load at startup and **reload automatically** when you save the file.

- [Tutorial: your first module in 5 minutes](#tutorial-your-first-module-in-5-minutes)
- [Minimal module](#minimal-module)
- [Module structure](#module-structure)
- [Help: `M.help`](#help-mhelp)
- [Settings: `M.config`](#settings-mconfig)
- [Events: `M.on_message`](#events-mon_message)
- [More events and schedules](#more-events-and-schedules)
- [The `ctx` API](#the-ctx-api)
- [Pages and widgets in the panel](#pages-and-widgets-in-the-panel)
- [History, sending, moderation, and the platform](#history-sending-moderation-and-the-platform)
- [The `ui` library](#the-ui-library)
- [The `json` library](#the-json-library)
- [Permissions and the sandbox](#permissions-and-the-sandbox)
- [Manifests and signing](#manifests-and-signing)
- [Hot reload, enabling, disabling](#hot-reload-enabling-disabling)
- [Full example](#full-example)
- [Cookbook](#cookbook)
- [Debugging and testing](#debugging-and-testing)
- [Common errors](#common-errors)
- [Publishing to the marketplace](#publishing-to-the-marketplace)
- [Example modules](#example-modules)

---

## Tutorial: your first module in 5 minutes

You only need a text editor and a running fly-telegram. A Lua module is a single file.

**1. Create the file.** Find the `modules/` folder in your data directory: the folder
next to the executable, or the one shown as `Data:` when fly-telegram starts. Create
`modules/greet.lua`:

```lua
local M = {}

M.commands = { greet = "greet_cmd" }

function M.greet_cmd(ctx, args)
    ctx:edit("👋 Hi, " .. (args ~= "" and args or "stranger") .. "!")
end

return M
```

**2. Try it.** In any chat, send `.greet Alex`. Your message changes to
`👋 Hi, Alex!`. You don't need to restart: modules reload as soon as you save the file.

**3. Make it pretty.** Swap the raw string for the shared `ui` helpers, so the output
looks like the built-in modules:

```lua
ctx:edit(ui.ok("Hi, " .. (args ~= "" and args or "stranger") .. "!"))
```

**4. Document it.** Add `M.help`, and the command appears in `.help` with a description,
both in Telegram and in the panel:

```lua
M.help = {
    category = "fun",
    description = "Friendly greetings",
    commands = { greet = { args = "[name]", desc = "Say hi" } },
}
```

**5. Make it configurable.** Declare a setting. It shows up in `.cfg greet` and as a form
in the panel (Modules → Configure):

```lua
M.config = {
    { key = "emoji", type = "string", default = "👋", description = "Emoji before the greeting" },
}
-- in the handler:
ctx:edit(ctx:cfg("emoji") .. " Hi, " .. name .. "!")
```

**6. Remember things.** `ctx:db_set` and `ctx:db_get` persist values, including
tables, across restarts:

```lua
local count = (ctx:db_get("greet.count") or 0) + 1
ctx:db_set("greet.count", count)
```

That covers the essentials. The rest of this guide is reference material and recipes.
Copy a module from [`examples/modules/`](examples/modules) to start from working code.

---

## Minimal module

```lua
local M = {}

M.commands = { hello = "hello_cmd" }

function M.hello_cmd(ctx, args)
    ctx:edit("👋 Hello, " .. (args ~= "" and args or "world") .. "!")
end

return M
```

Save it as `modules/hello.lua` and send `.hello` from your account.

---

## Module structure

A module returns a table:

| Field | Required | Purpose |
|---|---|---|
| `M.commands` | yes | Command name → handler function name |
| `M.help` | recommended | Category, description, and per-command usage for `.help` and the panel |
| `M.config` | optional | Settings schema: validated, and editable with `.cfg` and in the panel |
| `M.on_message` | optional | Called for every new message (see [events](#events-mon_message)) |
| `M.on_edit`, `M.on_delete`, `M.on_join`, `M.on_leave`, `M.on_reaction`, `M.on_load`, `M.on_unload` | optional | Other events (see [more events](#more-events-and-schedules)) |
| `M.every`, `M.at` | optional | Scheduled handlers |
| `M.meta` | optional | Informational (`name`, `version`); the manifest is authoritative |

Handlers receive `ctx` and `args`. `args` is everything after the command, trimmed:

```text
.greet  Alice Bob    →  args == "Alice Bob"
```

Several commands can point to the same handler (aliases):

```lua
M.commands = { eval = "eval_cmd", e = "eval_cmd" }
```

Command names are matched case-insensitively against every configured prefix
(`.` by default; see `.prefix`).

---

## Help: `M.help`

```lua
M.help = {
    category = "utils",            -- see the list below, or any custom title
    description = "Everyday helpers",
    commands = {
        weather = { args = "[city]", desc = "Current weather" },
        calc = "Calculator",       -- shorthand: description only
    },
}
```

Known categories, shown in this order and translated: `core`, `modules`, `messaging`,
`automation`, `security`, `groups`, `info`, `utils`, `files`, `ai`, `music`, `fun`.
Commands you don't document are still listed.

`.help weather` shows the module card with the `weather` line highlighted.

---

## Settings: `M.config`

Declare settings once. Users edit them with `.cfg <module> <key> <value>`
or in a panel form, and you read them with `ctx:cfg(key)`.

```lua
M.config = {
    { key = "provider", type = "select", options = { "openai", "anthropic" }, default = "openai",
      description = "Which provider to use" },
    { key = "api_key", type = "string", secret = true, required = true, description = "API key" },
    { key = "limit", type = "number", default = 10 },
    { key = "verbose", type = "bool", default = false },
    { key = "prompt", type = "text", default = "Be brief." },
}
```

| Type | Accepted input |
|---|---|
| `string`, `text` | any text (`text` gets a multi-line editor in the panel) |
| `number` | integers or decimals |
| `bool` | `on/off`, `true/false`, `yes/no`, `1/0` |
| `select` | one of `options` |

- `ctx:cfg(key)` returns the stored value, or `default` when nothing is stored.
- `ctx:cfg_set(key, value)` validates and stores the value. `nil` resets it.
- `secret = true` hides the value in `.cfg` and the panel. It can be replaced
  but never read back.
- `required = true` means the module cannot work without the value. Until it is set,
  every command of the module answers with a "Setup needed" card that shows the exact
  `.cfg` command to run, and the panel marks the field as required. Use
  `required = { "ask", "img" }` when only some commands need it.
- `ctx:cfg(key)` returns `nil` (never a special "null" value) for empty settings, so
  `ctx:cfg("city") or "Berlin"` works as expected.
- Users can set several values at once (`.cfg weather city=Berlin units=imperial`),
  and can name a command instead of the module (`.cfg weather city Berlin`).
- Values are stored under `cfg.<module>.<key>`, and sandboxed modules can only access
  their own.

---

## Events: `M.on_message`

```lua
function M.on_message(ctx, msg)
    if msg.from_self or msg.is_command then return end
    if msg.text:lower():find("ping") then
        ctx:answer("pong")
    end
end
```

The function runs for every **new** message in every chat, including your own. Keep it
fast and return early. `ctx` is bound to that message, so `ctx:reply`, `ctx:answer`, and
`ctx:react` act on it.

Fields of `msg` (the same table `ctx:message()` returns):

| Field | |
|---|---|
| `id`, `chat_id`, `text`, `date` | Basic data (`chat_id` uses the Bot API format) |
| `sender_id`, `sender_name`, `sender_username`, `sender_is_bot` | Sender details, when known |
| `chat_title` | Group or channel title, or the user's name in private chats |
| `outgoing`, `from_self` | Sent by this account |
| `mentioned` | You were mentioned |
| `is_private`, `is_saved`, `is_group` | Chat type |
| `is_command` | Starts with a configured prefix |
| `reply_to_id`, `has_media` | |
| `action`, `action_users` | `"join"`, `"leave"`, or `"other"` for service messages, plus the affected user IDs |

Sandboxed modules receive events only with the `telegram.read` permission.

### More events and schedules

| Handler | Called with | When |
|---|---|---|
| `M.on_edit(ctx, msg)` | the message table | A message was edited |
| `M.on_delete(ctx, ev)` | `{ chat_id, ids, messages }` | Messages were deleted. `chat_id` is known for channels and supergroups only. `messages` (id, chat_id, sender_id, text) holds what anti-delete kept, and only with `telegram.deleted` |
| `M.on_join(ctx, ev)`, `M.on_leave(ctx, ev)` | `{ chat_id, user_ids, by_link }` | Members joined or left a group |
| `M.on_reaction(ctx, ev)` | `{ chat_id, message_id, reactions = { { emoji, count } } }` | Reactions on a message changed |
| `M.on_poll(ctx, ev)` | `{ kind = "results" or "vote", poll_id, ... }` | Poll results changed, or someone voted in a public poll |
| `M.on_profile(ctx, ev)` | `{ user_id, field, old, new, changes }` | A user changed their name or username |
| `M.on_read(ctx, ev)` | `{ chat_id, max_id }` | The other side read your messages up to `max_id` |
| `M.on_story(ctx, ev)` | `{ chat_id, story_id, deleted }` | A story was posted or deleted |
| `M.on_chat_action(ctx, ev)` | `{ chat_id, message_id, action_type, actor_id, ... }` | A service message other than a join or leave: a pin, a new title, a call |
| `M.on_status(ctx, ev)` | `{ user_id, status, online, last_seen }` | A user went online or offline; needs `telegram.presence` |
| `M.on_typing(ctx, ev)` | `{ chat_id, user_id, action }` | Someone types or records; needs `telegram.presence`, at most every 5 seconds per chat and person |
| `M.on_callback(ctx, data, ev)` | the data of the button, `{ event_id, label }` | A button of `ctx:notify` was pressed in the inbox |
| `M.on_event[name](ctx, data, ev)` | the emitted data, `{ name, from }` | Another module called `ctx:emit(name, data)` |
| `M.on_load()`, `M.on_unload()` | nothing | The module was loaded, or is being unloaded or replaced |

Message events need `telegram.read` in a sandboxed module, presence events
`telegram.presence`, and both follow the chat and account scopes. Each handler runs in its
own task with the usual time limit.

Scheduled handlers run once per connected account, with a `ctx` that has no message:

```lua
M.every = { ["10m"] = "tick", ["2h"] = "sync" }   -- s, m, h, d; at least 1m
M.at = {
    ["09:00"] = "morning",                          -- local time, every day
    ["mon-fri 18:30"] = "evening",                  -- days with a time
    ["*/15 9-17 * * 1-5"] = "office",               -- a cron expression
}

function M.morning(ctx)
    ctx:send("me", "Good morning")
end
```

`every` waits one full interval after the start before its first run. A run of `at` missed
while the userbot was off is not made up. A scheduled call is outside any chat, so a
permission scoped to chats does not cover it.

---

## The `ctx` API

Methods are called with `:` and run asynchronously; Lua awaits them for you. Methods
marked with a permission fail with a clear error if the module doesn't have it.

### Messages

| Method | Description |
|---|---|
| `ctx:edit(text)` | Edit the command message (falls back to a new message) |
| `ctx:reply(text)` | Send a message to the same chat |
| `ctx:answer(text)` | Reply quoting the current message |
| `ctx:delete()` | Delete the current message |
| `ctx:react(emoji)` | React to the current message |
| `ctx:message()` | Current message as a table (see [events](#events-mon_message)) |
| `ctx:replied()` | The replied message: `{ id, text, sender_id, sender_name, sender_username, outgoing, has_media }`, or `nil` |
| `ctx:message_text()`, `ctx:replied_text()` | Text only |
| `ctx:schedule(seconds, text, target)` | Telegram-scheduled message. `target` is `"here"` (default) or `"me"` (Saved Messages), with a delay from 10 s to 365 days |
| `ctx:send_saved(text)` | Send to Saved Messages |
| `ctx:send(chat, text)` | Send to `"me"`, `"@username"`, or a chat id. Other chats than `me` need `telegram.send`, and its chat scope applies to the target |
| `ctx:pin()`, `ctx:unpin()` | Pin or unpin the replied message (`telegram.history`) |
| `ctx:purge()` | Delete from the replied message to the current one; returns the count (`telegram.history`) |
| `ctx:tag_all(text, limit)` | Mention group members, five per message (`telegram.history`) |
| `ctx:delete_last_own(n)` | Delete your last `n` messages here (`telegram.history`) |
| `ctx:message_info()` | Chat, user, and DC info as markdown (`telegram.history`) |

Text is Telegram markdown: `**bold**`, `__italic__`, `` `code` ``, fenced code blocks,
and `[text](url)`. Long text is split automatically.

### Storage and settings

| Method | Description |
|---|---|
| `ctx:db_get(key)` | Stored value, or `nil` |
| `ctx:db_set(key, value)` | Store a string, number, boolean, or table. `nil` deletes the key |
| `ctx:db_keys(prefix)` | Sorted keys starting with `prefix` |
| `ctx:cfg(key)`, `ctx:cfg_set(key, value)` | Module settings (see above) |
| `ctx:prefix()` | The first command prefix, for usage hints |
| `ctx:lang()` | `"en"` or `"ru"` |
| `ctx:help(query)` | Help text for everything, a module, or a command |

Use a prefix like `mymodule.` for your keys. A sandboxed module has its own key space:
its keys are stored under `mod.<module>.`, `ctx:db_keys` returns them without that prefix,
and keys of the core and of other modules are out of reach. `<module>` is the file name,
whatever the manifest says. Trusted modules use the keys as given.

### Network (`network`)

Sandboxed modules reach public servers only: requests to `localhost`, loopback, private,
link-local, and other special addresses are refused, also after a redirect and when a name
resolves to such an address. Trusted modules can reach any address.

| Method | Description |
|---|---|
| `ctx:fetch(url, options)` | **Recommended.** Never raises for network problems: returns `{ ok, status, text, json, error }` |
| `ctx:http_get(url)` | Text response; raises on network errors and non-2xx statuses |
| `ctx:http_json_get(url)` | Decoded JSON; raises like `http_get` |
| `ctx:http_request(method, url, body, headers)` | Text response |
| `ctx:http_json_request(method, url, body, headers)` | Decoded JSON |
| `ctx:http_json_multipart_file_request(method, url, field, path, fields, headers)` | Upload a local file (also needs `telegram.media`) |

All requests send a `fly-telegram/<version>` User-Agent (some APIs reject requests
without one), follow up to 10 redirects, time out after 25 s, and accept responses up
to 4 MiB. JSON `null` becomes `nil`. Errors are written for people, for example
`rdap.org answered HTTP 404 Not Found` or `wttr.in did not respond within 25 s`.

`ctx:fetch` options, all optional:

| Option | Meaning |
|---|---|
| `method` | `"GET"` by default, `"POST"` when `json` is given |
| `query` | Table appended to the URL, encoded for you: `{ q = "new york", n = 5 }` |
| `headers` | Table of header names and values |
| `json` | Table sent as a JSON body (sets `Content-Type`) |
| `body` | Raw text body |
| `timeout` | Seconds, 1–120 (default 25) |

The result: `ok` (2xx), `status` (0 when there was no answer at all), `reason`, `text`,
`json` (decoded when the body is JSON, even for error statuses), `error` (a readable
message when `ok` is false), `url` (after redirects), `content_type`.

```lua
local res = ctx:fetch("https://api.example.com/v1/search", { query = { q = text } })
if not res.ok then
    return ctx:edit(ui.err("Search failed", ui.mono(res.error)))
end
local first = ui.get(res.json, "items.1.title")   -- nil if anything is missing
```

### Files (`telegram.media`)

| Method | Description |
|---|---|
| `ctx:download_replied_media(name)` | Save replied media under `data/downloads/`; returns the path |
| `ctx:download_url(url, name)` | Download a URL under `data/downloads/` (also needs `network`) |
| `ctx:send_file(path, caption)` | Upload a relative path to the chat |

Paths must be relative and must not contain `..`.

### Runtime and processes

| Method | Description |
|---|---|
| `ctx:runtime_stats()` | `{ version, uptime_seconds, cpu_percent, memory_bytes, updates_seen, commands_seen, errors_seen, modules, accounts, top_commands, os, arch }` |
| `ctx:now_ms()`, `ctx:sleep(s)`, `ctx:sleep_ms(ms)` | Time helpers (sleeps are capped at one day) |
| `ctx:notify(text)` | Add a notification to the panel inbox |
| `ctx:sanitize(text)` | Mask secrets (API hash, tokens) in text before you show it |
| `ctx:env_get(name)` | Read an environment variable (`secrets`) |
| `ctx:run_process(program, args)` | Run a program without a shell and show its output (`shell`) |
| `ctx:run_term(command)` | Run a shell command with live output (`shell`) |

### Utilities

| Method | Description |
|---|---|
| `ctx:sha256(text)` | Hex SHA-256 of a string |
| `ctx:uuid()` | Random UUID v4 |

### Administration (`core.admin`)

Used by the built-in `settings`, `updater`, and `backup` modules: `modules_list`,
`module_set_enabled`, `module_reload`, `module_remove`, `module_restore`,
`module_config`, `module_config_set`, `set_prefixes`, `set_lang`, `sudo_list`,
`sudo_set`, `panel_link`, `restart`, `check_update`, `self_update`, `backup`,
`restore_backup`, `install_module` (`modules.install`).

Account tools (used by the built-in `account` module):

| Method | Description |
|---|---|
| `ctx:account()` | `{ id, name, session }` of the account that received the command |
| `ctx:account_counts()` | `{ users, bots, groups, channels, contacts, archived, unread }` |
| `ctx:cleanup_preview(options)` | Builds a cleanup plan and returns counts, a sample, and a confirmation `code` |
| `ctx:cleanup_run(code)` | Starts the previewed cleanup as a background task; returns the task ID |
| `ctx:account_bulk(action, days)` | `read_all`, `archive_inactive`, `mute_all`, or `export` as a task |
| `ctx:jobs()`, `ctx:job_cancel(id)` | Background tasks and cancellation |
| `ctx:profile_update({ first_name, last_name, about, username })` | Edit the profile |

Cleanup options: `contacts`, `groups`, `channels`, `private_chats`, `bots` (what to
clean), and filters `inactive_days`, `keep_ids`, `keep_usernames`, `keep_admin`
(default `true`), `keep_pinned` (default `true`), `archived_only`, `revoke`.

Automations (used by the built-in `auto` module):

| Method | Description |
|---|---|
| `ctx:auto_rules()` | All rules |
| `ctx:auto_save(rule)` | Create or update a rule (validated); returns the saved rule with its `id` |
| `ctx:auto_toggle(id, enabled)`, `ctx:auto_delete(id)` | Manage rules |

A rule is a table with `type` (`schedule`, `away_reply`, `forward`, `auto_delete`,
`profile_clock`, `bio_rotation`, `presence`, `auto_read`), optional `name`,
`accounts` (user IDs, empty for all), `utc_offset_minutes`, and the type's own fields,
the same ones the panel editor shows.

---

## Pages and widgets in the panel

A module can add a page to the panel navigation and a card to the Overview. It returns a
tree of components; the panel draws them, so the page looks like the rest of the panel and
no markup or script of the module reaches the browser. Sandboxed modules need `panel.ui`.

```lua
M.panel = {
    title = "Prices",   -- navigation label
    icon = "chart",
    render = "page",    -- the page
    widget = "card",    -- a card on the Overview
    refresh = 30,       -- seconds; omit for no automatic refresh
}

function M.page(ctx)
    local rows = {}
    for symbol, price in pairs(ctx:db_get("prices") or {}) do
        rows[#rows + 1] = { symbol, price }
    end
    return {
        { type = "stats", items = { { label = "Tracked", value = #rows }, { label = "Alerts", value = 2 } } },
        { type = "chart", kind = "line", labels = { "Mon", "Tue", "Wed" }, series = { { name = "BTC", values = { 95, 97, 96 } } } },
        { type = "table", columns = { "Symbol", "Price" }, rows = rows },
        { type = "form", action = "add", submit = "Track", fields = {
            { name = "symbol", label = "Symbol", placeholder = "ETH" },
            { name = "alert", type = "number", label = "Alert below" },
        } },
        { type = "button", label = "Clear", action = "clear", style = "danger", confirm = "Remove all?" },
    }
end

function M.card(ctx)
    return { { type = "stat", label = "BTC", value = "97 000", hint = "updated a minute ago" } }
end

function M.on_panel(ctx, action, values)
    if action == "add" then
        -- values.symbol, values.alert
        return { toast = "Tracking " .. values.symbol }
    end
    return { refresh = true }
end
```

Components: `text`, `heading`, `stat`, `stats`, `table`, `list`, `button`, `form` (text, number,
textarea, select, checkbox fields), `chart` (line or bar), `progress`, `alert`, `code`,
`divider`, `link` (http and https only), and `row` and `card` to group others; a bare string
is a line of text. Unknown components and fields are dropped, texts are clipped, a render
returns at most 1500 components nested up to 6 levels, and every value is shown as text.
Pages, widgets, and actions run on the first connected account, within the usual time limit.

---

## History, sending, moderation, and the platform

`fly.d.lua` (see [Debugging and testing](#debugging-and-testing)) lists every argument and
field; this section shows what each part is for. A `chat` argument is `nil` or `"here"` for
the current chat, `"me"` for Saved Messages, `"@username"`, or a chat id.

### Messages

```lua
local id = ctx:send(chat, "Leaderboard", { parse = "html", silent = true })  -- returns the id
ctx:edit_message(chat, id, ui.table(rows, { header = true }))               -- update it later
ctx:send_poll(chat, "2 + 2?", { "3", "4", "5" }, { quiz = true, correct = 2 })
local value = ctx:send_dice(chat, "\u{1F3B2}")       -- the value Telegram chose
ctx:send_file(path, "caption", { chat = chat, as = "voice" })
ctx:forward("here", { 10, 11 }, "me")
ctx:typing(chat, "typing")
```

`reply`, `answer`, `edit`, and `send` take `{ parse = "markdown"|"html"|"plain", split,
reply_to, silent, link_preview, schedule }`. Message tables carry `media_type`, `entities`
(with the text each one covers), `forward_from`, `thread_id`, and `action_type`.
`ctx:i18n({ en = "Done", ru = "Готово" })` picks the text for the current language.

| Method | Permission |
|---|---|
| `send`, `edit_message`, `send_poll`, `send_dice`, `typing`, `send_file` to another chat | `telegram.send`, except the current chat and `me` |
| `history`, `get_messages`, `search_global`, `chat_members`, `dialogs`, `mark_read`, `delete_messages`, `forward` (source) | `telegram.history` |
| `ban`, `mute`, `unrestrict`, `kick` | `telegram.moderate` |
| `resolve` | none |

`history` returns up to 200 messages per call (`{ limit, offset_id, from, search }`), and
reads count against a quota of 2000 messages in a burst, then 20 per second.

### Calls between modules and the event bus

```lua
-- ai.lua
M.exports = { summarize = "summarize_export" }
function M.summarize_export(ctx, text) return "..." end

-- digest.lua, with the permission module.call:ai
local summary = ctx:call("ai", "summarize", text)

-- one module tells the others
ctx:emit("price.alert", { symbol = "BTC", price = 100000 })
M.on_event = { ["price.alert"] = "on_price" }
```

The called module runs with its own permissions and settings. Values cross as JSON, and
calls nest at most four levels.

### Timers, counters, and files

```lua
local id = ctx:after(3600, "remind", { chat = msg.chat_id })  -- survives a restart
ctx:cancel_timer(id)
ctx:db_incr("messages." .. msg.sender_id)                      -- no lost increments
ctx:db_set("cache.rate", rate, { ttl = 600 })                  -- gone after 10 minutes
local path = ctx:file_write("chart.png", bytes)                -- data/modules/<module>/
ctx:send_file(path)
```

### Buttons in the inbox

```lua
ctx:notify("BTC fell below 90k", { buttons = { { "Remind in an hour", "remind" }, { "Ignore", "ignore" } } })
function M.on_callback(ctx, data, ev)
    if data == "remind" then ctx:after(3600, "check") end
end
```

---

## The `ui` library

A global `ui` table gives every module the same look. Each function returns a string;
pass it to `ctx:edit`.

```lua
ctx:edit(ui.card("📝", "Notes", { ui.kv("Saved", 3), ui.status(true) }, "Footer hint"))
ctx:edit(ui.ok("Saved", ui.mono(name)))
ctx:edit(ui.err("Request failed", ui.error_text(err)))
ctx:edit(ui.usage(ctx:prefix(), "note", { "save <name> <text>", "del <name>" }))
```

| Function | Result |
|---|---|
| `ui.card(icon, title, lines, footer)` | Bold title, lines joined with line breaks, italic footer |
| `ui.ok/err/warn/info(title, detail)` | Card with ✅ ❌ ⚠️ ℹ️ |
| `ui.toggle(title, enabled, detail)` | 🟢/⚪ status card |
| `ui.usage(prefix, command, variants, description)` | Usage block |
| `ui.wait(text)` | ⏳ progress line |
| `ui.kv(label, value)` | `▸ label: value` |
| `ui.status(on, on_text, off_text)` | 🟢 on / ⚪ off |
| `ui.mono(v)`, `ui.bold(v)`, `ui.italic(v)`, `ui.code(text, lang)` | Formatting, safely escaped |
| `ui.list(items, bullet)`, `ui.section(title, lines)`, `ui.join(lines)` | Layout |
| `ui.bar(fraction, width)` | `▰▰▰▱▱` |
| `ui.duration(seconds)`, `ui.bytes(n)` | `1h 5m`, `3.2 MB` |
| `ui.parse_duration("1h30m")` | `5400` (accepts `s m h d w` or plain seconds); `nil` if invalid |
| `ui.mention(user_id, name)` | Clickable mention |
| `ui.split(args)` | First word and the rest |
| `ui.args(args)` | List of words; `"double quotes"` keep spaces |
| `ui.trim(text)` | Text without surrounding spaces (`""` for `nil`) |
| `ui.get(value, "a.b.1.c", default)` | Safe deep access into decoded JSON; numbers index arrays. Never raises |
| `ui.first(a, b, ...)` | First value that is not `nil`, `false`, or `""` |
| `ui.num(value, decimals)` | `12.5`, `3`; `—` for anything that is not a number |
| `ui.clip(text, max)` | Shortens text to `max` characters (UTF-8 aware) with `…` |
| `ui.urlencode(text)`, `ui.query(table)` | URL encoding: `ui.query({ q = "a b" })` → `q=a%20b` |
| `ui.error_text(err)` | A clean message from a caught error: no stack traceback or `runtime error:` |
| `ui.try(fn, ...)` | `pcall` that returns the results, or `nil` and `ui.error_text(err)` |
| `ui.icons` | Shared emoji set |

---

## The `json` library

```lua
local body = json.encode({ model = "x", messages = { { role = "user", content = prompt } } })
local data = json.decode('{"ok": true}')
```

Use it instead of building JSON strings by hand.

---

## Permissions and the sandbox

**Trusted** modules run with the full Lua standard library and every permission. A
module is trusted when it is:

- a built-in module that is byte-identical to the copy embedded in the binary, or
- signed with your operator key (see below).

Every other module runs **sandboxed**:

- Only `assert error ipairs next pairs pcall select tonumber tostring type xpcall`,
  `coroutine math string table utf8`, `ui`, and `json` are available. There is no `os`,
  `io`, `load`, or `require`, and `string.dump` is removed.
- Code that runs for 2 seconds without a pause (an `await` such as `ctx:edit` or an HTTP
  request) is stopped with an error; `pcall` cannot catch that error. Trusted modules get
  15 seconds.
- Each sandboxed module runs in a Lua state of its own with 64 MiB of memory, so it shares
  no tables with other modules and cannot exhaust their memory.
- Limits: 20 messages in a burst, then one every 3 seconds (`reply`, `edit`, `send_file`,
  `notify`, and the like); 60 HTTP requests in a burst, then one per second; at most 1000
  database keys and 256 KiB per value.
- `ctx` methods require the permissions listed in its manifest:

| Permission | Grants |
|---|---|
| `network` | HTTP requests |
| `telegram.read` | `on_message`, `on_edit`, `on_delete`, `on_join`, `on_leave`, `on_reaction` |
| `telegram.history` | Reading and deleting history, pins, mentions |
| `telegram.media` | Downloading and uploading files |
| `telegram.send` | `ctx:send` to chats other than Saved Messages |
| `telegram.deleted` | The text of deleted messages in `on_delete` |
| `telegram.moderate` | `ban`, `mute`, `unrestrict`, `kick` |
| `telegram.presence` | `on_status` and `on_typing` |
| `module.call:<name>` | `ctx:call` to module `<name>` |
| `panel.ui` | A page and an Overview widget in the web panel |
| `secrets` | Environment variables |
| `shell` | Running programs ⚠️ |
| `modules.install` | Installing other modules ⚠️ |
| `core.admin` | Userbot settings, restart, update, backups ⚠️ |

⚠️ These permissions effectively hand over control of the computer or the account.

Grant permissions in the panel (Modules → Permissions), or edit the manifest. The panel
also lists the capabilities the source code appears to use.

A granted permission can be limited to some chats, hosts, or accounts. Without a scope it
applies everywhere:

```json
{
  "permissions": ["network", "telegram.read"],
  "scopes": {
    "network": { "hosts": ["api.openweathermap.org", "*.githubusercontent.com"] },
    "telegram.read": { "chats": [-1001234567890], "accounts": ["fly-telegram.session"] }
  }
}
```

- `hosts` (for `network`): requests to other hosts fail, also after a redirect.
  `*.example.com` covers `example.com` and its subdomains.
- `chats` (Bot API ids, as in `msg.chat_id`): `on_message` arrives only from these chats,
  and calls made outside them are refused. A call outside any chat, such as a scheduled
  one, is outside a scope that names chats.
- `accounts` (session files): the permission works only on these accounts.

When a sandboxed module calls something it may not use, the owner is asked in the panel
inbox: allow for 10 minutes, allow within the scope of the call (this chat, this host, or
this account), allow everywhere, or refuse for good. A command waits up to 60 seconds for
the answer; `on_message` and other background calls fail at once and leave the request in
the inbox. `.grant <id> [once|scope|always|deny]` answers from Telegram. `shell`,
`secrets`, `modules.install`, and `core.admin` are never granted for good from a request.

---

## Manifests and signing

A module can ship a manifest next to it, `modules/<name>.lua.manifest.json`:

```json
{
  "name": "example",
  "version": "1.0.0",
  "description": "Example module",
  "commands": ["example"],
  "permissions": ["network"],
  "trusted": false
}
```

`.install <url>` and the panel's installer generate one with no permissions.

To trust your own module completely:

```bash
fly-telegram keygen                      # once; writes keys/signing.key.enc and keys/signing.pub
fly-telegram sign modules/example.lua    # sets "trusted": true and adds a signature
```

The signature covers the source hash, `name`, `version`, and `permissions`, so any change
to the file or these fields drops the module back into the sandbox until you sign it again.

---

## Hot reload, enabling, disabling

- Saving a `.lua` file or its manifest reloads the module. If the new version fails to
  load, the error goes to the log; fix the file and save again.
- `.module off <name>` (or the switch in the panel) disables a module and keeps its file
  and data. `.module on <name>` enables it again.
- `.module reload <name>` reloads explicitly. `.module restore <name>` restores the
  embedded copy of a built-in module.
- Top-level `local` variables live until the next reload. Use `ctx:db_set` for anything
  that must survive a restart.

Handler errors appear in the chat with the module and handler name, go to the log and
the panel's error counter, and, when enabled, appear in the panel inbox.

---

## Full example

```lua
local M = {}

M.commands = { todo = "todo_cmd" }

M.help = {
    category = "messaging",
    description = "A tiny to-do list",
    commands = { todo = { args = "add <text> | done <n> | list", desc = "Manage your to-do list" } },
}

M.config = {
    { key = "max_items", type = "number", default = 20, description = "List size limit" },
}

local KEY = "todo.items"

local function items(ctx)
    local list = ctx:db_get(KEY)
    return type(list) == "table" and list or {}
end

function M.todo_cmd(ctx, args)
    local action, rest = ui.split(args)
    local list = items(ctx)

    if action == "add" and rest ~= "" then
        if #list >= ctx:cfg("max_items") then
            ctx:edit(ui.warn("List is full"))
            return
        end
        table.insert(list, rest)
        ctx:db_set(KEY, list)
        ctx:edit(ui.ok("Added", ui.mono(rest)))
    elseif action == "done" and tonumber(rest) then
        local removed = table.remove(list, tonumber(rest))
        ctx:db_set(KEY, list)
        ctx:edit(removed and ui.ok("Done", removed) or ui.err("No such item"))
    elseif action == "list" or action == "" then
        local lines = {}
        for i, item in ipairs(list) do
            table.insert(lines, ui.mono(i) .. " " .. item)
        end
        ctx:edit(ui.card("✅", "To-do", #lines > 0 and lines or { ui.italic("Empty") }))
    else
        ctx:edit(ui.usage(ctx:prefix(), "todo", { "add <text>", "done <n>", "list" }))
    end
end

return M
```

---

## Cookbook

Short, copyable answers to common tasks.

### Parse arguments

```lua
local action, rest = ui.split(args)            -- "add milk and eggs" → "add", "milk and eggs"
local n, text = args:match("^(%d+)%s+(.+)$")   -- "5 hello" → "5", "hello"
local words = ui.args(args)                    -- 'add "milk and eggs" 2' → { "add", "milk and eggs", "2" }
local count = math.tointeger(tonumber(words[3] or "")) or 1   -- tolerate "abc" or huge numbers
```

### Reply to a message or use its text

```lua
local text = args ~= "" and args or ctx:replied_text()
local replied = ctx:replied()            -- nil when the command is not a reply
if replied then ctx:edit("Replying to " .. (replied.sender_name or "someone")) end
```

### Store lists and objects

```lua
local list = ctx:db_get("mymod.list") or {}
table.insert(list, { text = "milk", at = ctx:now_ms() })
ctx:db_set("mymod.list", list)
ctx:db_set("mymod.list", nil)            -- delete
for _, key in ipairs(ctx:db_keys("mymod.")) do ... end
```

### Call an HTTP API

```lua
-- needs "network"
local res = ctx:fetch("https://api.example.com/v1/thing", { query = { id = id } })
if not res.ok then
    return ctx:edit(ui.err("Service unavailable", ui.mono(res.error)))
end
local name = ui.get(res.json, "data.name") or "unknown"

local search = ctx:fetch("https://api.example.com/v1/search", {
    json = { query = text },                                   -- POST with a JSON body
    headers = { authorization = "Bearer " .. ctx:cfg("api_key") },
})
```

Use a second service as a fallback when the first one fails:

```lua
local res = ctx:fetch(primary_url)
if not res.ok then res = ctx:fetch(backup_url) end
```

`ctx:http_json_get` and the other `http_*` methods still work. They raise on failure,
and the userbot then shows a clean error card with the reason, a hint, and the
command's usage. That is fine for simple modules.

### Keep a secret in settings

```lua
M.config = { { key = "api_key", type = "string", secret = true, description = "Your API key" } }
local key = ctx:cfg("api_key")
if not key or key == "" then
    return ctx:edit(ui.warn("No API key", "Set it with " .. ui.mono(ctx:prefix() .. "cfg mymod api_key <key>")))
end
```

### React to messages

```lua
function M.on_message(ctx, msg)          -- needs "telegram.read" when sandboxed
    if msg.from_self or msg.is_command then return end
    if msg.is_private and msg.text:lower():find("price") then
        ctx:answer("See the pinned message 📌")
    end
end
```

### Send something later

```lua
ctx:schedule(ui.parse_duration("2h"), "⏰ Stretch!", "me")   -- Saved Messages, delivered by Telegram
ctx:schedule(600, "Meeting in 10 minutes", "here")
```

### Show progress during long work

```lua
for i = 1, total do
    if i % 10 == 0 then ctx:edit(ui.wait("Working… " .. ui.bar(i / total) .. " " .. i .. "/" .. total)) end
    -- ...
end
```

### Notify yourself

```lua
ctx:notify("Backup finished")   -- appears in the panel inbox
```

### Show text in the user's language

```lua
local ru = ctx:lang() == "ru"
ctx:edit(ui.ok(ru and "Готово" or "Done"))
```

---

## Debugging and testing

**Editor support.** `fly-telegram types` writes `fly.d.lua` and `.luarc.json` into
`modules/` (Modules, **Download types** in the panel gives the same file). With the Lua
language server (the "Lua" extension of VS Code, for example) you get completion and
signatures for `ctx`, `ui`, `json`, the event tables, and the module table, and every method
notes the permission it needs. Files ending in `.d.lua` are never loaded as modules.

- **Errors in chat**: when a handler fails, the userbot edits the command message into
  an error card: the reason without the stack trace, a hint (network, permission,
  API key, or a module bug), the command's usage, and `module.lua:line`.
- **Logs**: errors from your handlers appear in the chat with the module and handler name,
  in the console, on the panel's **Logs** page, and as a bot notification if errors are
  enabled. For quick debug output, send yourself a message:
  `ctx:send_saved("debug: " .. tostring(value))`.
- **Try code live**: `.eval` runs Lua with `ctx` available, which is handy for exploring
  the API. For example, `.eval ctx:runtime_stats()` or `.eval json.encode(ctx:message())`.
- **Inspect a message**: `.id` shows chat and message IDs, and `.eval ctx:message()` shows
  the full message table your `on_message` would receive.
- **Reload**: saving the file reloads it. `.module reload <name>` does the same
  explicitly. If loading fails, the previous version is gone, so check the log and fix
  the file.
- **Test in Saved Messages** first, so nothing you are debugging reaches other people.
- **Sandbox check**: modules you install from others run sandboxed. To see how your own
  module behaves there, give it a manifest with `"trusted": false` and only the
  permissions it needs.

---

## Common errors

| Error | Cause and fix |
|---|---|
| `module 'x' needs permission 'network'` | The module is sandboxed. Grant the permission in the panel (Modules → Permissions) or in its manifest |
| `the module ran too long without a pause and was stopped` | A loop ran past the time limit without an `await`. Split the work or check the loop condition |
| `attempt to call a nil value (method 'xyz')` | The method name is misspelled, or it does not exist. Check the API tables above |
| `attempt to concatenate a nil value` | A value you joined with `..` is `nil`, often a missing setting or reply. Use `tostring(x)` or a default: `(x or "")` |
| `attempt to call a nil value (global 'os')` | `os`, `io`, and `load` are unavailable in the sandbox |
| Command does nothing | Check that `M.commands` maps the command to the right function name, that the module is enabled (`.modules`), and that no other module uses the same command |
| `on_message` never runs | Sandboxed modules need `telegram.read`, and the module must be enabled |
| `... sent more than 4 MiB` | Use an API endpoint that returns less data, or `ctx:download_url` for files |
| `... answered HTTP 403 Forbidden` / `429 Too Many Requests` | The service refused or rate-limited the request. Check the API key, slow down, or add a fallback service |
| `... did not respond within 25 s` | The service is slow or down. Pass a larger `timeout` to `ctx:fetch`, or add a fallback |
| `attempt to index a nil value (field '...')` | A JSON field is missing. Read nested data with `ui.get(data, "a.b.1")` |
| `bad argument #1 to 'concat'` | `table.concat` got something that is not a list. Check `type(x) == "table"` first |
| `number has no integer representation` | `math.random` or `string.rep` got a float. Use `math.tointeger(tonumber(x))` |

---

## Publishing to the marketplace

`.market` reads a JSON catalog from any URL (set it with `.market source <url>`):

```json
{
  "modules": [
    {
      "name": "todo",
      "description": "A tiny to-do list",
      "url": "https://raw.githubusercontent.com/you/fly-modules/main/todo.lua"
    }
  ]
}
```

To share a module:

1. Put the `.lua` file somewhere with a stable raw URL, such as a GitHub repository.
2. Add an entry to a catalog file, and share the catalog URL.
3. Users run `.market install todo`, or paste the module URL into the panel's
   **Install module** box.

Installed modules start sandboxed with no permissions. In your module's description, list
the permissions it needs and why, so users know what to grant.

---

## Example modules

Ready-to-copy modules live in [`examples/modules/`](examples/modules). Copy one into your
`modules/` folder to try it:

| File | Shows |
|---|---|
| `hello.lua` | Commands, help, settings, `ui` |
| `todo.lua` | Storing a table, subcommands, a configurable limit |
| `keyword_alert.lua` | `on_message` events and bot notifications |
| `crypto_price.lua` | HTTP and JSON, `pcall` error handling, select-type settings |

These examples are checked by the test suite, so they keep working as the API evolves.
