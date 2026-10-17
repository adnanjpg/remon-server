//! `GET /metrics/baseline` — the learned normal range behind a chart.
//!
//! The statistics have their own unit tests in `services::baseline`; these
//! cover what only the endpoint and the refit can get wrong: reading the
//! rollup tables, keying volumes, answering `learning` instead of failing,
//! and refusing the series that stay on fixed thresholds.

use axum::http::StatusCode;
use serde_json::Value;

use super::TestApp;

const BUCKET: i64 = 300;

/// `buckets` 5-minute rows ending at the last closed bucket.
fn first_bucket(buckets: i64) -> i64 {
    let now = chrono::Utc::now().timestamp();
    (now / BUCKET) * BUCKET - buckets * BUCKET
}

async fn seed_cpu(app: &TestApp, days: i64) {
    let n = days * 288;
    sqlx::query(
        "WITH RECURSIVE t(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM t WHERE n < ? - 1)
         INSERT INTO metrics_cpu
           (resolution, timestamp, usage_percent, load_1m, load_5m, load_15m)
         SELECT '5m', ? + n * 300, 25.0 + (n % 5), 1.0 + (n % 3) * 0.1, 1.0, 1.0 FROM t",
    )
    .bind(n)
    .bind(first_bucket(n))
    .execute(&app.state.db)
    .await
    .expect("seed cpu");
}

async fn seed_disk(app: &TestApp, mount: &str, days: i64) {
    let n = days * 288;
    sqlx::query(
        "WITH RECURSIVE t(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM t WHERE n < ? - 1)
         INSERT INTO metrics_disk
           (resolution, timestamp, mount_point, total_bytes, used_bytes, available_bytes,
            read_bytes_per_sec, write_bytes_per_sec)
         SELECT '5m', ? + n * 300, ?, 1000, 500, 500, 40000 + (n % 7) * 1000, 2000000 FROM t",
    )
    .bind(n)
    .bind(first_bucket(n))
    .bind(mount)
    .execute(&app.state.db)
    .await
    .expect("seed disk");
}

async fn get(app: &TestApp, token: &str, query: &str) -> (StatusCode, Value) {
    app.request(
        "GET",
        &format!("/metrics/baseline?{query}"),
        Some(token),
        None,
    )
    .await
}

#[tokio::test]
async fn the_baseline_is_behind_auth() {
    let app = TestApp::spawn().await;
    let (status, _) = app
        .request(
            "GET",
            "/metrics/baseline?namespace=cpu&field=usage_percent",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A fresh install has nothing to learn from yet. That is an answer.
#[tokio::test]
async fn with_no_history_it_is_learning_not_an_error() {
    let app = TestApp::spawn().await;
    let token = app.pair_and_login().await;

    // Before the first refit has run...
    let (status, body) = get(&app, &token, "namespace=cpu&field=usage_percent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["level"], "learning", "{body}");
    assert_eq!(body["samples"], 0);
    assert!(body["fitted_at"].is_null(), "{body}");
    assert!(body["ready_at"].as_i64().is_some(), "{body}");
    assert_eq!(body["points"].as_array().expect("points").len(), 0);

    // ...and after one that found no rows.
    crate::services::baseline::run_once(&app.state)
        .await
        .expect("refit");
    let (status, body) = get(&app, &token, "namespace=cpu&field=usage_percent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["level"], "learning", "{body}");
    assert!(body["fitted_at"].as_i64().is_some(), "{body}");
}

#[tokio::test]
async fn a_refit_draws_a_band_over_the_window() {
    let app = TestApp::spawn().await;
    let token = app.pair_and_login().await;
    seed_cpu(&app, 8).await;
    crate::services::baseline::run_once(&app.state)
        .await
        .expect("refit");

    let (status, body) = get(&app, &token, "namespace=cpu&field=usage_percent&span=24h").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["level"], "daily", "{body}");
    assert!(body["samples"].as_u64().unwrap() >= 2016, "{body}");
    assert!(body.get("ready_at").is_none(), "{body}");
    assert_eq!(body["step_seconds"], 300);

    let start = body["start"].as_i64().unwrap();
    let points = body["points"].as_array().expect("points");
    assert!(
        (288..=289).contains(&points.len()),
        "{} points",
        points.len()
    );
    assert!(points[0]["ts"].as_i64().unwrap() <= start);
    for p in points {
        let (median, low, high) = (
            p["median"].as_f64().unwrap(),
            p["low"].as_f64().unwrap(),
            p["high"].as_f64().unwrap(),
        );
        assert!(low <= median && median <= high, "{p}");
        assert!((24.0..=30.0).contains(&median), "{p}");
    }

    // The load average is fitted in the same pass, from the same rows.
    let (status, body) = get(&app, &token, "namespace=cpu&field=load_1m").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["level"], "daily", "{body}");

    // A wider window is drawn coarser, not longer.
    let (status, body) = get(&app, &token, "namespace=cpu&field=usage_percent&span=31d").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["points"].as_array().unwrap().len() <= 2016, "{body}");
    assert_eq!(body["step_seconds"], 1500);
}

#[tokio::test]
async fn disk_is_learned_per_volume_and_container_mounts_are_not() {
    let app = TestApp::spawn().await;
    let token = app.pair_and_login().await;
    seed_disk(&app, "/", 2).await;
    seed_disk(&app, "/var/lib/docker/overlay2/abc", 2).await;
    crate::services::baseline::run_once(&app.state)
        .await
        .expect("refit");

    let (status, body) = get(&app, &token, "namespace=disk&field=read_bytes_per_sec").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = get(
        &app,
        &token,
        "namespace=disk&field=read_bytes_per_sec&mount_point=%2F",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mount_point"], "/");
    // Two days: enough to draw, not yet a week of every slot.
    assert_eq!(body["level"], "recent", "{body}");
    assert!(body["ready_at"].as_i64().is_some(), "{body}");
    assert!(!body["points"].as_array().unwrap().is_empty());

    let (status, body) = get(
        &app,
        &token,
        "namespace=disk&field=write_bytes_per_sec&mount_point=%2Fvar%2Flib%2Fdocker%2Foverlay2%2Fabc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["level"], "learning", "{body}");
    assert_eq!(body["samples"], 0, "{body}");
}

#[tokio::test]
async fn series_on_fixed_thresholds_are_refused_with_the_reason() {
    let app = TestApp::spawn().await;
    let token = app.pair_and_login().await;

    for (query, reason) in [
        ("namespace=memory&field=used_percent", "drifts"),
        (
            "namespace=disk&field=used_percent&mount_point=%2F",
            "forecast",
        ),
        (
            "namespace=components&field=temperature_c",
            "fixed thresholds",
        ),
        ("namespace=cpu&field=nope", "cpu.usage_percent"),
        (
            "namespace=cpu&field=usage_percent&mount_point=%2F",
            "mount_point",
        ),
        ("namespace=cpu&field=usage_percent&span=60d", "31 days"),
    ] {
        let (status, body) = get(&app, &token, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert!(body.to_string().contains(reason), "{query}: {body}");
    }
}
