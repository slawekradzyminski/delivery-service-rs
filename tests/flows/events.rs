use delivery_service_rs::events::Outcome;
use serde_json::json;

use crate::support::{TestApp, event};

#[tokio::test]
async fn a_paid_order_is_booked_once_with_its_destination() {
    let t = TestApp::start().await;
    t.backend.city(1, "Kraków");
    let paid = event("order.paid", 1, "client");
    assert_eq!(t.process(&paid).await, Outcome::Applied);
    assert_eq!(t.process(&paid).await, Outcome::Duplicate);
    // Another order.paid for the same order (a new event id) changes nothing either.
    assert_eq!(
        t.process(&event("order.paid", 1, "client")).await,
        Outcome::Ignored
    );
    assert_eq!(t.status(1).await, "BOOKED");
    let city: Option<String> =
        sqlx::query_scalar("SELECT destination_city FROM deliveries WHERE order_id = 1")
            .fetch_one(&t.app.pool)
            .await
            .unwrap();
    assert_eq!(city.as_deref(), Some("Kraków"));
    assert_eq!(
        t.backend.tokens_seen()[0].as_deref(),
        Some("test-delivery-token")
    );
}

#[tokio::test]
async fn shipping_hands_the_parcel_to_the_courier() {
    let t = TestApp::start().await;
    t.shop("order.paid", 2, "client").await;
    t.shop("shipment.shipped", 2, "client").await;
    assert_eq!(t.status(2).await, "PACKED");
    let due: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT next_step_at FROM deliveries WHERE order_id = 2")
            .fetch_one(&t.app.pool)
            .await
            .unwrap();
    assert!(due.is_some());
}

#[tokio::test]
async fn a_shipment_without_a_booking_is_adopted() {
    let t = TestApp::start().await;
    t.shop("shipment.shipped", 3, "client").await;
    assert_eq!(t.status(3).await, "PACKED");
    let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM delivery_events")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert_eq!(entries, 2, "booked, then packed");
}

#[tokio::test]
async fn cancelling_works_only_before_the_handover() {
    let t = TestApp::start().await;
    t.shop("order.paid", 4, "client").await;
    let mut cancelled = event("order.cancelled", 4, "client");
    cancelled["data"] = json!({"orderId": 4, "reason": "CUSTOMER"});
    assert_eq!(t.process(&cancelled).await, Outcome::Applied);
    assert_eq!(t.status(4).await, "CANCELLED");

    t.shipped(5, "client").await;
    assert_eq!(
        t.process(&event("order.cancelled", 5, "client")).await,
        Outcome::Ignored
    );
    assert_eq!(t.status(5).await, "PACKED");
    // A cancellation of an order that was never booked is recorded and ignored.
    assert_eq!(
        t.process(&event("order.cancelled", 99, "client")).await,
        Outcome::Ignored
    );
}

#[tokio::test]
async fn the_shop_closes_an_open_delivery_and_flags_a_returned_one() {
    let t = TestApp::start().await;
    t.shipped(6, "client").await;
    t.shop("shipment.delivered", 6, "client").await;
    assert_eq!(t.status(6).await, "DELIVERED");

    let id = t.shipped(7, "client").await;
    t.call(
        "PUT",
        &format!("/api/v1/deliveries/{id}/courier/script"),
        Some(&crate::support::client("client")),
        Some(json!({"attempts": ["FAIL", "FAIL"]})),
    )
    .await;
    for _ in 0..7 {
        t.call(
            "POST",
            &format!("/api/v1/deliveries/{id}/courier/advance"),
            Some(&crate::support::admin()),
            None,
        )
        .await;
    }
    assert_eq!(t.status(7).await, "RETURNED");
    t.shop("shipment.delivered", 7, "client").await;
    let (status, discrepancy): (String, bool) =
        sqlx::query_as("SELECT status, discrepancy FROM deliveries WHERE order_id = 7")
            .fetch_one(&t.app.pool)
            .await
            .unwrap();
    assert_eq!((status.as_str(), discrepancy), ("RETURNED", true));
    assert_eq!(
        t.process(&event("shipment.delivered", 7, "client")).await,
        Outcome::Ignored
    );
}

#[tokio::test]
async fn old_and_foreign_events_change_nothing() {
    let t = TestApp::start().await;
    let mut old = event("order.paid", 8, "client");
    old["occurredAt"] = json!("2026-01-01T00:00:00.000Z");
    assert_eq!(t.process(&old).await, Outcome::TooOld);
    assert_eq!(t.process(&old).await, Outcome::Duplicate);
    assert_eq!(
        t.process(&event("refund.booked", 8, "client")).await,
        Outcome::Ignored
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM deliveries")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn malformed_events_fail_without_being_recorded_by_the_handler() {
    let t = TestApp::start().await;
    let mut no_order = event("order.paid", 9, "client");
    no_order["orderId"] = serde_json::Value::Null;
    let mut no_user = event("order.paid", 9, "client");
    no_user["username"] = serde_json::Value::Null;
    for bad in [no_order, no_user] {
        let result = t
            .app
            .processor
            .process(&crate::support::feed_event(&bad), chrono::Utc::now())
            .await;
        assert!(result.is_err(), "{bad}");
    }
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM processed_events")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert_eq!(recorded, 0, "a failed event can be redelivered");
}

#[tokio::test]
async fn concurrent_copies_of_one_event_apply_once() {
    let t = TestApp::start().await;
    let paid = event("order.paid", 10, "client");
    let event = crate::support::feed_event(&paid);
    let results = futures_join(&t, &event).await;
    assert_eq!(
        results.iter().filter(|o| **o == Outcome::Applied).count(),
        1
    );
    let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM delivery_events")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert_eq!(entries, 1);
}

async fn futures_join(
    t: &TestApp,
    event: &delivery_service_rs::backend::FeedEvent,
) -> Vec<Outcome> {
    let mut handles = Vec::new();
    for _ in 0..5 {
        let processor = t.app.processor.clone();
        let event = event.clone();
        handles.push(tokio::spawn(async move {
            processor.process(&event, chrono::Utc::now()).await.unwrap()
        }));
    }
    let mut outcomes = Vec::new();
    for handle in handles {
        outcomes.push(handle.await.unwrap());
    }
    outcomes
}
