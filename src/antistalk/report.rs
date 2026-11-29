//! Scores and reports from the member index. Pure functions, so they are tested without Telegram.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::index::{GroupStatus, Index, User};
use super::Settings;

/// Groups up to this size count as small in the reasons.
const SMALL_GROUP: u64 = 200;
const MAX_FOLLOWS: usize = 300;

/// Why a person scores as they do. The panel turns these into sentences.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    Groups { count: usize, small: usize },
    Follows { count: usize },
    Accounts { count: usize },
    Throwaway,
    Bot,
    Renamed { count: usize },
    Watched,
}

#[derive(Clone, Debug, Serialize)]
pub struct Suspect {
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
    pub score: u8,
    pub shared: usize,
    pub follows: usize,
    pub accounts: Vec<String>,
    pub watched: bool,
    pub reasons: Vec<Reason>,
}

/// A person who joined a group soon after one of the selected accounts.
#[derive(Clone, Debug, Serialize)]
pub struct Follow {
    pub user_id: i64,
    pub name: String,
    pub group_id: i64,
    pub group: String,
    pub own_joined: i64,
    pub joined: i64,
    /// Seconds between the two joins.
    pub after: i64,
}

#[derive(Default)]
struct Tally {
    groups: Vec<i64>,
    small: usize,
    overlap: f64,
    follows: usize,
    accounts: BTreeSet<String>,
}

/// The weight of one shared group: small groups count far more than big ones.
pub fn group_weight(size: u64) -> f64 {
    1.0 / ((size.max(3) + 1) as f64).ln()
}

fn throwaway(user: &User) -> bool {
    user.username.is_none() && !user.photo && !user.premium && !user.bot
}

/// The score of one person, from 0 to 100.
fn score(tally: &Tally, user: &User) -> u8 {
    let mut signal = 1.2 * tally.overlap
        + 0.7 * tally.follows as f64
        + 0.6 * tally.accounts.len().saturating_sub(1) as f64;
    if throwaway(user) {
        signal += 0.15;
    }
    if !user.history.is_empty() {
        signal += 0.1;
    }
    (100.0 * (1.0 - (-signal).exp())).round().clamp(0.0, 100.0) as u8
}

fn own_ids(index: &Index) -> BTreeSet<i64> {
    index.accounts.values().map(|a| a.user_id).collect()
}

fn tallies(index: &Index, settings: &Settings) -> BTreeMap<i64, Tally> {
    let own = own_ids(index);
    let follow_window = settings.follow_hours as i64 * 3600;
    let mut tallies: BTreeMap<i64, Tally> = BTreeMap::new();
    for (group_id, group) in &index.groups {
        if group.status != GroupStatus::Ok || settings.excluded_groups.contains(group_id) {
            continue;
        }
        let sessions = group
            .own
            .keys()
            .filter(|s| settings.accounts.contains(s))
            .cloned()
            .collect::<Vec<_>>();
        if sessions.is_empty() {
            continue;
        }
        let size = group.effective_size();
        let weight = group_weight(size);
        let own_join = group.first_own_join(&settings.accounts);
        for (user_id, joined) in &group.members {
            if own.contains(user_id) {
                continue;
            }
            let tally = tallies.entry(*user_id).or_default();
            tally.groups.push(*group_id);
            tally.overlap += weight;
            if size <= SMALL_GROUP {
                tally.small += 1;
            }
            tally.accounts.extend(sessions.iter().cloned());
            if let (Some(own_join), Some(joined)) = (own_join, joined) {
                let after = joined - own_join;
                if after > 0 && after <= follow_window {
                    tally.follows += 1;
                }
            }
        }
    }
    tallies
}

/// People who share groups with the selected accounts, highest score first. Whitelisted
/// people, deleted accounts, and (when set) contacts are left out; watched people are always
/// in.
pub fn suspects(index: &Index, settings: &Settings) -> Vec<Suspect> {
    let mut out = Vec::new();
    for (id, tally) in tallies(index, settings) {
        if settings.whitelist.contains(&id) {
            continue;
        }
        let Some(user) = index.users.get(&id) else {
            continue;
        };
        let watched = settings.watchlist.contains(&id);
        if !watched
            && (user.deleted
                || (settings.ignore_contacts && user.contact)
                || tally.groups.len() < settings.min_shared)
        {
            continue;
        }
        let mut reasons = vec![Reason::Groups {
            count: tally.groups.len(),
            small: tally.small,
        }];
        if tally.follows > 0 {
            reasons.push(Reason::Follows {
                count: tally.follows,
            });
        }
        if tally.accounts.len() > 1 {
            reasons.push(Reason::Accounts {
                count: tally.accounts.len(),
            });
        }
        if throwaway(user) {
            reasons.push(Reason::Throwaway);
        }
        if user.bot {
            reasons.push(Reason::Bot);
        }
        if !user.history.is_empty() {
            reasons.push(Reason::Renamed {
                count: user.history.len(),
            });
        }
        if watched {
            reasons.push(Reason::Watched);
        }
        out.push(Suspect {
            id,
            name: user.name.clone(),
            username: user.username.clone(),
            score: score(&tally, user),
            shared: tally.groups.len(),
            follows: tally.follows,
            accounts: tally.accounts.into_iter().collect(),
            watched,
            reasons,
        });
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then(b.shared.cmp(&a.shared)));
    out
}

