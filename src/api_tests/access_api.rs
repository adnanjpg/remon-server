//! Authorization: every rule in `auth::policy` held to by the middleware on
//! the real router, and the ways a device's role is set and changed.

use std::net::SocketAddr;

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::TestApp;
use crate::auth::policy::{RULES, Role};

/// A concrete path for a rule's pattern, every `{param}` filled with `x`.
fn concrete(pattern: &str) -> String {
    pattern
        .split('/')
        .map(|seg| if seg.starts_with('{') { "x" } else { seg })
        .collect::<Vec<_>>()
        .join("/")
}

/// Docker routes are compiled out without the feature; the docker metrics
/// history is not one of them.
fn mounted(path: &str) -> bool {
    cfg!(feature = "docker") || !path.contains("docker/") || path.starts_with("/metrics/docker/")
}

/// One request with a bearer token and no body. The body is read only when
/// it is JSON: an SSE route answers 200 and then streams forever.
async fn send(router: &Router, method: &str, path: &str, token: &str) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("build request");
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let resp = router.clone().oneshot(req).await.expect("router oneshot");
    let status = resp.status();
    let is_json = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v == "application/json");
    let body = if is_json {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("collect body");
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    (status, body)
}

#[tokio::test]
async fn a_role_below_the_rule_is_refused_on_every_route() {
    let app = TestApp::spawn().await;
    let (_, viewer) = app.device_with_role(Role::Viewer).await;
    let (_, operator) = app.device_with_role(Role::Operator).await;

    for &(method, pattern, least) in RULES {
        let path = concrete(pattern);
        if !mounted(&path) {
            continue;
        }
        let below: &[&str] = match least {
            Role::Viewer => &[],
            Role::Operator => &[viewer.as_str()],
            Role::Admin => &[viewer.as_str(), operator.as_str()],
        };
        for token in below {
            let (st, body) = send(&app.router, method, &path, token).await;
            // A ROLE_REQUIRED answer also proves the route is mounted: an
            // unmatched path never reaches the policy and answers 404.
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {pattern}: {body}");
            assert_eq!(body["error"]["code"], "ROLE_REQUIRED", "{method} {pattern}");
            assert_eq!(
                body["error"]["required_role"],
                least.as_str(),
                "{method} {pattern}"
            );
        }
    }
}

#[tokio::test]
async fn a_viewer_reaches_every_viewer_route() {
    let app = TestApp::spawn().await;
    let (_, viewer) = app.device_with_role(Role::Viewer).await;

    for &(method, pattern, least) in RULES {
        let path = concrete(pattern);
        // These two end the session the loop runs on; tested on their own.
        let ends_session = matches!(
            (method, pattern),
            ("DELETE", "/me") | ("POST", "/auth/logout")
        );
        if least != Role::Viewer || !mounted(&path) || ends_session {
            continue;
        }
        let (st, body) = send(&app.router, method, &path, &viewer).await;
        // The handler ran: whatever it made of an empty request and an `x`
        // id, it was not the policy refusing or the router finding nothing.
        assert_ne!(st, StatusCode::UNAUTHORIZED, "{method} {pattern}: {body}");
        assert_ne!(st, StatusCode::FORBIDDEN, "{method} {pattern}: {body}");
        assert_ne!(st, StatusCode::METHOD_NOT_ALLOWED, "{method} {pattern}");
        assert!(
            !(st == StatusCode::NOT_FOUND && body.is_null()),
            "{method} {pattern} is not mounted"
        );
    }
}

#[tokio::test]
async fn each_role_reaches_what_it_should() {
    let app = TestApp::spawn().await;
    let (_, viewer) = app.device_with_role(Role::Viewer).await;
    let (_, operator) = app.device_with_role(Role::Operator).await;
    let (_, admin) = app.device_with_role(Role::Admin).await;

    let (st, _) = app.request("GET", "/summary", Some(&viewer), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = app.request("GET", "/logs", Some(&operator), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = app
        .request("GET", "/notifications/channels", Some(&admin), None)
        .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn a_route_without_a_rule_is_refused_even_to_an_admin() {
    let app = TestApp::spawn().await;
    let (_, admin) = app.device_with_role(Role::Admin).await;
    let router = Router::new()
        .route("/unlisted", axum::routing::get(|| async { "reached" }))
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            crate::middleware::auth_middleware,
        ))
        .with_state(app.state.clone());

    let (st, body) = send(&router, "GET", "/unlisted", &admin).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "FORBIDDEN");
}

