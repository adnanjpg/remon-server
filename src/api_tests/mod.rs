//! In-process HTTP integration tests.
//!
//! Each test builds a fully-wired [`AppState`] over a fresh in-memory SQLite
//! database (migrations applied) and drives the *real* REST router — auth
//! middleware, rate limiter, validation and all — through
//! [`tower::ServiceExt::oneshot`]. No TCP socket is opened, so the suite is
//! fast and order-independent: every `TestApp::spawn` is fully isolated.
//!
//! This is the integration tier of the test pyramid; the per-module `#[cfg]`
//! unit tests cover pure logic (parsing, expressions, filters) underneath.

mod access_api;
mod actions_api;
mod alert_resolver;
mod alert_window;
mod alerts_api;
mod assistant_api;
mod assistant_tools;
mod auth_flow;
mod baseline_api;
mod chart;
mod config_api;
mod dbbench;
mod disk_forecast_api;
mod events_api;
mod heartbeats_api;
mod history_row_budget;
mod incidents_api;
mod lifecycle_api;
mod logs_api;
mod network_usage_api;
mod probes_api;
mod process_api;
mod public;
mod push_api;
mod query_api;
mod query_plan_audit;
mod rollup_aggregate;
mod rollup_cursor;
mod screen_spec;
mod smart_api;
mod sse_shutdown;
mod summary_api;
mod window_api;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use serde_json::Value;
use tower::ServiceExt;

use crate::config::{ActionsConfig, AuthConfig, NotificationsConfig};
use crate::notify::NotificationManager;
use crate::state::{AppState, EffectiveConfig};

/// Install a test-only tracing subscriber once, before any test runs, so
/// `log::*` / `tracing::*` output stays visible under `cargo test`. Runs via
/// `ctor` at test-binary load; `try_init` keeps it idempotent.
#[ctor::ctor(unsafe)]
fn init_test_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("trace")),
        )
        .with_test_writer()
        .try_init();
}

/// A wired-up server under test: the router plus the shared [`AppState`], so
/// tests can both issue HTTP requests and inspect/seed internal state (e.g.
/// read the active pairing code the server only prints to its terminal).
pub struct TestApp {
    pub router: Router,
    pub state: Arc<AppState>,
}

impl TestApp {
    /// Build an isolated app backed by a fresh in-memory SQLite DB.
    ///
    /// `max_connections = 1` keeps the whole `:memory:` database on a single
    /// connection so migrations and every subsequent query see the same data.
    pub async fn spawn() -> TestApp {
        Self::spawn_with_assistant(crate::config::AssistantConfig::default()).await
    }

    /// Same as [`spawn`], but with an explicit assistant config. The live
    /// assistant smoke test (`assistant_api`, `#[ignore]`) uses this to inject
    /// a real provider key from the environment; every other test takes the
    /// default (no key → the endpoint is inert).
    pub async fn spawn_with_assistant(assistant_config: crate::config::AssistantConfig) -> TestApp {
        Self::build(
            "sqlite::memory:",
            1,
            assistant_config,
            ActionsConfig::default(),
        )
        .await
    }

    /// Same as [`spawn`], but with the action engine configured. Action tests
    /// use this to arm `auto` (off by default, as in production) or to shorten
    /// the proposal TTL.
    pub async fn spawn_with_actions(actions_config: ActionsConfig) -> TestApp {
        Self::build(
            "sqlite::memory:",
            1,
            crate::config::AssistantConfig::default(),
            actions_config,
        )
        .await
    }

    /// Same wiring over a caller-supplied database URL. The measurement suite
    /// (`dbbench`) uses this to get a *file-backed* database: WAL, checkpoints,
    /// page eviction and delete lock-hold do not exist on `:memory:`, and those
    /// are exactly what it measures.
    #[allow(dead_code)]
    pub async fn spawn_at(db_url: &str, max_connections: u32) -> TestApp {
        Self::build(
            db_url,
            max_connections,
            crate::config::AssistantConfig::default(),
            ActionsConfig::default(),
        )
        .await
    }

