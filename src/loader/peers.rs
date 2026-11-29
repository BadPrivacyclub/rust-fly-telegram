//! Users seen in incoming messages, by account, so a module can name a user by id. Telegram
//! needs the access hash of a user to restrict them, and an id alone does not carry it.

use std::collections::HashMap;
use std::sync::Mutex;

use grammers_session::types::PeerRef;

use crate::telegram::StoredPeer;

/// Users kept per account; the oldest half is dropped when the limit is reached.
const LIMIT: usize = 20_000;

#[derive(Default)]
pub struct PeerCache {
    peers: Mutex<HashMap<String, HashMap<i64, StoredPeer>>>,
}

impl PeerCache {
    pub fn remember(&self, account: &str, peer: PeerRef) {
        let id = peer.id.bot_api_dialog_id();
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        let known = peers.entry(account.to_string()).or_default();
        if known.len() >= LIMIT && !known.contains_key(&id) {
            let drop = known.keys().take(LIMIT / 2).copied().collect::<Vec<_>>();
            for key in drop {
                known.remove(&key);
            }
        }
        known.insert(id, StoredPeer::from_ref(peer));
    }

    pub fn get(&self, account: &str, id: i64) -> Option<PeerRef> {
        let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        peers.get(account)?.get(&id)?.to_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_session::types::{PeerAuth, PeerId};

    #[test]
    fn users_are_kept_per_account() {
        let cache = PeerCache::default();
        let peer = PeerRef {
            id: PeerId::user(42).unwrap(),
            auth: PeerAuth::from_hash(7),
        };
        cache.remember("a.session", peer);
        assert_eq!(cache.get("a.session", 42), Some(peer));
        assert!(cache.get("b.session", 42).is_none());
        assert!(cache.get("a.session", 43).is_none());
    }
}