#[tokio::test]
async fn me_reports_the_callers_role() {
    let app = TestApp::spawn().await;
    let (id, operator) = app.device_with_role(Role::Operator).await;

    let (st, body) = app.request("GET", "/me", Some(&operator), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["device_id"], id);
    assert_eq!(body["role"], "operator");
}

#[tokio::test]
async fn a_role_change_applies_to_the_next_request() {
    let app = TestApp::spawn().await;
    let (_, admin) = app.device_with_role(Role::Admin).await;
    let (id, device) = app.device_with_role(Role::Viewer).await;

    let (st, _) = app.request("GET", "/logs", Some(&device), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, body) = app
        .request(
            "PATCH",
            &format!("/me/sessions/{id}"),
            Some(&admin),
            Some(json!({ "role": "operator" })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{body}");

    // Same token, no refresh: the role is read per request, not signed in.
    let (st, _) = app.request("GET", "/logs", Some(&device), None).await;
    assert_eq!(st, StatusCode::OK);

    let (_, listing) = app.request("GET", "/me/sessions", Some(&admin), None).await;
    let row = listing["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .expect("device listed");
    assert_eq!(row["role"], "operator");
}

#[tokio::test]
async fn an_update_needs_a_name_or_a_role() {
    let app = TestApp::spawn().await;
    let (_, admin) = app.device_with_role(Role::Admin).await;
    let (id, _) = app.device_with_role(Role::Viewer).await;

    let (st, _) = app
        .request(
            "PATCH",
            &format!("/me/sessions/{id}"),
            Some(&admin),
            Some(json!({})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // A client that only renames keeps working.
    let (st, _) = app
        .request(
            "PATCH",
            &format!("/me/sessions/{id}"),
            Some(&admin),
            Some(json!({ "name": "kitchen tablet" })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_last_admin_cannot_be_demoted_or_removed() {
    let app = TestApp::spawn().await;
    let (id, admin) = app.device_with_role(Role::Admin).await;
    let me = format!("/me/sessions/{id}");

    let (st, body) = app
        .request(
            "PATCH",
            &me,
            Some(&admin),
            Some(json!({ "role": "viewer" })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, _) = app.request("DELETE", &me, Some(&admin), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = app.request("DELETE", "/me", Some(&admin), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Refused whole: still an admin, still paired.
    let (st, body) = app.request("GET", "/me", Some(&admin), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["role"], "admin");

    // With a second admin, the first may step down.
    app.device_with_role(Role::Admin).await;
    let (st, _) = app
        .request(
            "PATCH",
            &me,
            Some(&admin),
            Some(json!({ "role": "viewer" })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, body) = app.request("GET", "/me", Some(&admin), None).await;
    assert_eq!(body["role"], "viewer");
}

#[tokio::test]
async fn a_device_can_unpair_itself() {
    let app = TestApp::spawn().await;
    let (_, viewer) = app.device_with_role(Role::Viewer).await;

    let (st, _) = app.request("DELETE", "/me", Some(&viewer), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = app.request("GET", "/me", Some(&viewer), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_viewer_can_log_out() {
    let app = TestApp::spawn().await;
    let (_, viewer) = app.device_with_role(Role::Viewer).await;

    let (st, _) = app
        .request("POST", "/auth/logout", Some(&viewer), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn opening_a_window_needs_an_admin_and_a_role() {
    let app = TestApp::spawn().await;
    let (_, operator) = app.device_with_role(Role::Operator).await;
    let (_, admin) = app.device_with_role(Role::Admin).await;

    let (st, body) = app
        .request(
            "POST",
            "/auth/pair/open",
            Some(&operator),
            Some(json!({ "role": "viewer" })),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");

    // No default role to fall into.
    let (st, _) = app
        .request("POST", "/auth/pair/open", Some(&admin), Some(json!({})))
        .await;
    assert!(st.is_client_error(), "{st}");
    let (st, _) = app
        .request(
            "POST",
            "/auth/pair/open",
            Some(&admin),
            Some(json!({ "role": "root" })),
        )
        .await;
    assert!(st.is_client_error(), "{st}");

    let (st, body) = app
        .request(
            "POST",
            "/auth/pair/open",
            Some(&admin),
            Some(json!({ "role": "viewer" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body) = app
        .request(
            "POST",
            "/auth/pair/complete",
            None,
            Some(json!({ "pairing_code": body["pairing_code"], "device_name": "wall" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "viewer");
}
