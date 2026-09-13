//! Shared discovery, account ownership and community-to-backend protocol.
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
};

use base::hash::{Hash, generate_hash_for_multi};
use ddnet_accounts_types::account_id::AccountId;
use serde::{Deserialize, Serialize};

pub type BackendId = u64;

/// Membership is configured, not inferred from currently reachable instances.
/// All peers must use the same membership; live membership changes are not supported yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendMembership {
    pub ids: BTreeSet<BackendId>,
}

impl BackendMembership {
    /// Rendezvous hashing with a stable hash and an explicit tie-breaker.
    pub fn owner(&self, account_id: AccountId) -> Option<BackendId> {
        self.ids.iter().copied().max_by_key(|id| {
            (
                generate_hash_for_multi(&[
                    b"community-backend-owner-v1",
                    &account_id.to_le_bytes(),
                    &id.to_le_bytes(),
                ]),
                *id,
            )
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendServerInfo {
    pub addr: SocketAddr,
    pub cert_hash: Hash,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackendInfo {
    pub membership: BackendMembership,
    pub servers: BTreeMap<BackendId, BackendServerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterBackend {
    pub password: String,
    pub id: BackendId,
    pub membership: BackendMembership,
    pub port: u16,
    pub cert_hash: Hash,
}

/// Use bincode's standard configuration on the network's global reliable ordered channel.
/// Only trusted community servers may use this protocol, never end-user clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CommunityToBackend {
    /// First message on each connection. The membership must match exactly.
    Authenticate {
        password: String,
        membership: BackendMembership,
    },
    /// Each community server aggregates its local sessions into one flag per account.
    SetOnline {
        account_id: AccountId,
        online: bool,
    },
    /// Idempotent per connection; immediately returns the current online flag.
    Subscribe {
        account_id: AccountId,
    },
    Unsubscribe {
        account_id: AccountId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendToCommunity {
    Ready {
        id: BackendId,
    },
    Online {
        account_id: AccountId,
        online: bool,
    },
    WrongOwner {
        account_id: AccountId,
        owner: BackendId,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_is_stable_and_spread_across_sequential_accounts() {
        let membership = BackendMembership {
            ids: [1, 2, 3, 4].into(),
        };
        let reversed = BackendMembership {
            ids: [4, 3, 2, 1].into(),
        };
        let mut counts = BTreeMap::<_, usize>::new();
        for account in 0..10_000 {
            let owner = membership.owner(account).unwrap();
            assert_eq!(Some(owner), reversed.owner(account));
            *counts.entry(owner).or_default() += 1;
        }
        assert_eq!(counts.len(), 4);
        assert!(counts.values().all(|count| (2000..3000).contains(count)));
    }

    #[test]
    fn adding_a_backend_only_moves_accounts_to_that_backend() {
        let before = BackendMembership {
            ids: [1, 2, 3].into(),
        };
        let after = BackendMembership {
            ids: [1, 2, 3, 4].into(),
        };
        for account in 0..1000 {
            assert!(
                after.owner(account) == before.owner(account) || after.owner(account) == Some(4)
            );
        }
        assert_eq!(BackendMembership::default().owner(1), None);
    }
}
