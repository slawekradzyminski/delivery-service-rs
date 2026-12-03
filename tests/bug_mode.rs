//! Bug mode, in its own test binary: the switch is process-wide, so every test here runs with
//! it on. The flow tests keep running with it off.

#![allow(
    clippy::cast_possible_wrap,
    clippy::zombie_processes,
    dead_code,
    reason = "the flow-test support, shared with tests/flows"
)]

#[path = "flows/support/mod.rs"]
mod support;

use serde_json::json;
use support::{TestApp, client};

async fn started() -> TestApp {
    delivery_service_rs::bugs::init(true);
    let t = TestApp::with(&[("APP_BUG_MODE", "true")]).await;
    assert!(t.config.bug_mode);
    t
}

#[tokio::test]
async fn bug_mode_b47() {
    let t = started().await;
    let id = t.shipped(1, "client").await;
    let paused = t
        .call(
            "PUT",
            &format!("/api/v1/deliveries/{id}/courier/paused"),
            Some(&client("client")),
            Some(json!({"paused": true})),
        )
        .await;
    assert_eq!(paused.body["paused"], true);
    assert_eq!(t.courier_after(61).await, 1);
    assert_ne!(t.status(1).await, "PACKED", "it moved");
    let paused: bool = sqlx::query_scalar("SELECT paused FROM deliveries WHERE order_id = 1")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert!(paused, "still paused while it moves");
}

#[tokio::test]
async fn bug_mode_b48() {
    let t = started().await;
    t.backend.city(2, "Kraków");
    t.shop("order.paid", 2, "client").await;
    let answer = t
        .get("/api/v1/orders/2/delivery", Some(&client("client")))
        .await;
    assert_eq!(answer.body["destination"]["city"], "Poland");
    assert_eq!(answer.body["destination"]["country"], "Poland");
}
