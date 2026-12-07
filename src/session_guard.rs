//! Session guard: watches the Active sessions of every account and stops sessions that were
//! taken over.
//!
//! Telegram keeps one record per authorization, identified by its hash. A record that keeps its
//! hash but now reports another operating system and another device is no longer the client
//! that signed in: its key is used from somewhere else. The guard ends such a session, tells the
//! panel inbox and Saved Messages of the account, and when Telegram refuses (the session of the
//! userbot is younger than 24 hours) asks every connected account to end it by hand. A change of
//! location alone is never enough, since a proxy can borrow any location. The session of the
//! userbot itself is compared with how it looked after connecting, and a change there is
//! reported to every account, since ending it would end the userbot too.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use grammers_client::tl;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tracing::warn;

use crate::account_tools::AccountHandle;
use crate::app::Services;
use crate::database::Database;
use crate::notify::{escape_html, Action, Topic};

const SETTINGS_KEY: &str = "sessionguard.settings";
const SEEN_PREFIX: &str = "sessionguard.seen.";
const INCIDENTS_KEY: &str = "sessionguard.incidents";
const INCIDENT_LIMIT: usize = 200;
const TICK: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    /// End a taken-over session on its own.
    pub auto_terminate: bool,
    /// Seconds between two checks of one account.
    pub interval_seconds: u64,
    /// Tell the inbox about sessions that just signed in.
    pub notify_new: bool,
    /// Compare the session of the userbot with how it looked after connecting.
    pub check_own: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_terminate: true,
            interval_seconds: 60,
            notify_new: true,
            check_own: true,
        }
    }
}

impl Settings {
    fn clamped(mut self) -> Self {
        self.interval_seconds = self.interval_seconds.clamp(30, 3600);
        self
    }
}

pub async fn settings(db: &Database) -> Settings {
    serde_json::from_value::<Settings>(db.get(SETTINGS_KEY).await)
        .unwrap_or_default()
        .clamped()
}

pub async fn save_settings(db: &Database, settings: Settings) -> Result<Settings> {
    let settings = settings.clamped();
    db.set(SETTINGS_KEY, serde_json::to_value(&settings)?)
        .await?;
    Ok(settings)
}

/// One session as the guard remembers it.
/// Session hashes as text: they do not fit a JavaScript number. Numbers are read too.
mod hash_text {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(hash: &i64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hash.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Text(String),
            Number(i64),
        }
        match Either::deserialize(deserializer)? {
            Either::Text(text) => text.parse().map_err(serde::de::Error::custom),
            Either::Number(number) => Ok(number),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    #[serde(with = "hash_text")]
    pub hash: i64,
    pub device: String,
    pub platform: String,
    pub system: String,
    pub app: String,
    pub app_version: String,
    pub ip: String,
    pub country: String,
    pub region: String,
    pub created: i32,
    pub active: i32,
    #[serde(default)]
    pub current: bool,
}

impl Snapshot {
    fn from_raw(raw: tl::types::Authorization) -> Self {
        Self {
            hash: raw.hash,
            device: raw.device_model,
            platform: raw.platform,
            system: raw.system_version,
            app: raw.app_name,
            app_version: raw.app_version,
            ip: raw.ip,
            country: raw.country,
            region: raw.region,
            created: raw.date_created,
            active: raw.date_active,
            current: raw.current,
        }
    }

