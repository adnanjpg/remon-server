//! `span` — a window ending at the server's now — on every history endpoint,
//! not only `/metrics/batch`.

use super::TestApp;
use axum::http::StatusCode;

use crate::storage::repositories::LogRepository;
use crate::storage::repositories::logs::NewLogRow;

#[tokio::test]
async fn a_span_reads_back_from_the_server_clock() {
    let app = TestApp::spawn().await;
    let token = app.pair_and_login().await;

    let now = chrono::Utc::now().timestamp();
    let row = |timestamp: i64, message: &str| NewLogRow {
        timestamp,
        level: 3,
        source: "test-app".to_string(),
        target: "remon_server::test".to_string(),
        message: message.to_string(),
    };
    LogRepository::new(app.state.db.clone())
        .insert_batch(&[
            row(now - 7200, "two hours ago"),
            row(now - 60, "a minute ago"),
        ])
        .await
        .expect("seed logs");

    let (status, body) = app
        .request("GET", "/logs?span=1h", Some(&token), None)
        .await;
    assert_eq!(status, StatusCode::OK, "got: {body}");
    let entries = body["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "got: {body}");
    assert_eq!(entries[0]["message"], "a minute ago");
}

#[tokio::test]
async fn every_history_endpoint_takes_a_span() {
    let app = TestApp::spawn().await;
    let token = app.pair_and_login().await;

    for path in [
        "/metrics/cpu",
        "/metrics/memory",
        "/metrics/disk",
        "/metrics/network",
        "/metrics/network/usage",
        "/metrics/pressure/cpu",
        "/events",
        "/logs",
    ] {
        let (status, body) = app
            .request("GET", &format!("{path}?span=24h"), Some(&token), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{path}?span=24h: {body}");

        let (status, _) = app
            .request(
                "GET",
                &format!("{path}?span=1h&start=0"),
                Some(&token),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} span with start");

        let (status, _) = app
            .request("GET", &format!("{path}?span=1w"), Some(&token), None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} unknown unit");
    }
}
