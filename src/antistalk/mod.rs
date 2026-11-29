//! Anti-stalk: finds people who keep turning up in the groups of the selected accounts.
//!
//! A scan reads the members of every group of the selected accounts into an index, with join
//! dates. People are scored by the groups they share, weighted by group size, by how often
//! they joined a group soon after one of the accounts, and by how many of the accounts they
//! can see. The index is stored compressed and sealed with the storage key in
//! `data/antistalk.bin`, and holds ids, names, and dates, never messages.

pub mod index;
pub mod report;

use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use grammers_client::peer::{Peer, Role};
use grammers_client::tl;
use grammers_client::Client;
use grammers_session::types::{ChannelKind, PeerAuth, PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::RwLock;
use tracing::warn;

use crate::account_tools::AccountHandle;
use crate::app::Services;
use crate::database::Database;
use crate::jobs::{Job, JobStatus};
use crate::notify::{escape_html, Action, Topic};
use crate::telegram::StoredPeer;
use index::{Group, GroupStatus, Index, Own, User};

const INDEX_PATH: &str = "data/antistalk.bin";
const SETTINGS_KEY: &str = "antistalk.settings";
/// People already reported in the inbox, so a rescan does not report them again.
const NOTIFIED_KEY: &str = "antistalk.notified";
const NOTIFIED_LIMIT: usize = 5000;
/// Inbox events after one scan; the rest are summed up in one more.
const NOTIFY_LIMIT: usize = 5;
/// Pause between two groups, to stay clear of flood limits.
const GROUP_PAUSE: Duration = Duration::from_millis(700);
const TICK: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Scheduled scans and join alerts.
    pub enabled: bool,
    /// Session files of the accounts to scan.
    pub accounts: Vec<String>,
    /// Score from which a person counts as suspicious.
    pub threshold: u8,
    /// Shared groups a person needs to be listed.
    pub min_shared: usize,
    /// Groups with more members are not read.
    pub max_members: u64,
    /// A join this many hours after an account counts as following it.
    pub follow_hours: u64,
    /// Hours between automatic scans; 0 for none.
    pub rescan_hours: u64,
    pub ignore_contacts: bool,
    pub notify: bool,
    pub excluded_groups: Vec<i64>,
    pub whitelist: Vec<i64>,
    pub watchlist: Vec<i64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            accounts: Vec::new(),
            threshold: 50,
            min_shared: 2,
            max_members: 5000,
            follow_hours: 72,
            rescan_hours: 24,
            ignore_contacts: true,
            notify: true,
            excluded_groups: Vec::new(),
            whitelist: Vec::new(),
            watchlist: Vec::new(),
        }
    }
}

impl Settings {
    fn clamped(mut self) -> Self {
        self.threshold = self.threshold.clamp(1, 100);
        self.min_shared = self.min_shared.clamp(1, 20);
        self.max_members = self.max_members.clamp(50, 10_000);
        self.follow_hours = self.follow_hours.clamp(1, 720);
        self.rescan_hours = self.rescan_hours.min(720);
        for list in [
            &mut self.excluded_groups,
            &mut self.whitelist,
            &mut self.watchlist,
        ] {
            list.sort_unstable();
            list.dedup();
        }
        self.accounts.sort();
        self.accounts.dedup();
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

#[derive(Default)]
pub struct AntiStalk {
    index: RwLock<Option<Index>>,
    running: AtomicBool,
    dirty: AtomicBool,
    job: std::sync::Mutex<Option<String>>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn encode(index: &Index, key: &[u8; 32]) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(index)?;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&json)?;
    crate::crypto::seal_bytes(&gz.finish()?, key)
}

fn decode(sealed: &[u8], key: &[u8; 32]) -> Result<Index> {
    let packed = crate::crypto::open_bytes(sealed, key)?;
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(packed.as_slice()).read_to_end(&mut json)?;
    Ok(serde_json::from_slice(&json)?)
}

impl AntiStalk {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    async fn ensure_loaded(&self, db: &Database) -> Result<()> {
        if self.index.read().await.is_some() {
            return Ok(());
        }
        let mut slot = self.index.write().await;
        if slot.is_some() {
            return Ok(());
        }
        let loaded = match tokio::fs::read(INDEX_PATH).await {
            Ok(bytes) => decode(&bytes, &db.storage_key().await?)
                .context("the Anti-stalk index cannot be opened")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Index::default(),
            Err(error) => return Err(error.into()),
        };
        *slot = Some(loaded);
        Ok(())
    }

