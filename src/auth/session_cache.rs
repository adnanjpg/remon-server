//! Process-local positive cache over the `sessions` table.
//!
//! The auth middleware confirms every request's jti against `sessions` to
//! enforce revocation. That lookup is a µs-scale PK probe, but it borrows a
//! connection from the same pool as metrics-history scans and collector
//! writes — under load an auth check queues behind whatever slow query holds
//! the last free connection. Caching confirmed jtis keeps the hot path
//! in-memory and decouples request latency from DB contention.
//!
//! Correctness contract:
//! - Only *positive* lookups are cached. A jti minted by a concurrent
//!   refresh must authenticate on its first use, so "not found" is never
//!   remembered.
//! - Revocation paths evict explicitly: logout evicts its own jti; refresh
//!   rotation and device revocation clear the whole map (device deletes
//!   cascade to `sessions` inside SQLite, so there is no per-jti signal to
//!   hook — and the map is a handful of entries, wholesale is fine).
//! - Each entry also holds the device's role, so a role change clears the
//!   map the same way a revocation does.
//! - Entries lapse after [`TTL`] regardless, so a write path that forgets
//!   to evict stretches revocation, or an old role, by at most TTL, never by
//!   the full access-token lifetime.
//! - Token expiry needs no handling here: JWT `exp` is verified before the
//!   cache is consulted, and only `typ == "access"` tokens reach it.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use crate::auth::policy::Role;

/// Upper bound on revocation staleness should an eviction path be missed.
const TTL: Duration = Duration::from_secs(60);

/// Insert-time prune threshold. Rotated-out jtis are usually removed by the
/// `clear()` on refresh, but login-minted ones linger; pruning on growth
/// keeps the map bounded without a sweeper task.
const PRUNE_LEN: usize = 128;

pub struct SessionCache {
    ttl: Duration,
    /// jti → when it was last confirmed against the DB, and its device's
    /// role then. Guarded by a std (not tokio) lock: the critical sections
    /// are pure map operations and never held across an await.
    entries: RwLock<HashMap<String, (Instant, Role)>>,
}

impl SessionCache {
    pub fn new() -> Self {
        Self::with_ttl(TTL)
    }

    fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// The device role for `jti`, if it was confirmed against the DB less
    /// than TTL ago.
    pub fn check(&self, jti: &str) -> Option<Role> {
        self.entries
            .read()
            .expect("session cache lock poisoned")
            .get(jti)
            .filter(|(confirmed, _)| confirmed.elapsed() < self.ttl)
            .map(|(_, role)| *role)
    }

    /// Record a DB-confirmed jti and its device's role.
    pub fn insert(&self, jti: &str, role: Role) {
        let mut entries = self.entries.write().expect("session cache lock poisoned");
        if entries.len() >= PRUNE_LEN {
            let ttl = self.ttl;
            entries.retain(|_, (confirmed, _)| confirmed.elapsed() < ttl);
        }
        entries.insert(jti.to_string(), (Instant::now(), role));
    }

    /// Drop a single jti (logout).
    pub fn evict(&self, jti: &str) {
        self.entries
            .write()
            .expect("session cache lock poisoned")
            .remove(jti);
    }

    /// Drop everything (refresh rotation, device revocation, role change).
    pub fn clear(&self) {
        self.entries
            .write()
            .expect("session cache lock poisoned")
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miss_until_inserted_then_hit() {
        let cache = SessionCache::new();
        assert!(cache.check("a").is_none());
        cache.insert("a", Role::Viewer);
        assert!(cache.check("a").is_some());
        assert!(cache.check("b").is_none());
    }

    #[test]
    fn a_hit_returns_the_role_it_was_confirmed_with() {
        let cache = SessionCache::new();
        cache.insert("a", Role::Operator);
        assert_eq!(cache.check("a"), Some(Role::Operator));
    }

    #[test]
    fn entries_lapse_after_ttl() {
        let cache = SessionCache::with_ttl(Duration::ZERO);
        cache.insert("a", Role::Viewer);
        assert!(cache.check("a").is_none());
    }

    #[test]
    fn evict_drops_only_the_given_jti() {
        let cache = SessionCache::new();
        cache.insert("a", Role::Viewer);
        cache.insert("b", Role::Viewer);
        cache.evict("a");
        assert!(cache.check("a").is_none());
        assert!(cache.check("b").is_some());
    }

    #[test]
    fn clear_drops_everything() {
        let cache = SessionCache::new();
        cache.insert("a", Role::Viewer);
        cache.insert("b", Role::Viewer);
        cache.clear();
        assert!(cache.check("a").is_none());
        assert!(cache.check("b").is_none());
    }

    #[test]
    fn insert_prunes_lapsed_entries_past_threshold() {
        let cache = SessionCache::with_ttl(Duration::ZERO);
        for i in 0..PRUNE_LEN {
            cache.insert(&format!("jti-{i}"), Role::Viewer);
        }
        cache.insert("fresh", Role::Viewer);
        let len = cache.entries.read().unwrap().len();
        assert_eq!(len, 1, "stale entries should have been pruned on insert");
    }
}
