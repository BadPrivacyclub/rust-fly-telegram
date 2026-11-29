//! The member index Anti-stalk builds from the groups of the selected accounts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::telegram::StoredPeer;

/// Name changes kept per person.
const HISTORY_LIMIT: usize = 10;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Index {
    /// Unix time of the last finished scan.
    #[serde(default)]
    pub scanned_at: i64,
    /// Scanned accounts by session file.
    #[serde(default)]
    pub accounts: BTreeMap<String, Account>,
    /// Groups by Bot API chat id.
    #[serde(default)]
    pub groups: BTreeMap<i64, Group>,
    /// People seen in the groups, by user id.
    #[serde(default)]
    pub users: BTreeMap<i64, User>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    pub user_id: i64,
    pub name: String,
    pub scanned_at: i64,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GroupStatus {
    #[default]
    Ok,
    /// The admins hid the member list.
    Hidden,
    /// More members than the scan limit.
    TooLarge,
    Error,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Group {
    pub title: String,
    #[serde(default)]
    pub username: Option<String>,
    /// Members as Telegram counts them.
    pub size: u64,
    pub status: GroupStatus,
    #[serde(default)]
    pub error: Option<String>,
    pub scanned_at: i64,
    /// Own accounts in the group, by session file.
    #[serde(default)]
    pub own: BTreeMap<String, Own>,
    /// Other members and when they joined (Unix time), if Telegram tells.
    #[serde(default)]
    pub members: BTreeMap<i64, Option<i64>>,
}

impl Group {
    /// The size used for weights: what Telegram reports, or the members read.
    pub fn effective_size(&self) -> u64 {
        self.size
            .max(self.members.len() as u64 + self.own.len() as u64)
    }

    /// When the first selected account joined, if known.
    pub fn first_own_join(&self, accounts: &[String]) -> Option<i64> {
        self.own
            .iter()
            .filter(|(session, _)| accounts.contains(session))
            .filter_map(|(_, own)| own.joined)
            .min()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Own {
    #[serde(default)]
    pub joined: Option<i64>,
    /// Admin or creator, so members can be banned from this account.
    #[serde(default)]
    pub admin: bool,
    /// The group as this account reaches it.
    pub peer: StoredPeer,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct User {
    pub name: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub bot: bool,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub premium: bool,
    #[serde(default)]
    pub photo: bool,
    /// A contact of one of the selected accounts.
    #[serde(default)]
    pub contact: bool,
    pub first_seen: i64,
    pub last_seen: i64,
    /// Access hashes by session file, to block or ban from that account.
    #[serde(default)]
    pub hashes: BTreeMap<String, i64>,
    #[serde(default)]
    pub history: Vec<NameChange>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NameChange {
    pub at: i64,
    pub name: String,
    #[serde(default)]
    pub username: Option<String>,
}

impl User {
    /// Takes the latest details of the person and records a change of name or username.
    pub fn update_from(&mut self, newer: &User, now: i64) {
        if (self.name != newer.name || self.username != newer.username) && !self.name.is_empty() {
            self.history.push(NameChange {
                at: now,
                name: self.name.clone(),
                username: self.username.clone(),
            });
            if self.history.len() > HISTORY_LIMIT {
                let overflow = self.history.len() - HISTORY_LIMIT;
                self.history.drain(..overflow);
            }
        }
        self.name = newer.name.clone();
        self.username = newer.username.clone();
        self.bot = newer.bot;
        self.deleted = newer.deleted;
        self.premium = newer.premium;
        self.photo = newer.photo;
        self.contact |= newer.contact;
        self.last_seen = now;
        self.hashes
            .extend(newer.hashes.iter().map(|(k, v)| (k.clone(), *v)));
    }
}

impl Index {
    /// Removes what the given accounts contributed, before their fresh scan is merged in.
    pub fn forget_accounts(&mut self, sessions: &[String]) {
        for group in self.groups.values_mut() {
            group.own.retain(|session, _| !sessions.contains(session));
        }
        self.groups.retain(|_, group| !group.own.is_empty());
    }

    /// Drops people who are in none of the indexed groups any more.
    pub fn drop_strangers(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        for group in self.groups.values() {
            seen.extend(group.members.keys().copied());
        }
        self.users.retain(|id, _| seen.contains(id));
    }

    /// The groups a person is in, with their join time.
    pub fn groups_of(&self, user: i64) -> Vec<(i64, &Group, Option<i64>)> {
        self.groups
            .iter()
            .filter_map(|(id, group)| group.members.get(&user).map(|joined| (*id, group, *joined)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_changes_are_recorded() {
        let mut user = User {
            name: "Ann".into(),
            first_seen: 1,
            last_seen: 1,
            ..User::default()
        };
        let newer = User {
            name: "Anna".into(),
            username: Some("anna".into()),
            ..User::default()
        };
        user.update_from(&newer, 10);
        assert_eq!(user.name, "Anna");
        assert_eq!(user.history.len(), 1);
        assert_eq!(user.history[0].name, "Ann");
        user.update_from(&newer, 20);
        assert_eq!(user.history.len(), 1, "same name, no new entry");
        assert_eq!(user.last_seen, 20);
    }

    #[test]
    fn forgetting_an_account_drops_groups_only_it_was_in() {
        let mut index = Index::default();
        let own = |session: &str| (session.to_string(), Own::default());
        index.groups.insert(
            1,
            Group {
                own: [own("a"), own("b")].into(),
                ..Group::default()
            },
        );
        index.groups.insert(
            2,
            Group {
                own: [own("a")].into(),
                members: [(9, None)].into(),
                ..Group::default()
            },
        );
        index.users.insert(9, User::default());
        index.users.insert(10, User::default());
        index.forget_accounts(&["a".to_string()]);
        assert_eq!(index.groups.keys().copied().collect::<Vec<_>>(), vec![1]);
        index.drop_strangers();
        assert!(index.users.is_empty());
    }
}