    async fn build(
        db_url: &str,
        max_connections: u32,
        assistant_config: crate::config::AssistantConfig,
        actions_config: ActionsConfig,
    ) -> TestApp {
        let db = crate::storage::Database::connect(db_url, max_connections)
            .await
            .expect("connect sqlite");
        db.migrate().await.expect("run migrations");

        let auth_config = AuthConfig {
            jwt_secret: "test-jwt-secret-at-least-32-chars-long-0123456789".to_string(),
            access_token_ttl_secs: 3600,
            refresh_token_ttl_secs: 2_592_000,
            pairing_code_ttl_secs: 300,
        };

        let effective_config = EffectiveConfig {
            server_name: "test-server".to_string(),
            rollup_tick_interval_ms: 60_000,
            retention_tick_interval_ms: 3_600_000,
        };

        let hardware = Arc::new(crate::services::system::get_hardware_info());
        let service_manager =
            crate::platform::services::factory::create(&crate::platform::init::detect()).await;
        let probe_registry = crate::probes::registry::new_registry();
        let action_registry = crate::actions::registry::new_registry();

        let notify = NotificationManager::new(db.pool().clone(), NotificationsConfig::default())
            .await
            .expect("notification manager");

        let (notify_queue, notify_rx) = crate::notify::worker::channel();
        let (ledger_queue, ledger_rx) = crate::services::events::ledger_channel();

        let state = Arc::new(AppState::new(
            db.pool().clone(),
            auth_config,
            assistant_config,
            0,
            effective_config,
            2000,
            5000,
            3000,
            1_800_000,
            #[cfg(feature = "docker")]
            false,
            hardware,
            service_manager,
            probe_registry,
            action_registry,
            actions_config,
            notify,
            notify_queue,
            ledger_queue,
        ));

        // Started like production: without it, dispatched notifications would
        // pile up unread and `notified` would never be raised, so a test could
        // pass against a delivery path that does not run.
        crate::notify::worker::spawn(
            notify_rx,
            Arc::clone(&state.notify),
            state.db.clone(),
            state.shutdown.subscribe(),
        );
        // Never signalled in tests: the writer stops when the last producer
        // drops, which is what happens when the harness is torn down.
        let (_ledger_flush, ledger_flush_rx) = tokio::sync::watch::channel(false);
        crate::services::events::spawn_ledger_writer(ledger_rx, state.clone(), ledger_flush_rx);

        // Mirror `build_app`: the assistant lives outside `create_routes`
        // (it gets a longer timeout there), so mount it here too — with the
        // same auth middleware — or the `/assistant` route tests 404. SSE
        // and WebSocket routes are likewise separate nests in the real app.
        let assistant = crate::routes::rest::create_assistant_routes().layer(
            axum::middleware::from_fn_with_state(state.clone(), crate::middleware::auth_middleware),
        );
        let router = crate::routes::rest::create_routes(state.clone())
            .merge(assistant)
            .nest("/sse", crate::routes::sse::create_routes(state.clone()))
            .nest("/ws", crate::routes::ws::create_routes(state.clone()))
            .with_state(state.clone());
        TestApp { router, state }
    }

    /// Fire one request through the router. Returns the status and the parsed
    /// JSON body (`Value::Null` when the body is empty or not JSON).
    ///
    /// A stable loopback `ConnectInfo` is always attached: both the auth
    /// rate-limiter (`ClientIpKeyExtractor`) and the login handler read the
    /// client IP from it, and a missing extension would 500 those routes.
    pub async fn request(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let req_body = match &body {
            Some(v) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = builder.body(req_body).expect("build request");
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));

        let resp = self
            .router
            .clone()
            .oneshot(req)
            .await
            .expect("router oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("collect body");
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, json)
    }

    /// Run the full pairing → login flow and return a valid access token.
    ///
    /// Two calls hit the rate-limited anonymous subrouter (burst 5), so a
    /// single `pair_and_login` per test stays well within budget.
    pub async fn pair_and_login(&self) -> String {
        // What `remon-server pair` does on the host.
        let code =
            crate::auth::pairing::open(&self.state.db, 300, crate::auth::policy::Role::Admin)
                .await
                .expect("open pairing window")
                .code;

        let (st, body) = self
            .request(
                "POST",
                "/auth/pair/complete",
                None,
                Some(serde_json::json!({
                    "pairing_code": code,
                    "device_name": "integration-test",
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "pair/complete should succeed: {body}");
        let device_id = body["device_id"].as_str().expect("device_id").to_string();
        let device_token = body["device_token"]
            .as_str()
            .expect("device_token")
            .to_string();

        let (st, body) = self
            .request(
                "POST",
                "/auth/login",
                None,
                Some(serde_json::json!({
                    "device_id": device_id,
                    "device_token": device_token,
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "login should succeed: {body}");
        body["access_token"]
            .as_str()
            .expect("access_token")
            .to_string()
    }

    /// Pair a device of `role` and return an access token for it, without
    /// going through the rate-limited anonymous routes, so a test can hold
    /// one per role. Returns `(device_id, access_token)`.
    pub async fn device_with_role(&self, role: crate::auth::policy::Role) -> (String, String) {
        let id = uuid::Uuid::new_v4().to_string();
        let repo = crate::storage::repositories::DeviceRepository::new(self.state.db.clone());
        repo.create(&crate::models::auth::StoredDevice {
            id: id.clone(),
            name: format!("{role}-device"),
            token_hash: crate::auth::service::AuthService::hash_token("unused").unwrap(),
            last_ip: None,
            last_seen: 0,
            created_at: 0,
            is_active: true,
            role,
        })
        .await
        .expect("create device");
        let tokens = crate::auth::service::AuthService::new(self.state.auth_config.clone())
            .create_tokens(&id)
            .expect("sign tokens");
        repo.replace_session_pair(&id, &tokens)
            .await
            .expect("store sessions");
        (id, tokens.access_token)
    }
}