    /// A copy of the index.
    pub async fn index(&self, db: &Database) -> Result<Index> {
        self.ensure_loaded(db).await?;
        Ok(self.index.read().await.clone().unwrap_or_default())
    }

    async fn save(&self, db: &Database) -> Result<()> {
        let bytes = {
            let slot = self.index.read().await;
            let Some(index) = slot.as_ref() else {
                return Ok(());
            };
            encode(index, &db.storage_key().await?)?
        };
        crate::storage::atomic_write(Path::new(INDEX_PATH), &bytes).await?;
        self.dirty.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub async fn clear(&self) -> Result<()> {
        *self.index.write().await = Some(Index::default());
        self.dirty.store(false, Ordering::SeqCst);
        match tokio::fs::remove_file(INDEX_PATH).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn job_id(&self) -> Option<String> {
        self.job.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Starts a scan of the selected accounts in the background, unless one is running.
pub async fn start_scan(services: &Arc<Services>) -> Result<String> {
    let anti = &services.antistalk;
    if anti.running.swap(true, Ordering::SeqCst) {
        anyhow::bail!("a scan is already running");
    }
    let job = services
        .jobs
        .start("antistalk", "Anti-stalk scan", "")
        .await;
    let id = job.id().to_string();
    *anti.job.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
    let worker = Arc::clone(services);
    services.spawn_job(job.clone(), async move {
        let result = scan(&worker, &job).await;
        worker.antistalk.running.store(false, Ordering::SeqCst);
        match result {
            Ok(summary) if job.is_cancelled() => job.finish(JobStatus::Cancelled, summary).await,
            Ok(summary) => job.finish(JobStatus::Done, summary).await,
            Err(error) => {
                job.log(format!("{error:#}")).await;
                job.finish(JobStatus::Failed, format!("{error:#}")).await;
            }
        }
    });
    Ok(id)
}

struct Target {
    peer: PeerRef,
    id: i64,
    title: String,
    username: Option<String>,
}

fn is_group(peer: &Peer) -> bool {
    match peer {
        Peer::Group(_) => true,
        Peer::Channel(channel) => matches!(
            channel.kind(),
            Some(ChannelKind::Megagroup | ChannelKind::Gigagroup)
        ),
        Peer::User(_) => false,
    }
}

async fn groups_of(client: &Client) -> Result<Vec<Target>> {
    let mut out = Vec::new();
    let mut dialogs = client.iter_dialogs();
    while let Some(dialog) = dialogs.next().await? {
        let peer = dialog.peer();
        if !is_group(peer) {
            continue;
        }
        out.push(Target {
            peer: dialog.peer_ref(),
            id: peer.id().bot_api_dialog_id(),
            title: peer.name().unwrap_or_default().to_string(),
            username: peer.username().map(str::to_string),
        });
    }
    Ok(out)
}

/// When a member joined, and whether they are an admin.
fn role_info(role: &Role) -> (Option<i64>, bool) {
    match role {
        Role::User(normal) => (Some(normal.date().timestamp()), false),
        Role::Admin(admin) => (Some(admin.date().timestamp()), true),
        Role::Creator(_) => (None, true),
        Role::Banned(banned) => (Some(banned.date().timestamp()), false),
        _ => (None, false),
    }
}

async fn person(member: &grammers_client::peer::User, session: &str) -> User {
    let mut hashes = std::collections::BTreeMap::new();
    if let Some(peer) = member.to_ref().await {
        hashes.insert(session.to_string(), peer.auth.hash());
    }
    User {
        name: member.full_name(),
        username: member.username().map(str::to_string),
        bot: member.is_bot(),
        deleted: member.deleted(),
        premium: member.is_premium(),
        photo: member.photo().is_some(),
        contact: member.contact(),
        hashes,
        ..User::default()
    }
}

/// The join time and admin rights of the account itself in a group it does not need to read.
async fn own_membership(client: &Client, peer: PeerRef, own_id: i64) -> (Option<i64>, bool) {
    if matches!(peer.id.kind(), PeerKind::Channel) {
        let request = tl::functions::channels::GetParticipant {
            channel: peer.into(),
            participant: tl::enums::InputPeer::PeerSelf,
        };
        if let Ok(tl::enums::channels::ChannelParticipant::Participant(found)) =
            client.invoke(&request).await
        {
            use tl::enums::ChannelParticipant as P;
            return match found.participant {
                P::Participant(p) => (Some(i64::from(p.date)), false),
                P::ParticipantSelf(p) => (Some(i64::from(p.date)), false),
                P::Admin(p) => (Some(i64::from(p.date)), true),
                P::Creator(_) => (None, true),
                _ => (None, false),
            };
        }
        return (None, false);
    }
    let mut members = client.iter_participants(peer);
    while let Ok(Some(member)) = members.next().await {
        if member.user.id().bot_api_dialog_id() == own_id {
            return role_info(&member.role);
        }
    }
    (None, false)
}

/// Reads the members of one group. People land in `users`; the account itself in `own`.
async fn read_group(
    handle: &AccountHandle,
    target: &Target,
    max_members: u64,
    users: &mut std::collections::BTreeMap<i64, User>,
) -> (Group, Own) {
    let mut group = Group {
        title: target.title.clone(),
        username: target.username.clone(),
        scanned_at: now(),
        ..Group::default()
    };
    let mut own = Own {
        peer: StoredPeer::from_ref(target.peer),
        ..Own::default()
    };
    let mut members = handle.client.iter_participants(target.peer);
    let failed = |group: &mut Group, error: String| {
        if error.contains("CHAT_ADMIN_REQUIRED") || error.contains("CHANNEL_PRIVATE") {
            group.status = GroupStatus::Hidden;
        } else {
            group.status = GroupStatus::Error;
            group.error = Some(error);
        }
    };
    match members.total().await {
        Ok(total) => group.size = total as u64,
        Err(error) => {
            failed(&mut group, error.to_string());
            return (group, own);
        }
    }
    if group.size > max_members {
        group.status = GroupStatus::TooLarge;
        let (joined, admin) = own_membership(&handle.client, target.peer, handle.user_id).await;
        own.joined = joined;
        own.admin = admin;
        return (group, own);
    }
    loop {
        match members.next().await {
            Ok(Some(member)) => {
                let id = member.user.id().bot_api_dialog_id();
                let (joined, admin) = role_info(&member.role);
                if id == handle.user_id {
                    own.joined = joined;
                    own.admin = admin;
                    continue;
                }
                group.members.insert(id, joined);
                let found = person(&member.user, &handle.session_file).await;
                match users.get_mut(&id) {
                    Some(known) => {
                        known.contact |= found.contact;
                        known.hashes.extend(found.hashes);
                    }
                    None => {
                        users.insert(id, found);
                    }
                }
            }
            Ok(None) => break,
            Err(error) => {
                failed(&mut group, error.to_string());
                break;
            }
        }
    }
    if group.status == GroupStatus::Ok && group.members.is_empty() && group.size > 1 {
        group.status = GroupStatus::Hidden;
    }
    (group, own)
}

async fn scan(services: &Arc<Services>, job: &Job) -> Result<String> {
    let db = &services.db;
    let settings = settings(db).await;
    let handles = services
        .accounts
        .list()
        .await
        .into_iter()
        .filter(|h| settings.accounts.contains(&h.session_file))
        .collect::<Vec<_>>();
    if handles.is_empty() {
        anyhow::bail!("select at least one connected account in the Anti-stalk settings");
    }
    let mut work = Vec::new();
    for handle in &handles {
        let targets = groups_of(&handle.client)
            .await
            .with_context(|| format!("listing the chats of {}", handle.name))?;
        job.log(format!("{}: {} groups", handle.name, targets.len()))
            .await;
        work.push((handle, targets));
    }
    job.set_total(work.iter().map(|(_, t)| t.len() as u64).sum())
        .await;

    let mut groups: std::collections::BTreeMap<i64, Group> = std::collections::BTreeMap::new();
    let mut users = std::collections::BTreeMap::new();
    for (handle, targets) in &work {
        for target in targets {
            if job.is_cancelled() {
                return Ok("Cancelled; the index was left as it was".to_string());
            }
            job.advance().await;
            if settings.excluded_groups.contains(&target.id) {
                continue;
            }
            if let Some(group) = groups.get_mut(&target.id) {
                let (joined, admin) =
                    own_membership(&handle.client, target.peer, handle.user_id).await;
                group.own.insert(
                    handle.session_file.clone(),
                    Own {
                        joined,
                        admin,
                        peer: StoredPeer::from_ref(target.peer),
                    },
                );
                continue;
            }
            let (mut group, own) =
                read_group(handle, target, settings.max_members, &mut users).await;
            let status = match group.status {
                GroupStatus::Ok => format!("{} members", group.members.len()),
                GroupStatus::Hidden => "members hidden".to_string(),
                GroupStatus::TooLarge => format!("{} members, too large", group.size),
                GroupStatus::Error => group.error.clone().unwrap_or_default(),
            };
            job.log(format!("{}: {status}", target.title)).await;
            group.own.insert(handle.session_file.clone(), own);
            groups.insert(target.id, group);
            tokio::time::sleep(GROUP_PAUSE).await;
        }
    }

    let anti = &services.antistalk;
    anti.ensure_loaded(db).await?;
    let at = now();
    let (people, suspects) = {
        let mut slot = anti.index.write().await;
        let index = slot.get_or_insert_with(Index::default);
        let sessions = handles
            .iter()
            .map(|h| h.session_file.clone())
            .collect::<Vec<_>>();
        index.forget_accounts(&sessions);
        for (id, mut group) in groups {
            if let Some(existing) = index.groups.get(&id) {
                for (session, own) in &existing.own {
                    group
                        .own
                        .entry(session.clone())
                        .or_insert_with(|| own.clone());
                }
            }
            index.groups.insert(id, group);
        }
        for (id, found) in users {
            match index.users.get_mut(&id) {
                Some(known) => known.update_from(&found, at),
                None => {
                    index.users.insert(
                        id,
                        User {
                            first_seen: at,
                            last_seen: at,
                            ..found
                        },
                    );
                }
            }
        }
        index.drop_strangers();
        for handle in &handles {
            index.accounts.insert(
                handle.session_file.clone(),
                index::Account {
                    user_id: handle.user_id,
                    name: handle.name.clone(),
                    scanned_at: at,
                },
            );
        }
        index.scanned_at = at;
        (index.users.len(), report::suspects(index, &settings))
    };
    anti.save(db).await?;
    let flagged = suspects
        .iter()
        .filter(|s| s.score >= settings.threshold)
        .count();
    if settings.notify {
        notify_new(services, &settings, &suspects).await;
    }
    Ok(format!(
        "{} groups, {people} people, {flagged} at or above {}",
        work.iter().map(|(_, t)| t.len()).sum::<usize>(),
        settings.threshold
    ))
}

fn ru(lang: crate::i18n::Lang) -> bool {
    lang == crate::i18n::Lang::Ru
}

fn person_link(id: i64, name: &str) -> String {
    let name = if name.is_empty() {
        id.to_string()
    } else {
        name.to_string()
    };
    format!("<a href=\"tg://user?id={id}\">{}</a>", escape_html(&name))
}

fn person_actions(lang: crate::i18n::Lang, id: i64, watched: bool) -> Vec<Action> {
    let mut actions = Vec::new();
    if !watched {
        actions.push(Action::new(
            format!("stalk.watch:{id}"),
            if ru(lang) { "Следить" } else { "Watch" },
        ));
    }
    actions.push(Action::new(
        format!("stalk.white:{id}"),
        if ru(lang) {
            "В белый список"
        } else {
            "Whitelist"
        },
    ));
    actions
}

/// Reports people who crossed the threshold for the first time.
async fn notify_new(services: &Arc<Services>, settings: &Settings, suspects: &[report::Suspect]) {
    let db = &services.db;
    let mut notified = db
        .get(NOTIFIED_KEY)
        .await
        .as_array()
        .map(|v| v.iter().filter_map(Value::as_i64).collect::<Vec<_>>())
        .unwrap_or_default();
    let fresh = suspects
        .iter()
        .filter(|s| s.score >= settings.threshold && !notified.contains(&s.id))
        .collect::<Vec<_>>();
    if fresh.is_empty() {
        return;
    }
    let lang = crate::core_settings::language(db).await;
    for suspect in fresh.iter().take(NOTIFY_LIMIT) {
        let text = if ru(lang) {
            format!(
                "<b>Anti-stalk</b>: {}, оценка {}\nОбщих групп: {}, вступал следом: {}, видит аккаунтов: {}",
                person_link(suspect.id, &suspect.name),
                suspect.score,
                suspect.shared,
                suspect.follows,
                suspect.accounts.len()
            )
        } else {
            format!(
                "<b>Anti-stalk</b>: {}, score {}\nShared groups: {}, joined after you: {}, sees accounts: {}",
                person_link(suspect.id, &suspect.name),
                suspect.score,
                suspect.shared,
                suspect.follows,
                suspect.accounts.len()
            )
        };
        services
            .notifier
            .send_with_actions(
                Topic::AntiStalk,
                &text,
                person_actions(lang, suspect.id, suspect.watched),
            )
            .await;
    }
    if fresh.len() > NOTIFY_LIMIT {
        let rest = fresh.len() - NOTIFY_LIMIT;
        let text = if ru(lang) {
            format!(
                "<b>Anti-stalk</b>: ещё {rest} новых подозрительных, список на вкладке Anti-stalk"
            )
        } else {
            format!("<b>Anti-stalk</b>: {rest} more new suspects, see the Anti-stalk tab")
        };
        services.notifier.send(Topic::AntiStalk, &text).await;
    }
    notified.extend(fresh.iter().map(|s| s.id));
    if notified.len() > NOTIFIED_LIMIT {
        let overflow = notified.len() - NOTIFIED_LIMIT;
        notified.drain(..overflow);
    }
    if let Err(error) = db.set(NOTIFIED_KEY, json!(notified)).await {
        warn!("could not store Anti-stalk notifications: {error}");
    }
}

/// Records people joining an indexed group, and warns about watched people and about people
/// who follow an account into a group it joined recently.
pub async fn on_join(services: &Arc<Services>, session: &str, chat_id: i64, users: &[i64]) {
    let db = &services.db;
    let settings = settings(db).await;
    if !settings.enabled || !settings.accounts.iter().any(|s| s == session) {
        return;
    }
    let anti = &services.antistalk;
    if anti.ensure_loaded(db).await.is_err() {
        return;
    }
    let at = now();
    let mut alerts = Vec::new();
    {
        let mut slot = anti.index.write().await;
        let Some(index) = slot.as_mut() else { return };
        let own_ids = index
            .accounts
            .values()
            .map(|a| a.user_id)
            .collect::<Vec<_>>();
        let Some(group) = index.groups.get(&chat_id) else {
            return;
        };
        let title = group.title.clone();
        let own_join = group.first_own_join(&settings.accounts);
        for user in users {
            if own_ids.contains(user) || settings.whitelist.contains(user) {
                continue;
            }
            let elsewhere = index
                .groups_of(*user)
                .iter()
                .filter(|(id, _, _)| *id != chat_id)
                .map(|(_, g, _)| g.title.clone())
                .collect::<Vec<_>>();
            let watched = settings.watchlist.contains(user);
            let follows = own_join
                .is_some_and(|joined| at - joined <= settings.follow_hours as i64 * 3600)
                && elsewhere.len() >= settings.min_shared;
            if watched || follows {
                let name = index
                    .users
                    .get(user)
                    .map(|u| u.name.clone())
                    .unwrap_or_default();
                alerts.push((*user, name, watched, elsewhere));
            }
            if let Some(group) = index.groups.get_mut(&chat_id) {
                group.members.insert(*user, Some(at));
            }
        }
        anti.dirty.store(true, Ordering::SeqCst);
        if alerts.is_empty() {
            return;
        }
        let lang = crate::core_settings::language(db).await;
        for (user, name, watched, elsewhere) in alerts {
            let shared = elsewhere
                .iter()
                .take(5)
                .map(|t| escape_html(t))
                .collect::<Vec<_>>()
                .join(", ");
            let text = match (ru(lang), watched) {
                (true, true) => format!("<b>Anti-stalk</b>: {} из списка наблюдения вступил в «{}»", person_link(user, &name), escape_html(&title)),
                (false, true) => format!("<b>Anti-stalk</b>: watched {} joined {}", person_link(user, &name), escape_html(&title)),
                (true, false) => format!("<b>Anti-stalk</b>: {} вступил в «{}» вскоре после вас\nУже в ваших группах: {shared}", person_link(user, &name), escape_html(&title)),
                (false, false) => format!("<b>Anti-stalk</b>: {} joined {} soon after you\nAlso in your groups: {shared}", person_link(user, &name), escape_html(&title)),
            };
            services
                .notifier
                .send_with_actions(Topic::AntiStalk, &text, person_actions(lang, user, watched))
                .await;
        }
    }
}

/// Adds or removes a person on the whitelist or the watchlist.
pub async fn set_list(db: &Database, list: &str, user: i64, on: bool) -> Result<Settings> {
    let mut current = settings(db).await;
    let target = match list {
        "whitelist" => &mut current.whitelist,
        "watchlist" => &mut current.watchlist,
        "excluded_groups" => &mut current.excluded_groups,
        other => anyhow::bail!("unknown list '{other}'"),
    };
    target.retain(|id| *id != user);
    if on {
        target.push(user);
    }
    save_settings(db, current).await
}

fn user_ref(user: i64, hash: i64) -> Option<PeerRef> {
    Some(PeerRef {
        id: PeerId::user(user)?,
        auth: PeerAuth::from_hash(hash),
    })
}

/// Blocks a person from every selected account that has seen them; returns how many.
pub async fn block(services: &Arc<Services>, user: i64) -> Result<usize> {
    let index = services.antistalk.index(&services.db).await?;
    let person = index
        .users
        .get(&user)
        .context("this person is not in the index")?;
    let mut blocked = 0;
    for (session, hash) in &person.hashes {
        let Some(handle) = services.accounts.by_session(session).await else {
            continue;
        };
        let Some(peer) = user_ref(user, *hash) else {
            continue;
        };
        handle
            .client
            .invoke(&tl::functions::contacts::Block {
                my_stories_from: false,
                id: peer.into(),
            })
            .await
            .with_context(|| format!("blocking from {}", handle.name))?;
        blocked += 1;
    }
    Ok(blocked)
}

/// Bans a person from every indexed group where a selected account is an admin; returns how
/// many groups.
pub async fn ban(services: &Arc<Services>, user: i64) -> Result<usize> {
    let index = services.antistalk.index(&services.db).await?;
    let person = index
        .users
        .get(&user)
        .context("this person is not in the index")?;
    let mut banned = 0;
    for (_, group) in index
        .groups
        .iter()
        .filter(|(_, g)| g.members.contains_key(&user))
    {
        let Some((session, own)) = group
            .own
            .iter()
            .find(|(s, own)| own.admin && person.hashes.contains_key(*s))
        else {
            continue;
        };
        let (Some(handle), Some(chat), Some(target)) = (
            services.accounts.by_session(session).await,
            own.peer.to_ref(),
            user_ref(user, person.hashes[session]),
        ) else {
            continue;
        };
        match handle
            .client
            .set_banned_rights(chat, target)
            .view_messages(false)
            .await
        {
            Ok(()) => banned += 1,
            Err(error) => warn!(
                "Anti-stalk could not ban {user} in {}: {error}",
                group.title
            ),
        }
    }
    Ok(banned)
}

/// Everything known about one person.
pub fn person_detail(index: &Index, settings: &Settings, user: i64) -> Option<Value> {
    let person = index.users.get(&user)?;
    let suspect = report::suspects(index, settings)
        .into_iter()
        .find(|s| s.id == user);
    let groups = index
        .groups_of(user)
        .into_iter()
        .map(|(id, group, joined)| {
            let own_joined = group.first_own_join(&settings.accounts);
            json!({
                "id": id,
                "title": group.title,
                "size": group.effective_size(),
                "joined": joined,
                "own_joined": own_joined,
                "after": joined.zip(own_joined).map(|(j, o)| j - o),
                "accounts": group.own.keys().collect::<Vec<_>>(),
                "admin": group.own.values().any(|o| o.admin),
            })
        })
        .collect::<Vec<_>>();
    Some(json!({
        "id": user,
        "name": person.name,
        "username": person.username,
        "bot": person.bot,
        "deleted": person.deleted,
        "premium": person.premium,
        "photo": person.photo,
        "contact": person.contact,
        "first_seen": person.first_seen,
        "last_seen": person.last_seen,
        "history": person.history,
        "suspect": suspect,
        "groups": groups,
        "whitelisted": settings.whitelist.contains(&user),
        "watched": settings.watchlist.contains(&user),
        "can_ban": index.groups.values().any(|g| g.members.contains_key(&user) && g.own.iter().any(|(s, o)| o.admin && person.hashes.contains_key(s))),
    }))
}

/// The suspects as CSV.
pub fn suspects_csv(suspects: &[report::Suspect]) -> String {
    let field = |value: &str| format!("\"{}\"", value.replace('"', "\"\""));
    let mut out = String::from("id,name,username,score,shared_groups,follows,accounts,watched\n");
    for s in suspects {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{}\n",
            s.id,
            field(&s.name),
            field(s.username.as_deref().unwrap_or("")),
            s.score,
            s.shared,
            s.follows,
            field(&s.accounts.join(" ")),
            s.watched
        ));
    }
    out
}

/// Saves join updates now and then, and scans again when the interval has passed.
pub fn spawn(services: Arc<Services>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        let mut interval = tokio::time::interval(TICK);
        loop {
            interval.tick().await;
            let anti = &services.antistalk;
            if anti.dirty.load(Ordering::SeqCst) {
                if let Err(error) = anti.save(&services.db).await {
                    warn!("could not save the Anti-stalk index: {error:#}");
                }
            }
            let current = settings(&services.db).await;
            if !current.enabled || current.rescan_hours == 0 || anti.running() {
                continue;
            }
            let last = match anti.index(&services.db).await {
                Ok(index) => index.scanned_at,
                Err(_) => continue,
            };
            if now() - last < current.rescan_hours as i64 * 3600 {
                continue;
            }
            let connected = services
                .accounts
                .list()
                .await
                .iter()
                .any(|h| current.accounts.contains(&h.session_file));
            if connected {
                if let Err(error) = start_scan(&services).await {
                    warn!("scheduled Anti-stalk scan: {error:#}");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_round_trips_sealed() {
        let mut index = Index::default();
        index.users.insert(
            5,
            User {
                name: "Ann".into(),
                ..User::default()
            },
        );
        let key = crate::crypto::random_key();
        let sealed = encode(&index, &key).unwrap();
        assert!(!sealed.windows(3).any(|w| w == b"Ann"));
        assert_eq!(decode(&sealed, &key).unwrap().users[&5].name, "Ann");
        assert!(decode(&sealed, &crate::crypto::random_key()).is_err());
    }

    #[test]
    fn settings_are_clamped() {
        let wild = Settings {
            threshold: 0,
            min_shared: 99,
            max_members: 1,
            follow_hours: 0,
            whitelist: vec![3, 3, 1],
            ..Settings::default()
        }
        .clamped();
        assert_eq!(
            (
                wild.threshold,
                wild.min_shared,
                wild.max_members,
                wild.follow_hours
            ),
            (1, 20, 50, 1)
        );
        assert_eq!(wild.whitelist, vec![1, 3]);
    }

    #[test]
    fn csv_quotes_fields() {
        let csv = suspects_csv(&[report::Suspect {
            id: 1,
            name: "A \"B\", C".into(),
            username: None,
            score: 70,
            shared: 3,
            follows: 1,
            accounts: vec!["a".into()],
            watched: false,
            reasons: Vec::new(),
        }]);
        assert!(csv
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("1,\"A \"\"B\"\", C\",\"\",70"));
    }
}
