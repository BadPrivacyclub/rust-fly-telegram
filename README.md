# ✈️ fly-telegram

![fly-telegram banner](banner.png)

[![CI](https://github.com/BadPrivacyclub/rust-fly-telegram/actions/workflows/ci.yml/badge.svg)](https://github.com/BadPrivacyclub/rust-fly-telegram/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/BadPrivacyclub/rust-fly-telegram)](https://github.com/BadPrivacyclub/rust-fly-telegram/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A fast Telegram userbot written in Rust, with hot-reloaded Lua modules and a local web
panel. One executable, no runtime dependencies.

- **28 built-in modules**: notes, reminders, keyword auto-replies, AI (OpenAI, Anthropic,
  Gemini), group moderation, PM guard, anti-delete, weather, currency, QR codes, a calculator,
  backups, and more. Each module documents itself in `.help`.
- **Account tools**: smart cleanup (contacts, groups, channels, chats, with a preview and an
  export first), read all, archive, mute, profile, across one or several accounts.
- **Automations**: scheduled messages, away replies, forwarding, auto-delete, a clock in
  your name or bio, bio rotation, always-online.
- **Web panel** at `http://127.0.0.1:8080`: a first-run setup wizard, an activity overview,
  accounts with bulk actions, an automation editor, background tasks, module management
  with settings forms, live logs, the deleted-message archive, backups, and settings.
  It offers 12 color themes and visual effects, has a Ctrl+K command palette, and works
  in English and Russian.
- **Inbox**: notifications in the panel: module errors, startup, finished tasks, deleted
  messages, and new private messages with **Allow** and **Block** buttons. A copy can go
  to a private channel of your account, so it reaches your phone.
- **Module platform**: every third-party module runs in a Lua sandbox of its own with time,
  memory, and rate limits. A module that needs a permission asks in the inbox, and a
  permission can be limited to chats, hosts, or accounts. Modules react to new, edited, and
  deleted messages, joins, reactions, polls, and presence, read history, send polls and
  files, moderate groups, call each other, run on a schedule or a timer, and show their
  CPU time, memory, and errors in the panel. `fly-telegram types` gives editors completion
  for the whole API.
- **Encrypted backups in Telegram**: on a schedule, encrypted with a password of their own,
  kept in a private channel of your account, and restored from the panel.
- **Download and run**: unpack the archive and double-click; the setup wizard opens in
  your browser. One-line installers, a background service with one command, and
  self-update from GitHub Releases.
- **Safe by default**: the panel only accepts local connections and requires a login.
  Third-party modules get nothing until you grant it, and reach public servers only. A
  master password encrypts your data on disk.

---

## Quick start

### 1. Install

Pick one of three ways. All of them keep your data in a folder of your choice.

#### From a release (recommended)

Every [release](https://github.com/BadPrivacyclub/rust-fly-telegram/releases/latest) has
ready builds, one archive per system, and `sha256sums.txt` to check them:

| System | Archive |
|---|---|
| Windows x64 | `fly-telegram-x86_64-pc-windows-msvc.zip` |
| Linux x64 | `fly-telegram-x86_64-unknown-linux-gnu.tar.gz` |
| Linux ARM64 | `fly-telegram-aarch64-unknown-linux-gnu.tar.gz` |
| macOS, Apple Silicon | `fly-telegram-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `fly-telegram-x86_64-apple-darwin.tar.gz` |

Each archive holds `fly-telegram`, `music-worker`, `README.md`, `LICENSE`, and
`START-HERE.txt`. The bare `fly-telegram` binary is attached next to the archive too.

**Linux / macOS**

```bash
target=x86_64-unknown-linux-gnu      # pick yours from the table
base=https://github.com/BadPrivacyclub/rust-fly-telegram/releases/latest/download
curl -fLO "$base/fly-telegram-$target.tar.gz"
curl -fLO "$base/sha256sums.txt"
grep " fly-telegram-$target.tar.gz$" sha256sums.txt | sha256sum -c -   # macOS: shasum -a 256 -c -
tar -xzf "fly-telegram-$target.tar.gz"
cd "fly-telegram-$target" && ./fly-telegram
```

On macOS the binaries are not notarized, so remove the quarantine flag once:
`xattr -d com.apple.quarantine fly-telegram music-worker`.

**Windows** (PowerShell)

```powershell
$base = "https://github.com/BadPrivacyclub/rust-fly-telegram/releases/latest/download"
Invoke-WebRequest "$base/fly-telegram-x86_64-pc-windows-msvc.zip" -OutFile fly-telegram.zip
Invoke-WebRequest "$base/sha256sums.txt" -OutFile sha256sums.txt
(Get-FileHash fly-telegram.zip -Algorithm SHA256).Hash   # compare with sha256sums.txt
Expand-Archive fly-telegram.zip -DestinationPath fly-telegram
.\fly-telegram\fly-telegram.exe
```

Or download the archive in the browser, unpack it anywhere, and double-click
`fly-telegram.exe`. Windows SmartScreen may ask once; choose **More info, Run anyway**.

#### With the installer

The installer does the same for you: it downloads the release for your platform, checks
it against `sha256sums.txt`, and builds from source when no release fits.

**Linux / macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/BadPrivacyclub/rust-fly-telegram/main/install.sh | bash
```

**Windows** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/BadPrivacyclub/rust-fly-telegram/main/install.ps1 | iex
```

Add `--service` (Linux/macOS) or `-Service` (Windows) to start fly-telegram in the
background right away.

#### From source

See [Building from source](#building-from-source). It needs Rust and a C compiler.

Updating works the same for all three: `.update` in Telegram, or Settings, Network and
updates in the panel.

### 2. Run and open the wizard

```bash
fly-telegram --data-dir ~/fly-telegram
```

Open **http://127.0.0.1:8080**. The wizard asks for:

1. A **panel password**, to protect the web panel.
2. Your **Telegram API keys** from [my.telegram.org/apps](https://my.telegram.org/apps).
3. Your **phone number**, the login code, and your 2FA password if you use one.

After you sign in, the panel opens automatically.

### 3. Try it

Send `.help` in any Telegram chat (Saved Messages works well).

---

## Commands

All commands use your prefix (`.` by default; change it with `.prefix`). They respond
only to your own messages, and to [sudo users](#sudo-users) for safe commands. Run
`.help <module>` or `.help <command>` for details.

| Area | Commands |
|---|---|
| Core | `.help`, `.ping`, `.stats`, `.restart`, `.update`, `.eval`, `.term` |
| Settings | `.prefix`, `.lang`, `.modules`, `.module`, `.cfg`, `.sudo`, `.panel`, `.emoji` |
| Account | `.acc`, `.cleanup`, `.readall`, `.archive`, `.muteall`, `.export`, `.jobs`, `.profile` |
| Automation rules | `.auto`, `.away` |
| Backups | `.backup`, `.restore` |
| Messaging | `.note`, `.notes`, `.alias` |
| Automation | `.remind`, `.later`, `.filter`, `.unfilter`, `.filters`, `.afk`, `.autoread`, `.antidelete`, `.gifts`, `.taskbot` |
| Security | `.pmguard`, `.approve`, `.block` |
| Groups | `.welcome`, `.purge`, `.pin`, `.unpin`, `.tagall`, `.cleanjoins`, `.captcha` |
| Info | `.info`, `.ip`, `.domain`, `.rdap`, `.del`, `.sd`, `.ytdl` |
| Utilities | `.weather`, `.cur`, `.qr`, `.calc`, `.paste`, `.time`, `.pass`, `.short`, `.b64`, `.hash`, `.uuid`, `.id` |
| Files | `.dl`, `.sendfile`, `.urlupload`, `.rename` |
| AI | `.ai`, `.ask`, `.summarize`, `.translate`, `.transcribe` |
| Modules | `.install`, `.market` |
| Music | `.play`, `.vplay`, `.queue`, `.skip`, `.seek`, `.loop`, `.shuffle`, `.stop`, `.toptracks` |
| Fun | `.type`, `.scroll`, `.magic`, `.heart`, `.coin`, `.dice`, `.random`, `.countdown` |

A few examples:

```text
.remind 2h30m call the bank      → reminder in Saved Messages, even if the bot is offline
.later 18:45 Dinner is ready!     → this chat receives the message at 18:45
.filter price | See the pinned message
.cfg ai openai_api_key sk-...     → module settings, also editable in the panel
.cur 100 usd eur   ·   .calc 2*(3+4)^2   ·   .weather Berlin
.module off animate                → disable a module without deleting it
.cleanup groups channels inactive=90   → preview leaving inactive groups and channels
.away 23:00-08:00 Sleeping 🌙        → night-time auto-reply
.auto clock name Alex {clock} {time} → live clock in your name
```

### Chat export

Panel, Export. Two methods:

- **Official**: Telegram's takeout API, the same one Telegram Desktop uses. It writes
  `result.json` in the Telegram Desktop format and plain HTML pages. Telegram may ask you
  to confirm the export in an official app and can hold it for up to 24 hours.
- **Extended**: starts right away. Rich HTML with chat profiles, statistics (activity by
  hour and weekday, top senders, reply times, read state), a media gallery, search and
  filters; JSON; and, for a single chat, a PDF stamped with the request and completion
  times. Messages from the anti-delete archive are added and marked as deleted.

Export rules decide what goes in: photos, videos, video messages, voice, audio, GIFs,
stickers, and files (each can be left out and replaced by a placeholder), file and total
size limits, chat types, date range, messages with chosen words, service messages,
forwards, links. Defaults apply to every account, and any account can override them.
An `export_watch` automation checks chosen chats every N hours and exports them when a
message was added, edited, or deleted.

### Session recovery

Panel, Session recovery. Create a key vault with its own password, then turn access keys
on for every account or for chosen ones. fly-telegram registers a passkey with Telegram
(it appears under Privacy and Security, Passkeys) and keeps its private key in the vault.
Telegram does not let a session younger than 24 hours add a passkey, so for a new account
the key is created automatically after that. When a session is lost, restore it from the
panel with the vault password; if the account has two-step verification, Telegram asks for
that password, which is never stored. "Delete forever" removes the session files, the
access key, the account's deleted-message archive, and its export rules. The panel records
the provider of each key as `Fly-Telegram v.<version>`.

### Device profiles

Panel, Settings → Device profiles. A device profile is what an account reports to Telegram
under Active sessions: the system, the device, and the app with its version. Without the
generator, new accounts report `Linux`, `VPS` and `Fly Telegram v.<version>`. With the
generator on, every new account gets a realistic desktop profile that no other account uses
(Windows, macOS or Linux, with a matching device and Telegram Desktop, Telegram macOS or
Unigram). You can keep a list of your own profiles, which the generator takes first unless you
turn that off, pick a profile when adding an account, and change the profile of any account
(Accounts → Device). A change applies on the next connection, so the panel offers a restart.
Telegram puts the name of the app registered for your `api_id` in front of the version.

### Premium emoji

Replies can use premium emoji instead of regular ones: `.emoji pack t.me/addemoji/<name>`
matches the icons to a pack, `.emoji set ok <id>` sets one icon, and `.emoji id` (as a reply)
shows the ids in a message. Accounts without Telegram Premium keep regular emoji. Modules
can send any premium emoji with `ui.emoji(id, fallback)`.

### Personas

`.persona <anime|tiktok|osint|anon|music|art|random>` (also in Russian: `аниме`, `тиктокер`,
`осинтер`, `аноним`, `музыкант`, `художник`) gives the account a generated persona: a fitting
name, bio, free username and a picture from the internet (nekos.best, Openverse, DiceBear,
RoboHash). The picture becomes the **public photo**, and "Who can see my profile photo" is set
to Nobody, so your own photos stay in the profile, hidden, and nothing is deleted.

`.unpersona` puts everything back: name, bio, username, the previous public photo, and the
photo privacy rule with every exception it had. While a persona is active, the old username is
parked on a private channel of the account so nobody can take it; on restore the channel goes
private again and is reused next time. If the account already owns the maximum number of public
channels, the command warns first and continues only with `.persona <name> !`. `.persona`
alone lists personas and shows the active one. The panel offers the same under Accounts → Persona.

### Session guard

Settings, Session guard. fly-telegram checks the Active sessions of every account once a
minute. Telegram keeps one record per session; when a record keeps its identity but suddenly
reports another operating system **and** another device, its key is used by someone else.
The guard ends that session, and warns in the panel inbox and in Saved Messages of the
account. A system update or a new location alone does not count: a proxy can borrow any
location.

If Telegram refuses to end it (a session of the userbot younger than 24 hours may not end
others), every connected account gets a message in Saved Messages that names the account and
the session to end by hand: "the session A became B". The inbox offers an **End the session**
button to try again later. New sessions and a change of only the system or only the device
are reported without ending anything, and a change of the session of the userbot itself is
reported to every account. Every incident is kept in a log in the same card.

### Anti-stalk

Panel, Anti-stalk. Pick the accounts to scan, and fly-telegram reads the members of their
groups and finds people who keep turning up next to you. Each person gets a score from 0 to
100 with the reasons behind it:

- **shared groups**, weighted by size: three shared chats of 30 people count far more than
  ten public groups of 50 000;
- **joined after you**: the person joined a group within hours of your account, again and
  again;
- **sees several of your accounts**, so they could tell the accounts belong together;
- a missing username and photo, a bot, or earlier names.

The tab shows the suspects, the joins that followed yours, links between your accounts
(groups that contain two of them, and people who see both), and every group with how many
suspects it holds. A person's card lists the shared groups with both join dates and earlier
names, with buttons to watch, whitelist, block from every account that sees them, or ban from
the groups where you are an admin. New suspects and watched people joining your groups arrive
in the inbox. Scans run every 24 hours by default, groups whose admins hid the members and
groups above the size limit are skipped, and the results export to CSV.

The index holds ids, names, and join dates, never messages, and is stored encrypted with the
storage key in `data/antistalk.bin`.

### Anti-delete in a private channel

`.antidelete channel on` keeps deleted messages in a private channel of the account instead
of saving every incoming file to disk. New media (and text, with `.antidelete text on`) is
forwarded to the channel with its original author while it still exists; when a message is
deleted, a card with the sender, chat, chat type, IDs and times is posted as a reply, tagged
with hashtags such as `#deleted #photo #user123 #chat100123 #d20261016`. Copies of messages
that were not deleted are removed again. Chats that forbid forwarding fall back to a temporary
local file that is uploaded on deletion. The panel's Deleted messages page shows these
messages, their pictures and a link to the card.

### Account cleanup

Cleanup always happens in two steps, so nothing is deleted by accident:

1. `.cleanup <what> [filters]` (or Accounts → Smart cleanup in the panel) shows exactly
   what would be removed.
2. `.cleanup run <code>` (or typing the confirmation word in the panel) starts it. A JSON
   export of everything being removed is saved to `backups/exports/` first.

What to clean: `contacts`, `groups`, `channels`, `chats`, `bots`, or `all`. Filters:
`inactive=<days>`, `keep=@user,123`, `archived` (archive only), `revoke` (delete chats
for both sides), `admins` and `pinned` (include chats that are kept by default). Groups
and channels you own are never touched. Requests are paced to avoid Telegram limits,
and the task can be cancelled from `.jobs` or the panel.

### Module settings

Modules declare their settings, so you never edit JSON by hand:

- **Telegram**: `.cfg` lists configurable modules, `.cfg ai` shows a module's settings,
  `.cfg ai provider anthropic` changes one, and `.cfg ai provider reset` restores the default.
- **Panel**: Modules → Configure opens a form generated from the same schema. Secret
  values are write-only.

### Sudo users

`.sudo add` (as a reply, or followed by a user ID) lets a trusted friend run commands
for you. Some commands stay owner-only: those that execute code, touch files, install
modules, change settings, reveal your notes and snippets, or use your AI API keys.

---

## Web panel

The panel listens on `127.0.0.1:8080` and accepts only requests addressed to `localhost`,
`127.0.0.1`, or `[::1]`. You sign in with:

- your **panel password**, or
- a **one-time link**: one is printed in the console at startup, and `.panel` in
  Telegram sends a fresh one to Saved Messages.

A session ends after 12 hours without use or after 7 days. Settings lists the signed-in browsers
and can end them. See [docs/RELEASE-SIGNING.md](docs/RELEASE-SIGNING.md) for signing releases.

| Page | What you can do |
|---|---|
| Inbox | Notifications, with buttons for questions such as allowing a new private chat |
| Overview | Uptime, commands, memory, a 60-minute activity chart, top commands, accounts, a getting-started checklist |
| Accounts | Select one or several accounts, live chat counts, bulk actions, the smart cleanup wizard, profile editing |
| Automations | Visual editor for all rule types, per-account targeting, enable/disable |
| Tasks | Background tasks with progress, logs, and cancel |
| Modules | Enable or disable, configure, grant permissions to sandboxed modules, view source, reload, delete, install from a URL |
| Logs | Live log stream with a level filter |
| Anti-stalk | People who keep turning up in your groups, accounts that can be tied together, scans, watchlist, block and ban |
| Anti-delete | Deleted messages with filters by account, chat, and type, six sorts, type icons, how long each message lived, selection, and deletion from the archive |
| Backups | Download a backup, or restore one and restart; encrypted backups on a schedule in a private Telegram channel, with restore |
| Settings | Prefixes, language, sudo users, handlers, notifications, panel and master passwords, proxy, updates, restart |

To add another Telegram account, go to Accounts → **Add account**. Press **Ctrl+K**
anywhere for the command palette, and use the 🎨 button for themes, accent color, and
effects.

---

## Running in the background

```bash
fly-telegram --data-dir ~/fly-telegram service install     # systemd (Linux), launchd (macOS), Task Scheduler (Windows)
fly-telegram --data-dir ~/fly-telegram service uninstall
fly-telegram --data-dir ~/fly-telegram service print       # show the definition without installing
```

A background service cannot prompt for input. If you use a master password, put
`FLY_MASTER_PASSWORD=...` in `fly-telegram.env` inside the data directory. The installer
creates this file with private permissions.

`.restart` and the panel's Restart button restart the process in place, so they work
with or without a supervisor.

## Updating

- **Prebuilt binary**: `.update` shows what's new, and `.update now` downloads the new
  release, swaps the executable, and restarts. The panel offers the same under
  Settings → Network and updates.
- **Source checkout**: `.update` runs `git pull`. If Rust code changed, it rebuilds and
  restarts.

Built-in modules update with the binary. Modules you edited are left alone, and
`.module restore <name>` brings back the original.

## Troubleshooting

```bash
fly-telegram --data-dir ~/fly-telegram doctor
```

`doctor` checks that the data directory is writable and the port is free, that Telegram
is reachable (a proxy is needed where Telegram is blocked), and that optional tools
(`git`, `yt-dlp`, `ffmpeg`) are installed.

---

## Configuration

Most settings live in the database and you change them from Telegram or the panel.
Process-level options come from, highest priority first:

1. **CLI flags**
2. **Environment variables**
3. **`config.toml`** in the data directory (`fly-telegram init` writes a commented one)

| Flag | Env | Default | Meaning |
|---|---|---|---|
| `--data-dir <path>` | `FLY_DATA_DIR` | next to the executable, or `~/fly-telegram` | All data: database, sessions, modules, backups |
| `--no-browser` | | | Do not open the browser for the setup wizard |
| `--host <addr>` | `FLY_WEB_HOST` | `127.0.0.1` | Panel bind address |
| `--port <n>` | `FLY_WEB_PORT` | `8080` | Panel port |
| `--no-panel` | | | Do not start the web panel |
| `--no-web` | | | Sign in from the terminal instead of the browser wizard |
| `--config <path>` | | `config.toml` | Alternative config file |
| | `FLY_LOG` / `RUST_LOG` | `info` | Log level, e.g. `debug` or `fly_telegram=debug` |
| | `FLY_MASTER_PASSWORD` | | Unlock or enable encryption at rest |

| Command | |
|---|---|
| `fly-telegram doctor` | Environment check |
| `fly-telegram init` | Write a default `config.toml` |
| `fly-telegram service install\|uninstall\|print` | Background service |
| `fly-telegram keygen` / `sign <module.lua>` | Module signing (see below) |
| `fly-telegram types` | Lua type definitions for module authors in `modules/` |
| `fly-telegram --version` / `--help` | |

### Data directory layout

```text
config.toml            process settings (optional)
fly-telegram.env       secrets for the background service (optional)
database.json(.enc)    settings and module data
fly-telegram.session   default Telegram session (.enc when sealed)
sessions/              additional accounts
modules/               Lua modules (built-in ones are installed automatically)
data/                  downloads, anti-delete archive and media, persona backups
backups/               backups and pre-restore copies
keys/                  module signing keys
```

---

## Security

- **Panel**: it accepts loopback host names only, which also blocks DNS-rebinding
  attacks. State-changing requests need a custom header, so other websites cannot forge
  them. Sessions use `HttpOnly`, `SameSite=Strict` cookies. Password attempts are
  rate-limited and passwords are stored as Argon2 hashes.
- **Modules**: built-in modules that are byte-identical to the copies embedded in the
  binary are trusted. Any other module runs in a Lua sandbox of its own (64 MiB) with no
  `os`, `io`, or `load`, keeps its data in its own key space, and cannot read credentials,
  panel settings, or other modules' data and settings. It is stopped after 2 seconds of
  work without a pause, is rate limited, reaches public servers only, and cannot take over
  a built-in command. Its capabilities (`network`, `telegram.read`, `telegram.history`,
  `telegram.media`, `secrets`, `shell`, `modules.install`, `core.admin`) are granted in
  the panel or in its manifest, and the panel shows how often each one was used.
- **Module signing**: to give one of your own modules full trust, run
  `fly-telegram keygen` once, then `fly-telegram sign modules/my.lua`. The signature
  covers the source, name, version, and permissions.
- **Encryption at rest**: set a master password under Settings → Security. It encrypts
  the database, the default session (on shutdown), and the anti-delete archive with
  Argon2id and XChaCha20-Poly1305.
- **Backups** never include Telegram sessions or `fly-telegram.env`. A backup of an
  unencrypted database contains your API hash, and the panel warns about
  this.
- **Encrypted backups in Telegram** (Backups page): the archive is encrypted with its own
  backup password (Argon2id and XChaCha20-Poly1305), posted to a private channel of the first
  account, downloaded again and opened to check it, and only the newest copies are kept.
  Because the whole file is encrypted, it also carries the storage key of sealed settings.

Never share your `*.session` files: anyone who has one can use your account.

---

## Writing modules

```lua
local M = {}

M.commands = { hello = "hello_cmd" }

M.help = {
    category = "fun",
    description = "Says hello",
    commands = { hello = { args = "[name]", desc = "Greet someone" } },
}

M.config = {
    { key = "greeting", type = "string", default = "Hello", description = "Greeting word" },
}

function M.hello_cmd(ctx, args)
    local name = args ~= "" and args or "world"
    ctx:edit(ui.ok(ctx:cfg("greeting") .. ", " .. name .. "!"))
end

return M
```

Save it as `modules/hello.lua`. It loads immediately, shows up in `.help` and the panel,
and has a settings form. The full API, including events, the `ui` and `json` helpers,
permissions, and scheduling, is in **[moduleBuild.md](moduleBuild.md)**.

---

## Building from source

Requirements: stable [Rust](https://rustup.rs), a C compiler (Lua 5.4 and SQLite are
compiled in), and Git.

```bash
git clone https://github.com/BadPrivacyclub/rust-fly-telegram.git
cd rust-fly-telegram
cargo build --release        # or ./compile.sh / compile.bat
./target/release/fly-telegram
```

For a build tuned to the processor of this computer (it may not start on other ones):

```bash
RUSTFLAGS="-C target-cpu=native" cargo build --profile dist
./target/dist/fly-telegram
```

Run the checks that CI runs:

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

To publish a release, push a `v*` tag. GitHub Actions then builds binaries for
Linux (x86_64, arm64), Windows (x86_64), and macOS (Intel, Apple Silicon) and publishes
them with checksums.

## Project structure

| Path | Contents |
|---|---|
| `src/main.rs` | Entry point and CLI |
| `src/settings.rs` | `config.toml`, environment variables, CLI flags |
| `src/app.rs` | Shared services |
| `src/client/` | Telegram connections, update loop, built-in handlers |
| `src/loader/` | Lua runtime, `ctx` API, `ui` library, manifests, help and settings schema |
| `src/web/` | Web panel, setup wizard, API, authentication |
| `src/bundled.rs`, `build.rs` | Built-in modules embedded in the binary |
| `src/backup.rs`, `src/updater.rs`, `src/restart.rs` | Backups, self-update, in-place restart |
| `src/doctor.rs`, `src/service.rs` | `doctor` and `service` commands |
| `modules/` | Built-in Lua modules |
| `install.sh`, `install.ps1`, `START-HERE.txt` | Installation |

See [CHANGELOG.md](CHANGELOG.md) for what changed in each release.

## License

[MIT](LICENSE)