/// Joins that came soon after a selected account joined the same group, newest first.
pub fn follows(index: &Index, settings: &Settings) -> Vec<Follow> {
    let own = own_ids(index);
    let window = settings.follow_hours as i64 * 3600;
    let mut out = Vec::new();
    for (group_id, group) in &index.groups {
        if group.status != GroupStatus::Ok || settings.excluded_groups.contains(group_id) {
            continue;
        }
        let Some(own_joined) = group.first_own_join(&settings.accounts) else {
            continue;
        };
        for (user_id, joined) in &group.members {
            let Some(joined) = joined else { continue };
            let after = joined - own_joined;
            if after <= 0
                || after > window
                || own.contains(user_id)
                || settings.whitelist.contains(user_id)
            {
                continue;
            }
            out.push(Follow {
                user_id: *user_id,
                name: index
                    .users
                    .get(user_id)
                    .map(|u| u.name.clone())
                    .unwrap_or_default(),
                group_id: *group_id,
                group: group.title.clone(),
                own_joined,
                joined: *joined,
                after,
            });
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.joined));
    out.truncate(MAX_FOLLOWS);
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct AccountPair {
    pub a: String,
    pub b: String,
    /// Groups both accounts are in: everyone there sees both.
    pub shared_groups: Vec<i64>,
    /// People who share groups with both accounts.
    pub shared_people: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Bridge {
    pub user_id: i64,
    pub name: String,
    pub username: Option<String>,
    /// Groups through which the person sees each account.
    pub accounts: BTreeMap<String, Vec<i64>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Links {
    pub pairs: Vec<AccountPair>,
    pub bridges: Vec<Bridge>,
}

/// How the selected accounts can be tied to each other: groups they share, and people who see
/// several of them.
pub fn links(index: &Index, settings: &Settings) -> Links {
    let own = own_ids(index);
    let mut seen: BTreeMap<i64, BTreeMap<String, Vec<i64>>> = BTreeMap::new();
    for (group_id, group) in &index.groups {
        if group.status != GroupStatus::Ok || settings.excluded_groups.contains(group_id) {
            continue;
        }
        let sessions = group
            .own
            .keys()
            .filter(|s| settings.accounts.contains(s))
            .collect::<Vec<_>>();
        for user_id in group.members.keys() {
            if own.contains(user_id) || settings.whitelist.contains(user_id) {
                continue;
            }
            let entry = seen.entry(*user_id).or_default();
            for session in &sessions {
                entry.entry((*session).clone()).or_default().push(*group_id);
            }
        }
    }
    let accounts = settings
        .accounts
        .iter()
        .filter(|s| index.accounts.contains_key(*s))
        .collect::<Vec<_>>();
    let mut pairs = Vec::new();
    for (i, a) in accounts.iter().enumerate() {
        for b in &accounts[i + 1..] {
            let shared_groups = index
                .groups
                .iter()
                .filter(|(_, g)| g.own.contains_key(*a) && g.own.contains_key(*b))
                .map(|(id, _)| *id)
                .collect();
            let shared_people = seen
                .values()
                .filter(|by| by.contains_key(*a) && by.contains_key(*b))
                .count();
            pairs.push(AccountPair {
                a: (*a).clone(),
                b: (*b).clone(),
                shared_groups,
                shared_people,
            });
        }
    }
    let mut bridges = seen
        .into_iter()
        .filter(|(_, by)| by.len() > 1)
        .map(|(user_id, by)| {
            let user = index.users.get(&user_id);
            Bridge {
                user_id,
                name: user.map(|u| u.name.clone()).unwrap_or_default(),
                username: user.and_then(|u| u.username.clone()),
                accounts: by,
            }
        })
        .collect::<Vec<_>>();
    bridges.sort_by(|a, b| {
        b.accounts
            .len()
            .cmp(&a.accounts.len())
            .then(a.name.cmp(&b.name))
    });
    bridges.truncate(1000);
    Links { pairs, bridges }
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupRow {
    pub id: i64,
    pub title: String,
    pub username: Option<String>,
    pub size: u64,
    pub read: usize,
    pub status: GroupStatus,
    pub error: Option<String>,
    pub accounts: Vec<String>,
    pub admin: bool,
    pub suspects: usize,
    pub follows: usize,
    pub excluded: bool,
}

/// Every indexed group with how many suspects (at or above the threshold) are in it.
pub fn groups(index: &Index, settings: &Settings, suspects: &[Suspect]) -> Vec<GroupRow> {
    let flagged = suspects
        .iter()
        .filter(|s| s.score >= settings.threshold)
        .map(|s| s.id)
        .collect::<BTreeSet<_>>();
    let follows = follows(index, settings);
    let mut rows = index
        .groups
        .iter()
        .map(|(id, group)| GroupRow {
            id: *id,
            title: group.title.clone(),
            username: group.username.clone(),
            size: group.size,
            read: group.members.len(),
            status: group.status,
            error: group.error.clone(),
            accounts: group.own.keys().cloned().collect(),
            admin: group.own.values().any(|o| o.admin),
            suspects: group.members.keys().filter(|u| flagged.contains(u)).count(),
            follows: follows.iter().filter(|f| f.group_id == *id).count(),
            excluded: settings.excluded_groups.contains(id),
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| {
        b.suspects
            .cmp(&a.suspects)
            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::super::index::{Account, Group, Own};
    use super::*;

    fn settings() -> Settings {
        Settings {
            accounts: vec!["a".into(), "b".into()],
            ..Settings::default()
        }
    }

    fn group(size: u64, own: &[(&str, i64)], members: &[(i64, Option<i64>)]) -> Group {
        Group {
            title: format!("g{size}"),
            size,
            own: own
                .iter()
                .map(|(s, joined)| {
                    (
                        s.to_string(),
                        Own {
                            joined: Some(*joined),
                            ..Own::default()
                        },
                    )
                })
                .collect(),
            members: members.iter().copied().collect(),
            ..Group::default()
        }
    }

    fn user(name: &str) -> User {
        User {
            name: name.into(),
            username: Some(name.to_lowercase()),
            photo: true,
            ..User::default()
        }
    }

    fn index() -> Index {
        let mut index = Index::default();
        index.accounts.insert(
            "a".into(),
            Account {
                user_id: 1,
                ..Account::default()
            },
        );
        index.accounts.insert(
            "b".into(),
            Account {
                user_id: 2,
                ..Account::default()
            },
        );
        let hour = 3600;
        // 10 follows into three small groups, an hour after account a each time.
        index.groups.insert(
            -100,
            group(
                20,
                &[("a", 1000)],
                &[(10, Some(1000 + hour)), (11, Some(10)), (1, Some(1000))],
            ),
        );
        index.groups.insert(
            -101,
            group(
                30,
                &[("a", 5000)],
                &[(10, Some(5000 + hour)), (11, Some(10))],
            ),
        );
        index.groups.insert(
            -102,
            group(25, &[("b", 9000)], &[(10, Some(9000 + 2 * hour))]),
        );
        // 12 shares two huge groups.
        index
            .groups
            .insert(-200, group(80_000, &[("a", 0)], &[(12, None), (11, None)]));
        index
            .groups
            .insert(-201, group(90_000, &[("a", 0)], &[(12, None)]));
        for (id, name) in [(10, "Stalker"), (11, "Neighbour"), (12, "Crowd")] {
            index.users.insert(id, user(name));
        }
        index
    }

    #[test]
    fn followers_in_small_groups_score_highest() {
        let list = suspects(&index(), &settings());
        let ids = list.iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids, vec![10, 11, 12]);
        let stalker = &list[0];
        assert_eq!(stalker.follows, 3);
        assert_eq!(stalker.accounts, vec!["a", "b"]);
        assert!(stalker.score > 90, "{}", stalker.score);
        assert!(
            list[2].score < 30,
            "big groups weigh little: {}",
            list[2].score
        );
        assert!(stalker.reasons.contains(&Reason::Accounts { count: 2 }));
        assert!(
            !list.iter().any(|s| s.id == 1),
            "own accounts are not suspects"
        );
    }

    #[test]
    fn whitelist_contacts_and_minimum_apply() {
        let mut idx = index();
        idx.users.get_mut(&11).unwrap().contact = true;
        let mut s = settings();
        s.whitelist = vec![10];
        let ids = suspects(&idx, &s).iter().map(|x| x.id).collect::<Vec<_>>();
        assert_eq!(ids, vec![12]);
        s.min_shared = 3;
        assert!(suspects(&idx, &s).is_empty());
        s.watchlist = vec![12];
        assert_eq!(suspects(&idx, &s)[0].reasons.last(), Some(&Reason::Watched));
    }

    #[test]
    fn follows_links_and_groups_report() {
        let idx = index();
        let s = settings();
        let list = follows(&idx, &s);
        assert_eq!(list.len(), 3);
        assert!(list.iter().all(|f| f.user_id == 10 && f.after <= 2 * 3600));

        let report = links(&idx, &s);
        assert_eq!(report.pairs.len(), 1);
        assert_eq!(report.pairs[0].shared_people, 1);
        assert!(report.pairs[0].shared_groups.is_empty());
        assert_eq!(report.bridges.len(), 1);
        assert_eq!(report.bridges[0].user_id, 10);

        let rows = groups(&idx, &s, &suspects(&idx, &s));
        assert_eq!(rows.len(), 5);
        assert!(rows[0].suspects >= 1);
        assert!(group_weight(20) > 3.0 * group_weight(80_000));
    }
}
