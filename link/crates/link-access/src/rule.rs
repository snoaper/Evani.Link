//! Who may use the introductions server (BUILD-PLAN M11a, D8; SPEC 6.2 "Premium
//! only").
//!
//! Three rules, picked by the operator:
//!
//! - [`Rule::Everyone`]: test mode. Every computer is let in. Only for loopback
//!   tests and a private test relay; `deploy.sh` refuses it unless told it is a test.
//! - [`Rule::AllowFile`]: the preview rule. Only device keys on the allow file are let
//!   in. Preview agents' keys are added to the file when they register (see
//!   `link/hints/deploy.md`, "Letting computers in").
//! - [`Rule::AccountService`]: the real rule, a stub until the Evani account service
//!   can answer "does this key belong to a Premium account?" (D8, SPEC 13 item 4).
//!   Until then it turns every computer away, so it fails closed.

use std::{sync::Arc, time::Duration};

use crate::{allow_file::AllowFile, cache::DecisionCache, key::DeviceKey};

/// The rule in force.
#[derive(Debug, Clone)]
pub enum Rule {
    /// Test mode: everyone is let in.
    Everyone,
    /// Only keys on the allow file are let in.
    AllowFile(Arc<AllowFile>),
    /// Ask the account service (stub: turns everyone away).
    AccountService(AccountService),
}

impl Rule {
    /// The rule's name as used on the command line.
    pub fn name(&self) -> &'static str {
        match self {
            Rule::Everyone => "everyone",
            Rule::AllowFile(_) => "allow-file",
            Rule::AccountService(_) => "account-service",
        }
    }
}

/// The answer for one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Let it use the relay.
    Allow,
    /// Turn it away, and why (never sent to the relay: it only reads `true`/`false`).
    Deny(DenyReason),
}

impl Decision {
    /// True for [`Decision::Allow`].
    pub fn is_allow(&self) -> bool {
        matches!(self, Decision::Allow)
    }
}

/// Why a key was turned away. Kept for counters and debug logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyReason {
    /// Not on the allow file.
    NotOnAllowList,
    /// The account service said the key has no Premium account.
    NotPremium,
    /// The account service could not be asked (or is not built yet). Fails closed.
    AccountServiceUnavailable,
}

/// The account-service rule (D8). A stub: the request format is not agreed yet, so
/// every key is turned away. The cache in front of it is real, so swapping in the
/// lookup later changes only [`AccountService::lookup`].
#[derive(Debug, Clone)]
pub struct AccountService {
    url: String,
    timeout: Duration,
    cache: Arc<DecisionCache>,
}

impl AccountService {
    /// Longest wait for the account service before turning the computer away. The
    /// relay itself waits without a limit (iroh-relay 1.4.1 builds its HTTP client
    /// with no timeout), so this side must answer quickly.
    pub const TIMEOUT: Duration = Duration::from_secs(2);

    /// A rule that asks `url`, caching answers for `cache_ttl` ("let in") and a fifth
    /// of it ("turned away", so a new Premium purchase is seen quickly).
    pub fn new(url: String, cache_ttl: Duration) -> Self {
        AccountService {
            url,
            timeout: Self::TIMEOUT,
            cache: Arc::new(DecisionCache::new(cache_ttl, cache_ttl / 5)),
        }
    }

    /// The account service address from the configuration.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The decision cache (for tests and counters).
    pub fn cache(&self) -> &DecisionCache {
        &self.cache
    }

    async fn decide(&self, key: &DeviceKey) -> Decision {
        if let Some(allowed) = self.cache.get(key) {
            return if allowed {
                Decision::Allow
            } else {
                Decision::Deny(DenyReason::NotPremium)
            };
        }
        match tokio::time::timeout(self.timeout, self.lookup(key)).await {
            Ok(Ok(premium)) => {
                self.cache.put(*key, premium);
                if premium {
                    Decision::Allow
                } else {
                    Decision::Deny(DenyReason::NotPremium)
                }
            }
            // Not cached: the next attempt asks again.
            Ok(Err(_)) | Err(_) => Decision::Deny(DenyReason::AccountServiceUnavailable),
        }
    }

    /// Asks the account service whether `key` belongs to a Premium account.
    ///
    /// Stub (D8): the account service has no such endpoint yet, so this always
    /// reports it as unavailable. The real version POSTs the key to [`Self::url`]
    /// and reads a signed yes/no; see `link/docs/milestones/M11a.md`.
    async fn lookup(&self, _key: &DeviceKey) -> Result<bool, AccountServiceError> {
        Err(AccountServiceError::NotBuiltYet)
    }
}

/// Why the account service could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountServiceError {
    #[error(
        "The account service cannot answer this check yet (BUILD-PLAN D8), so every computer is turned away."
    )]
    NotBuiltYet,
}

/// Applies a rule to one key.
pub async fn decide(rule: &Rule, key: &DeviceKey) -> Decision {
    match rule {
        Rule::Everyone => Decision::Allow,
        Rule::AllowFile(file) => {
            if file.contains(key) {
                Decision::Allow
            } else {
                Decision::Deny(DenyReason::NotOnAllowList)
            }
        }
        Rule::AccountService(service) => service.decide(key).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b";
    const B: &str = "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35";

    #[tokio::test]
    async fn everyone_lets_everyone_in() {
        let k = DeviceKey::parse(A).unwrap();
        assert_eq!(decide(&Rule::Everyone, &k).await, Decision::Allow);
    }

    #[tokio::test]
    async fn allow_file_lets_in_only_listed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("allow.txt");
        std::fs::write(&path, format!("{A}\n")).unwrap();
        let rule = Rule::AllowFile(Arc::new(AllowFile::open(&path).unwrap()));
        let a = DeviceKey::parse(A).unwrap();
        let b = DeviceKey::parse(B).unwrap();
        assert_eq!(decide(&rule, &a).await, Decision::Allow);
        assert_eq!(
            decide(&rule, &b).await,
            Decision::Deny(DenyReason::NotOnAllowList)
        );
    }

    #[tokio::test]
    async fn account_service_stub_fails_closed_and_caches_nothing() {
        let svc = AccountService::new(
            "https://accounts.invalid/relay".into(),
            Duration::from_secs(60),
        );
        let rule = Rule::AccountService(svc.clone());
        let a = DeviceKey::parse(A).unwrap();
        assert_eq!(
            decide(&rule, &a).await,
            Decision::Deny(DenyReason::AccountServiceUnavailable)
        );
        // An unavailable answer is not cached, so the real service is asked next time.
        assert!(svc.cache().is_empty());
        assert_eq!(svc.url(), "https://accounts.invalid/relay");
    }
}
