//! Who may call what.
//!
//! Every authenticated route is listed in [`RULES`] with the least role that
//! may call it. A route that is not listed is refused to everyone, admin
//! included, so a new endpoint cannot ship open by being left out: its first
//! request answers 403 and says why in the log.
//!
//! The split is by what a call can do, not by HTTP method. Container exec is a
//! WebSocket GET, the channel list hands out webhook URLs that are secrets in
//! themselves, and `/query` is a POST that only reads.

use serde::{Deserialize, Serialize};

/// What a paired device may do. Each role includes everything below it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, sqlx::Type,
)]
#[serde(rename_all = "lowercase")]
#[sqlx(rename_all = "lowercase")]
pub enum Role {
    /// Sees the host: metrics, alerts, events, inventories. Reads no logs and
    /// changes nothing.
    Viewer,
    /// Also reads logs and acts on the host as it is now: restarts a service,
    /// kills a process, silences an alert, confirms an action.
    Operator,
    /// Also decides who can reach the server and how it behaves, and runs
    /// arbitrary code: pairing, devices, alert rules, channels, config,
    /// container exec, shutdown.
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
            Role::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "viewer" => Some(Role::Viewer),
            "operator" => Some(Role::Operator),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

use Role::{Admin, Operator, Viewer};

/// `(method, route pattern as registered, least role)`. Patterns are the
/// router's own, `{param}` segments included, with the `/sse` and `/ws` nests
/// written out.
pub const RULES: &[(&str, &str, Role)] = &[
    // ----- the calling device itself -----
    ("GET", "/me", Viewer),
    ("DELETE", "/me", Viewer),
    ("POST", "/auth/logout", Viewer),
    ("PATCH", "/me/fcm-token", Viewer),
    ("POST", "/me/push-subscription", Viewer),
    ("DELETE", "/me/push-subscription", Viewer),
    // ----- access: who else can reach this server -----
    ("POST", "/auth/pair/open", Admin),
    ("GET", "/me/sessions", Admin),
    ("PATCH", "/me/sessions/{id}", Admin),
    ("DELETE", "/me/sessions/{id}", Admin),
    // ----- host -----
    ("GET", "/system/info", Viewer),
    ("GET", "/system/smart", Viewer),
    ("GET", "/summary", Viewer),
    ("POST", "/system/restart", Admin),
    ("POST", "/system/shutdown", Admin),
    // ----- runtime configuration -----
    ("GET", "/config", Viewer),
    ("GET", "/config/retention", Viewer),
    ("GET", "/config/resolutions", Viewer),
    ("PATCH", "/config", Admin),
    ("PATCH", "/config/retention", Admin),
    ("PATCH", "/config/resolutions/{name}", Admin),
    // ----- metrics -----
    ("GET", "/metrics/cpu", Viewer),
    ("GET", "/metrics/cpu/cores", Viewer),
    ("GET", "/metrics/memory", Viewer),
    ("GET", "/metrics/disk", Viewer),
    ("GET", "/metrics/disk/forecast", Viewer),
    ("GET", "/metrics/baseline", Viewer),
    ("GET", "/metrics/network", Viewer),
    ("GET", "/metrics/network/usage", Viewer),
    ("GET", "/metrics/docker/{container}", Viewer),
    ("GET", "/metrics/pressure/{resource}", Viewer),
    ("GET", "/metrics/components", Viewer),
    ("GET", "/metrics/batch", Viewer),
    ("GET", "/metrics/probe/{probe_name}/{metric_name}", Viewer),
    ("POST", "/query", Viewer),
    ("GET", "/sse/stats", Viewer),
    ("GET", "/sse/stats/cpu", Viewer),
    ("GET", "/sse/stats/memory", Viewer),
    ("GET", "/sse/stats/disk", Viewer),
    ("GET", "/sse/stats/network", Viewer),
    // ----- alerts -----
    ("GET", "/alerts", Viewer),
    ("GET", "/alerts/state", Viewer),
    ("GET", "/alerts/events", Viewer),
    ("GET", "/alerts/schema", Viewer),
    ("GET", "/alerts/{id}", Viewer),
    ("GET", "/alerts/{id}/events", Viewer),
    ("POST", "/alerts/{id}/silence", Operator),
    ("DELETE", "/alerts/{id}/silence", Operator),
    // Deleting a rule blinds the monitor without a trace on the timeline;
    // a silence is bounded and shows.
    ("POST", "/alerts", Admin),
    ("PUT", "/alerts/{id}", Admin),
    ("DELETE", "/alerts/{id}", Admin),
    // ----- alert actions -----
    ("GET", "/actions", Viewer),
    ("GET", "/actions/bindings", Viewer),
    ("GET", "/actions/bindings/{id}", Viewer),
    ("GET", "/alerts/{id}/actions", Viewer),
    // Runs carry the tail of a script's stdout and stderr.
    ("GET", "/actions/runs", Operator),
    ("GET", "/actions/runs/{id}", Operator),
    ("POST", "/actions/runs/{id}/confirm", Operator),
    ("POST", "/actions/runs/{id}/dismiss", Operator),
    // Running a binding an admin set up is remediation, like confirming one.
    ("POST", "/actions/bindings/{id}/run", Operator),
    ("POST", "/alerts/{id}/actions", Admin),
    ("PUT", "/actions/bindings/{id}", Admin),
    ("DELETE", "/actions/bindings/{id}", Admin),
    ("POST", "/actions/reload", Admin),
    // ----- events and incidents -----
    ("GET", "/events", Viewer),
    ("GET", "/incidents", Viewer),
    // A capture embeds recent journal errors.
    ("GET", "/incidents/{id}", Operator),
    ("POST", "/incidents/capture", Operator),
    // ----- logs -----
    ("GET", "/logs", Operator),
    ("GET", "/sse/services/{name}/logs", Operator),
    // ----- processes -----
    // Command lines carry secrets often enough (`--password=…`).
    ("GET", "/processes", Operator),
    ("DELETE", "/processes/{pid}", Operator),
    // ----- services, timers, cron -----
    ("GET", "/services", Viewer),
    ("GET", "/services/{name}", Viewer),
    ("GET", "/timers", Viewer),
    ("POST", "/services/{name}/start", Operator),
    ("POST", "/services/{name}/stop", Operator),
    ("POST", "/services/{name}/restart", Operator),
    ("POST", "/services/{name}/reload", Operator),
    // Crontab lines hold heartbeat ping URLs, and the slug is a credential.
    ("GET", "/cron", Operator),
    // Enabling and disabling change what the host does at boot, not now.
    ("PUT", "/services/{name}/enable", Admin),
    ("PUT", "/services/{name}/disable", Admin),
    ("PUT", "/timers/{name}/enable", Admin),
    ("PUT", "/timers/{name}/disable", Admin),
    // ----- probes -----
    ("GET", "/probes", Viewer),
    ("GET", "/probes/{name}", Viewer),
    ("GET", "/probes/{name}/history", Viewer),
    ("POST", "/probes/reload", Admin),
    // ----- heartbeats -----
    ("GET", "/heartbeats", Viewer),
    ("GET", "/heartbeats/{id}", Viewer),
    // Fail pings carry the job's output and the caller's address.
    ("GET", "/heartbeats/{id}/pings", Operator),
    ("POST", "/heartbeats/{id}/pause", Operator),
    ("DELETE", "/heartbeats/{id}/pause", Operator),
    ("POST", "/heartbeats", Admin),
    ("PUT", "/heartbeats/{id}", Admin),
    ("DELETE", "/heartbeats/{id}", Admin),
    ("POST", "/heartbeats/{id}/rotate-slug", Admin),
    // ----- notification channels -----
    // A webhook URL is often the secret itself, so even the list is admin.
    ("GET", "/notifications/channels", Admin),
    ("POST", "/notifications/channels", Admin),
    ("PUT", "/notifications/channels/{id}", Admin),
    ("DELETE", "/notifications/channels/{id}", Admin),
    ("POST", "/notifications/channels/{id}/test", Admin),
    // ----- assistant -----
    // Its tools read logs and Prometheus, and it records captures itself.
    ("POST", "/assistant", Operator),
    ("POST", "/assistant/stream", Operator),
    // ----- docker -----
    ("GET", "/docker/status", Viewer),
    ("GET", "/docker/containers", Viewer),
    ("GET", "/docker/containers/{id}/inspect", Viewer),
    ("GET", "/docker/containers/{id}/stats", Viewer),
    ("GET", "/docker/images", Viewer),
    ("GET", "/docker/containers/{id}/logs", Operator),
    ("GET", "/sse/docker/containers/{id}/logs/stream", Operator),
    ("POST", "/docker/containers/{id}/start", Operator),
    ("POST", "/docker/containers/{id}/stop", Operator),
    ("POST", "/docker/containers/{id}/restart", Operator),
    ("POST", "/docker/containers/{id}/pause", Operator),
    ("POST", "/docker/containers/{id}/unpause", Operator),
    ("DELETE", "/docker/containers/{id}", Admin),
    ("POST", "/docker/containers/prune", Admin),
    ("DELETE", "/docker/images/{id}", Admin),
    ("POST", "/docker/images/prune", Admin),
    ("GET", "/ws/docker/containers/{id}/exec", Admin),
];

/// The least role for a route, by its registered pattern. `None` means the
/// route is not listed and nobody may call it. HEAD is answered by the GET
/// handler, so it takes the GET rule.
pub fn required(method: &str, pattern: &str) -> Option<Role> {
    let method = if method == "HEAD" { "GET" } else { method };
    RULES
        .iter()
        .find(|(m, p, _)| *m == method && *p == pattern)
        .map(|(_, _, role)| *role)
}

/// Whether `role` may call the route behind `pattern`.
pub fn allows(role: Role, method: &str, pattern: &str) -> bool {
    required(method, pattern).is_some_and(|least| role >= least)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn each_route_has_one_rule() {
        let mut seen = HashSet::new();
        for (method, pattern, _) in RULES {
            assert!(
                seen.insert((method, pattern)),
                "{method} {pattern} is listed twice"
            );
        }
    }

    #[test]
    fn roles_are_ordered_from_least_to_most() {
        assert!(Role::Viewer < Role::Operator);
        assert!(Role::Operator < Role::Admin);
    }

    #[test]
    fn an_unlisted_route_needs_more_than_any_role() {
        assert_eq!(required("GET", "/nope"), None);
        assert!(!allows(Role::Admin, "GET", "/nope"));
        // Listed path, unlisted method.
        assert!(!allows(Role::Admin, "DELETE", "/summary"));
    }

    #[test]
    fn head_follows_get() {
        assert_eq!(required("HEAD", "/summary"), Some(Role::Viewer));
    }

    #[test]
    fn role_names_round_trip() {
        for role in [Role::Viewer, Role::Operator, Role::Admin] {
            assert_eq!(Role::parse(role.as_str()), Some(role));
        }
        assert_eq!(Role::parse("root"), None);
    }
}