    /// One line for messages: device, system, app, and where from.
    pub fn describe(&self) -> String {
        let system = format!("{} {}", self.platform, self.system)
            .trim()
            .to_string();
        let app = format!("{} {}", self.app, self.app_version)
            .trim()
            .to_string();
        let place = [self.region.as_str(), self.country.as_str()]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let mut parts = vec![self.device.clone(), system, app];
        if !self.ip.is_empty() {
            parts.push(if place.is_empty() {
                self.ip.clone()
            } else {
                format!("{} ({place})", self.ip)
            });
        }
        parts
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The operating system family, so a system update is not a change of system.
pub fn os_family(platform: &str, system: &str) -> String {
    let text = format!("{platform} {system}").to_lowercase();
    for (needle, family) in [
        ("android", "android"),
        ("iphone", "ios"),
        ("ipad", "ios"),
        ("ios", "ios"),
        ("macos", "macos"),
        ("mac os", "macos"),
        ("darwin", "macos"),
        ("windows", "windows"),
        ("linux", "linux"),
        ("ubuntu", "linux"),
        ("debian", "linux"),
        ("web", "web"),
        ("browser", "web"),
    ] {
        if text.contains(needle) {
            return family.to_string();
        }
    }
    text.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn device_key(device: &str) -> String {
    device
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The system and the device changed together: taken over.
    Hijack,
    /// Only one of them changed.
    Suspicious,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub verdict: Verdict,
    pub os: bool,
    pub device: bool,
    pub location: bool,
}

/// How a session changed, or `None` when nothing that matters did.
pub fn compare(old: &Snapshot, new: &Snapshot) -> Option<Change> {
    let changed = |a: &str, b: &str| !a.is_empty() && !b.is_empty() && a != b;
    let os = changed(
        &os_family(&old.platform, &old.system),
        &os_family(&new.platform, &new.system),
    );
    let device = changed(&device_key(&old.device), &device_key(&new.device));
    let location = changed(&old.country, &new.country);
    let verdict = match (os, device) {
        (true, true) => Verdict::Hijack,
        (true, false) | (false, true) => Verdict::Suspicious,
        (false, false) => return None,
    };
    Some(Change {
        verdict,
        os,
        device,
        location,
    })
}

/// What a check of one account found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    Changed(Box<SessionChange>),
    New(Box<Snapshot>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionChange {
    pub old: Snapshot,
    pub new: Snapshot,
    pub change: Change,
}

/// Compares the other sessions of an account with what the guard saw last time. Without an
/// earlier look nothing is reported: the first check only learns the sessions.
pub fn assess(seen: &BTreeMap<i64, Snapshot>, now: &[Snapshot]) -> Vec<Finding> {
    if seen.is_empty() {
        return Vec::new();
    }
    let mut findings = Vec::new();
    for session in now.iter().filter(|s| !s.current) {
        match seen.get(&session.hash) {
            Some(old) => {
                if let Some(change) = compare(old, session) {
                    findings.push(Finding::Changed(Box::new(SessionChange {
                        old: old.clone(),
                        new: session.clone(),
                        change,
                    })));
                }
            }
            None => findings.push(Finding::New(Box::new(session.clone()))),
        }
    }
    findings
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Incident {
    pub at: i64,
    pub account: String,
    pub session_file: String,
    pub kind: String,
    pub old: Option<Snapshot>,
    pub new: Snapshot,
    pub change: Option<Change>,
    /// `terminated`, `failed`, or `reported`.
    pub outcome: String,
    #[serde(default)]
    pub error: Option<String>,
}

pub async fn incidents(db: &Database) -> Vec<Incident> {
    serde_json::from_value(db.get(INCIDENTS_KEY).await).unwrap_or_default()
}

async fn record(db: &Database, incident: Incident) {
    let mut list = incidents(db).await;
    list.insert(0, incident);
    list.truncate(INCIDENT_LIMIT);
    if let Err(error) = db.set(INCIDENTS_KEY, json!(list)).await {
        warn!("could not store a session guard incident: {error}");
    }
}

pub async fn clear_incidents(db: &Database) -> Result<()> {
    db.remove(INCIDENTS_KEY).await
}

#[derive(Default)]
pub struct SessionGuard {
    /// The session of the userbot right after connecting, by session file.
    own: Mutex<HashMap<String, Snapshot>>,
    last_check: Mutex<HashMap<String, Instant>>,
    checked_at: std::sync::Mutex<HashMap<String, i64>>,
}

impl SessionGuard {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Unix time of the last check, by session file.
    pub fn checked_at(&self) -> HashMap<String, i64> {
        self.checked_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn seen_key(session_file: &str) -> String {
    format!("{SEEN_PREFIX}{session_file}")
}

async fn load_seen(db: &Database, session_file: &str) -> BTreeMap<i64, Snapshot> {
    serde_json::from_value::<Vec<Snapshot>>(db.get(&seen_key(session_file)).await)
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.hash, s))
        .collect()
}

async fn sessions(handle: &AccountHandle) -> Result<Vec<Snapshot>> {
    let tl::enums::account::Authorizations::Authorizations(list) = handle
        .client
        .invoke(&tl::functions::account::GetAuthorizations {})
        .await?;
    Ok(list
        .authorizations
        .into_iter()
        .map(|item| {
            let tl::enums::Authorization::Authorization(raw) = item;
            Snapshot::from_raw(raw)
        })
        .collect())
}

fn ru(lang: crate::i18n::Lang) -> bool {
    lang == crate::i18n::Lang::Ru
}

fn changes_text(change: &Change, ru: bool) -> String {
    let mut parts = Vec::new();
    if change.os {
        parts.push(if ru { "система" } else { "system" });
    }
    if change.device {
        parts.push(if ru { "устройство" } else { "device" });
    }
    if change.location {
        parts.push(if ru { "страна" } else { "country" });
    }
    parts.join(", ")
}

/// Sends plain text to Saved Messages of an account.
async fn tell_saved(services: &Services, handle: &AccountHandle, text: &str) {
    for part in crate::telegram::split_text(text) {
        services.runtime.wait_for_telegram_send().await;
        let message = grammers_client::message::InputMessage::new().text(part);
        if let Err(error) = handle
            .client
            .send_message(crate::telegram::saved_messages(), message)
            .await
        {
            warn!("could not warn {} in Saved Messages: {error}", handle.name);
            return;
        }
    }
}

async fn tell_everyone(services: &Services, text: &str) {
    for handle in services.accounts.list().await {
        tell_saved(services, &handle, text).await;
    }
}

fn kill_action(handle: &AccountHandle, hash: i64, ru: bool) -> Action {
    Action::new(
        format!("guard.kill:{}:{hash}", handle.user_id),
        if ru {
            "Завершить сеанс"
        } else {
            "End the session"
        },
    )
    .danger()
}

/// Checks one account now and acts on what it finds.
pub async fn check(services: &Arc<Services>, handle: &AccountHandle) -> Result<()> {
    let db = &services.db;
    let settings = settings(db).await;
    let lang = crate::core_settings::language(db).await;
    let ru = ru(lang);
    let now = sessions(handle).await?;
    let guard = &services.session_guard;
    guard
        .checked_at
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle.session_file.clone(), chrono::Utc::now().timestamp());

    if settings.check_own {
        if let Some(current) = now.iter().find(|s| s.current) {
            let mut own = guard.own.lock().await;
            match own.get(&handle.session_file) {
                None => {
                    own.insert(handle.session_file.clone(), current.clone());
                }
                Some(before) => {
                    if let Some(change) = compare(before, current) {
                        if change.verdict == Verdict::Hijack {
                            let before = before.clone();
                            own.insert(handle.session_file.clone(), current.clone());
                            drop(own);
                            report_own(services, handle, &before, current, &change, ru).await;
                        }
                    }
                }
            }
        }
    }

    let seen = load_seen(db, &handle.session_file).await;
    let mut ended = Vec::new();
    for finding in assess(&seen, &now) {
        match finding {
            Finding::New(session) => {
                if settings.notify_new {
                    let text = if ru {
                        format!(
                            "<b>Новый сеанс</b> на аккаунте {}\n{}",
                            escape_html(&handle.name),
                            escape_html(&session.describe())
                        )
                    } else {
                        format!(
                            "<b>New session</b> on {}\n{}",
                            escape_html(&handle.name),
                            escape_html(&session.describe())
                        )
                    };
                    services
                        .notifier
                        .send_with_actions(
                            Topic::SessionGuard,
                            &text,
                            vec![kill_action(handle, session.hash, ru)],
                        )
                        .await;
                }
            }
            Finding::Changed(found) => {
                let SessionChange { old, new, change } = *found;
                if change.verdict == Verdict::Hijack && settings.auto_terminate {
                    if handle_hijack(services, handle, &old, &new, &change, ru).await {
                        ended.push(new.hash);
                    }
                } else {
                    report_suspicious(services, handle, &old, &new, &change, ru).await;
                }
            }
        }
    }
    let remembered = now
        .into_iter()
        .filter(|s| !s.current && !ended.contains(&s.hash))
        .collect::<Vec<_>>();
    db.set(seen_key(&handle.session_file), json!(remembered))
        .await?;
    Ok(())
}

/// Ends a taken-over session. Returns whether it ended.
async fn handle_hijack(
    services: &Arc<Services>,
    handle: &AccountHandle,
    old: &Snapshot,
    new: &Snapshot,
    change: &Change,
    ru: bool,
) -> bool {
    let result = crate::account_tools::reset_authorization(handle, new.hash).await;
    let what = changes_text(change, ru);
    let ended = result.is_ok();
    let (outcome, error) = match &result {
        Ok(()) => ("terminated", None),
        Err(error) => ("failed", Some(format!("{error:#}"))),
    };
    record(
        &services.db,
        Incident {
            at: chrono::Utc::now().timestamp(),
            account: handle.name.clone(),
            session_file: handle.session_file.clone(),
            kind: "hijack".into(),
            old: Some(old.clone()),
            new: new.clone(),
            change: Some(change.clone()),
            outcome: outcome.into(),
            error: error.clone(),
        },
    )
    .await;
    if ended {
        let html = if ru {
            format!(
                "<b>Перехват сеанса остановлен</b> на аккаунте {}\nСеанс «{}» стал «{}» (изменилось: {what}). Сеанс завершён.",
                escape_html(&handle.name), escape_html(&old.describe()), escape_html(&new.describe())
            )
        } else {
            format!(
                "<b>Session takeover stopped</b> on {}\nThe session \"{}\" became \"{}\" (changed: {what}). The session was ended.",
                escape_html(&handle.name), escape_html(&old.describe()), escape_html(&new.describe())
            )
        };
        services.notifier.send(Topic::SessionGuard, &html).await;
        let saved = if ru {
            format!(
                "fly-telegram: перехват сеанса остановлен.\n\nСеанс «{}» стал «{}» (изменилось: {what}).\nЭтот сеанс завершён. Проверьте Настройки, Устройства и смените облачный пароль, если он есть.",
                old.describe(), new.describe()
            )
        } else {
            format!(
                "fly-telegram: a session takeover was stopped.\n\nThe session \"{}\" became \"{}\" (changed: {what}).\nThat session was ended. Check Settings, Devices, and change your cloud password if you have one.",
                old.describe(), new.describe()
            )
        };
        tell_saved(services, handle, &saved).await;
    } else {
        let reason = error.unwrap_or_default();
        let html = if ru {
            format!(
                "<b>Перехват сеанса</b> на аккаунте {}\nСеанс «{}» стал «{}» (изменилось: {what}).\nЗавершить автоматически не удалось: {}\nЗавершите его вручную: Настройки, Устройства, сеанс «{}».",
                escape_html(&handle.name), escape_html(&old.describe()), escape_html(&new.describe()), escape_html(&reason), escape_html(&new.device)
            )
        } else {
            format!(
                "<b>Session takeover</b> on {}\nThe session \"{}\" became \"{}\" (changed: {what}).\nIt could not be ended automatically: {}\nEnd it by hand: Settings, Devices, the session \"{}\".",
                escape_html(&handle.name), escape_html(&old.describe()), escape_html(&new.describe()), escape_html(&reason), escape_html(&new.device)
            )
        };
        services
            .notifier
            .send_with_actions(
                Topic::SessionGuard,
                &html,
                vec![kill_action(handle, new.hash, ru)],
            )
            .await;
        let saved = if ru {
            format!(
                "fly-telegram: ПЕРЕХВАТ СЕАНСА на аккаунте {}.\n\nСеанс «{}» стал «{}» (изменилось: {what}).\nfly-telegram не смог завершить его сам ({reason}).\nСрочно завершите этот сеанс на аккаунте {}: Настройки, Устройства, «{}», {} {}.",
                handle.name, old.describe(), new.describe(), handle.name, new.device, new.ip, new.country
            )
        } else {
            format!(
                "fly-telegram: SESSION TAKEOVER on {}.\n\nThe session \"{}\" became \"{}\" (changed: {what}).\nfly-telegram could not end it ({reason}).\nEnd this session on {} now: Settings, Devices, \"{}\", {} {}.",
                handle.name, old.describe(), new.describe(), handle.name, new.device, new.ip, new.country
            )
        };
        tell_everyone(services, &saved).await;
    }
    ended
}

async fn report_suspicious(
    services: &Arc<Services>,
    handle: &AccountHandle,
    old: &Snapshot,
    new: &Snapshot,
    change: &Change,
    ru: bool,
) {
    record(
        &services.db,
        Incident {
            at: chrono::Utc::now().timestamp(),
            account: handle.name.clone(),
            session_file: handle.session_file.clone(),
            kind: if change.verdict == Verdict::Hijack {
                "hijack"
            } else {
                "suspicious"
            }
            .into(),
            old: Some(old.clone()),
            new: new.clone(),
            change: Some(change.clone()),
            outcome: "reported".into(),
            error: None,
        },
    )
    .await;
    let what = changes_text(change, ru);
    let html = if ru {
        format!(
            "<b>Сеанс изменился</b> на аккаунте {}\n«{}» стал «{}» (изменилось: {what}).",
            escape_html(&handle.name),
            escape_html(&old.describe()),
            escape_html(&new.describe())
        )
    } else {
        format!(
            "<b>A session changed</b> on {}\n\"{}\" became \"{}\" (changed: {what}).",
            escape_html(&handle.name),
            escape_html(&old.describe()),
            escape_html(&new.describe())
        )
    };
    services
        .notifier
        .send_with_actions(
            Topic::SessionGuard,
            &html,
            vec![kill_action(handle, new.hash, ru)],
        )
        .await;
}

/// The session of the userbot changed system and device: its key is likely used elsewhere.
async fn report_own(
    services: &Arc<Services>,
    handle: &AccountHandle,
    before: &Snapshot,
    now: &Snapshot,
    change: &Change,
    ru: bool,
) {
    record(
        &services.db,
        Incident {
            at: chrono::Utc::now().timestamp(),
            account: handle.name.clone(),
            session_file: handle.session_file.clone(),
            kind: "own".into(),
            old: Some(before.clone()),
            new: now.clone(),
            change: Some(change.clone()),
            outcome: "reported".into(),
            error: None,
        },
    )
    .await;
    let html = if ru {
        format!(
            "<b>Сеанс самого юзербота используется с другого устройства</b> на аккаунте {}\nБыло «{}», стало «{}». Выйдите из аккаунта в панели (Аккаунты, Сеансы) и войдите заново, затем проверьте, кто имел доступ к файлам сессий.",
            escape_html(&handle.name), escape_html(&before.describe()), escape_html(&now.describe())
        )
    } else {
        format!(
            "<b>The userbot session itself is used from another device</b> on {}\nIt was \"{}\" and is now \"{}\". Log the account out in the panel (Accounts, Sessions) and sign in again, then check who had access to the session files.",
            escape_html(&handle.name), escape_html(&before.describe()), escape_html(&now.describe())
        )
    };
    services.notifier.send(Topic::SessionGuard, &html).await;
    let saved = if ru {
        format!(
            "fly-telegram: сеанс юзербота на аккаунте {} используется с другого устройства.\nБыло «{}», стало «{}».\nВыйдите и войдите в этот аккаунт заново и проверьте, кто имел доступ к файлам сессий.",
            handle.name, before.describe(), now.describe()
        )
    } else {
        format!(
            "fly-telegram: the userbot session of {} is used from another device.\nIt was \"{}\" and is now \"{}\".\nSign this account out and in again, and check who had access to the session files.",
            handle.name, before.describe(), now.describe()
        )
    };
    tell_everyone(services, &saved).await;
}

/// Ends a session from the inbox or the panel.
pub async fn kill(services: &Arc<Services>, user_id: i64, hash: i64) -> Result<String> {
    let handle = services
        .accounts
        .get(user_id)
        .await
        .ok_or_else(|| anyhow::anyhow!("the account is not connected"))?;
    crate::account_tools::reset_authorization(&handle, hash).await?;
    let mut seen = load_seen(&services.db, &handle.session_file).await;
    seen.remove(&hash);
    services
        .db
        .set(
            seen_key(&handle.session_file),
            json!(seen.into_values().collect::<Vec<_>>()),
        )
        .await?;
    Ok(handle.name)
}

/// Checks every connected account now.
pub async fn check_all(services: &Arc<Services>) -> Vec<Value> {
    let mut results = Vec::new();
    for handle in services.accounts.list().await {
        let outcome = check(services, &handle).await;
        results.push(json!({
            "account": handle.name,
            "ok": outcome.is_ok(),
            "error": outcome.err().map(|e| format!("{e:#}")),
        }));
    }
    results
}

pub fn spawn(services: Arc<Services>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        loop {
            interval.tick().await;
            let current = settings(&services.db).await;
            if !current.enabled {
                continue;
            }
            let every = Duration::from_secs(current.interval_seconds);
            for handle in services.accounts.list().await {
                {
                    let mut last = services.session_guard.last_check.lock().await;
                    if last
                        .get(&handle.session_file)
                        .is_some_and(|at| at.elapsed() < every)
                    {
                        continue;
                    }
                    last.insert(handle.session_file.clone(), Instant::now());
                }
                if let Err(error) = check(&services, &handle).await {
                    warn!("session guard on {}: {error:#}", handle.name);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(hash: i64, device: &str, platform: &str, system: &str, country: &str) -> Snapshot {
        Snapshot {
            hash,
            device: device.into(),
            platform: platform.into(),
            system: system.into(),
            app: "Telegram".into(),
            country: country.into(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn system_updates_and_proxies_are_not_takeovers() {
        let phone = session(1, "Samsung Galaxy S21", "Android", "Android 13", "Germany");
        let updated = session(1, "Samsung Galaxy S21", "Android", "Android 14", "Germany");
        assert!(compare(&phone, &updated).is_none());
        let travelling = session(1, "Samsung Galaxy S21", "Android", "Android 13", "Spain");
        assert!(
            compare(&phone, &travelling).is_none(),
            "location alone is not enough"
        );
        let renamed = session(1, "samsung galaxy-s21", "Android", "Android 13", "Germany");
        assert!(compare(&phone, &renamed).is_none());
    }

    #[test]
    fn system_and_device_together_is_a_takeover() {
        let phone = session(1, "Samsung Galaxy S21", "Android", "Android 13", "Germany");
        let pc = session(1, "DESKTOP-7Q2", "Windows", "Windows 11", "Germany");
        let change = compare(&phone, &pc).unwrap();
        assert_eq!(change.verdict, Verdict::Hijack);
        assert!(change.os && change.device && !change.location);
        let other_phone = session(1, "Pixel 8", "Android", "Android 14", "Brazil");
        let change = compare(&phone, &other_phone).unwrap();
        assert_eq!(change.verdict, Verdict::Suspicious);
        assert!(change.device && change.location && !change.os);
    }

    #[test]
    fn os_families() {
        assert_eq!(os_family("iOS", "17.2"), "ios");
        assert_eq!(os_family("", "iPhone 15"), "ios");
        assert_eq!(os_family("desktop", "macOS 14"), "macos");
        assert_eq!(os_family("Windows", "Windows 10"), "windows");
        assert_eq!(os_family("web", "Chrome"), "web");
    }

    #[test]
    fn the_first_look_only_learns() {
        let now = vec![session(1, "Pixel", "Android", "14", "DE")];
        assert!(assess(&BTreeMap::new(), &now).is_empty());
        let seen = now
            .iter()
            .map(|s| (s.hash, s.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut later = vec![
            session(1, "DESKTOP", "Windows", "11", "DE"),
            session(2, "iPad", "iOS", "17", "DE"),
            Snapshot {
                current: true,
                ..session(3, "VPS", "Linux", "Linux", "DE")
            },
        ];
        let findings = assess(&seen, &later);
        assert_eq!(findings.len(), 2);
        assert!(
            matches!(&findings[0], Finding::Changed(found) if found.change.verdict == Verdict::Hijack)
        );
        assert!(matches!(&findings[1], Finding::New(s) if s.hash == 2));
        later.truncate(1);
        later[0] = session(1, "Pixel", "Android", "15", "FR");
        assert!(assess(&seen, &later).is_empty());
    }

    #[test]
    fn hashes_travel_as_text() {
        let s = Snapshot {
            hash: -8_765_432_109_876_543_210,
            ..Snapshot::default()
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["hash"], "-8765432109876543210");
        assert_eq!(
            serde_json::from_value::<Snapshot>(json).unwrap().hash,
            s.hash
        );
        let old = serde_json::json!({ "hash": 5, "device": "", "platform": "", "system": "", "app": "", "app_version": "", "ip": "", "country": "", "region": "", "created": 0, "active": 0 });
        assert_eq!(serde_json::from_value::<Snapshot>(old).unwrap().hash, 5);
    }

    #[test]
    fn descriptions_name_device_system_app_and_place() {
        let s = Snapshot {
            ip: "1.2.3.4".into(),
            region: "Berlin".into(),
            app_version: "10.1".into(),
            ..session(1, "Pixel 8", "Android", "14", "Germany")
        };
        assert_eq!(
            s.describe(),
            "Pixel 8, Android 14, Telegram 10.1, 1.2.3.4 (Berlin, Germany)"
        );
    }
}
