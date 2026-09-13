//! In-memory presence, owned by a single event loop on each backend instance.
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
};

use community_server_shared::backend::{BackendId, BackendMembership, BackendToCommunity};
use ddnet_accounts_types::account_id::AccountId;

#[derive(Default)]
struct Peer {
    online: HashSet<AccountId>,
    subscriptions: HashSet<AccountId>,
}

pub struct State<P> {
    id: BackendId,
    membership: BackendMembership,
    peers: HashMap<P, Peer>,
    online: HashMap<AccountId, usize>,
    subscribers: HashMap<AccountId, HashSet<P>>,
}

impl<P: Copy + Eq + Hash> State<P> {
    pub fn new(id: BackendId, membership: BackendMembership) -> anyhow::Result<Self> {
        anyhow::ensure!(
            membership.ids.contains(&id),
            "backend ID is absent from membership"
        );
        Ok(Self {
            id,
            membership,
            peers: HashMap::new(),
            online: HashMap::new(),
            subscribers: HashMap::new(),
        })
    }

    pub fn connect(&mut self, peer: P) {
        self.peers.entry(peer).or_default();
    }

    pub fn contains(&self, peer: P) -> bool {
        self.peers.contains_key(&peer)
    }

    fn check_owner(&self, account_id: AccountId) -> Result<(), BackendToCommunity> {
        let owner = self.membership.owner(account_id).unwrap();
        if owner == self.id {
            Ok(())
        } else {
            Err(BackendToCommunity::WrongOwner { account_id, owner })
        }
    }

    fn notify(
        &self,
        account_id: AccountId,
        online: bool,
        send: &mut impl FnMut(P, BackendToCommunity),
    ) {
        if let Some(peers) = self.subscribers.get(&account_id) {
            for &peer in peers {
                send(peer, BackendToCommunity::Online { account_id, online });
            }
        }
    }

    pub fn set_online(
        &mut self,
        peer: P,
        account_id: AccountId,
        online: bool,
        mut send: impl FnMut(P, BackendToCommunity),
    ) {
        if !self.contains(peer) {
            return;
        }
        if let Err(message) = self.check_owner(account_id) {
            send(peer, message);
            return;
        }
        let accounts = &mut self.peers.get_mut(&peer).unwrap().online;
        if online && accounts.insert(account_id) {
            let count = self.online.entry(account_id).or_default();
            *count += 1;
            if *count == 1 {
                self.notify(account_id, true, &mut send);
            }
        } else if !online && accounts.remove(&account_id) {
            self.remove_online(account_id, &mut send);
        }
    }

    fn remove_online(
        &mut self,
        account_id: AccountId,
        send: &mut impl FnMut(P, BackendToCommunity),
    ) {
        let count = self.online.get_mut(&account_id).unwrap();
        *count -= 1;
        if *count == 0 {
            self.online.remove(&account_id);
            self.notify(account_id, false, send);
        }
    }

    pub fn subscribe(
        &mut self,
        peer: P,
        account_id: AccountId,
        mut send: impl FnMut(P, BackendToCommunity),
    ) {
        if !self.contains(peer) {
            return;
        }
        if let Err(message) = self.check_owner(account_id) {
            send(peer, message);
            return;
        }
        self.peers
            .get_mut(&peer)
            .unwrap()
            .subscriptions
            .insert(account_id);
        self.subscribers.entry(account_id).or_default().insert(peer);
        send(
            peer,
            BackendToCommunity::Online {
                account_id,
                online: self.online.contains_key(&account_id),
            },
        );
    }

    pub fn unsubscribe(&mut self, peer: P, account_id: AccountId) {
        if let Some(state) = self.peers.get_mut(&peer) {
            state.subscriptions.remove(&account_id);
        }
        self.remove_subscription(peer, account_id);
    }

    fn remove_subscription(&mut self, peer: P, account_id: AccountId) {
        if let Some(peers) = self.subscribers.get_mut(&account_id) {
            peers.remove(&peer);
            if peers.is_empty() {
                self.subscribers.remove(&account_id);
            }
        }
    }

    /// Only visits this peer's accounts/subscriptions, not the whole shard.
    /// Another peer reporting the same account online keeps it online.
    pub fn disconnect(&mut self, peer: P, mut send: impl FnMut(P, BackendToCommunity)) {
        if let Some(state) = self.peers.remove(&peer) {
            for account in state.subscriptions {
                self.remove_subscription(peer, account);
            }
            for account in state.online {
                self.remove_online(account, &mut send);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriptions_sessions_and_disconnect_cleanup() {
        let mut state = State::new(1, BackendMembership { ids: [1].into() }).unwrap();
        for peer in [1, 2, 3] {
            state.connect(peer);
        }
        let mut events = Vec::new();
        state.subscribe(3, 42, |p, m| events.push((p, m)));
        assert_eq!(
            events.pop(),
            Some((
                3,
                BackendToCommunity::Online {
                    account_id: 42,
                    online: false
                }
            ))
        );
        state.subscribe(3, 42, |_, _| {});
        state.set_online(1, 42, true, |p, m| events.push((p, m)));
        state.set_online(1, 42, true, |p, m| events.push((p, m)));
        state.set_online(2, 42, true, |p, m| events.push((p, m)));
        assert_eq!(events.len(), 1);
        events.clear();
        state.disconnect(1, |p, m| events.push((p, m)));
        assert!(events.is_empty());
        state.set_online(1, 42, false, |p, m| events.push((p, m)));
        state.disconnect(2, |p, m| events.push((p, m)));
        assert_eq!(
            events,
            [(
                3,
                BackendToCommunity::Online {
                    account_id: 42,
                    online: false
                }
            )]
        );
        state.disconnect(3, |_, _| panic!("disconnected peer received notification"));
        assert!(state.online.is_empty());
        assert!(state.subscribers.is_empty());
        assert!(state.peers.is_empty());
    }

    #[test]
    fn wrong_shard_does_not_store_presence_or_subscriptions() {
        let membership = BackendMembership { ids: [1, 2].into() };
        let account = (0..100)
            .find(|&id| membership.owner(id) == Some(2))
            .unwrap();
        let mut state = State::new(1, membership).unwrap();
        state.connect(1);
        let mut events = Vec::new();
        state.set_online(1, account, true, |_, m| events.push(m));
        state.subscribe(1, account, |_, m| events.push(m));
        assert_eq!(
            events,
            vec![
                BackendToCommunity::WrongOwner {
                    account_id: account,
                    owner: 2
                };
                2
            ]
        );
        assert!(state.online.is_empty());
        assert!(state.subscribers.is_empty());
    }

    #[test]
    fn unsubscribe_stops_updates_and_duplicate_offline_is_harmless() {
        let mut state = State::new(1, BackendMembership { ids: [1].into() }).unwrap();
        state.connect(1);
        state.subscribe(1, 42, |_, _| {});
        state.unsubscribe(1, 42);
        state.unsubscribe(1, 42);
        for online in [false, true, false, false] {
            state.set_online(1, 42, online, |_, _| panic!("unexpected update"));
        }
        assert!(state.online.is_empty());
        assert!(state.subscribers.is_empty());
    }
}
