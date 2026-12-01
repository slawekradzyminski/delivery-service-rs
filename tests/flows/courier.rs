use crate::support::TestApp;

#[tokio::test]
async fn the_courier_delivers_one_step_per_interval() {
    let t = TestApp::start().await;
    t.shipped(1, "client").await;
    assert_eq!(t.courier_after(0).await, 0, "nothing is due yet");
    assert_eq!(t.courier_after(61).await, 1);
    assert_eq!(t.status(1).await, "IN_TRANSIT");
    t.courier_after(130).await;
    t.courier_after(200).await;
    assert_eq!(t.status(1).await, "DELIVERED");
    assert_eq!(
        t.courier_after(10_000).await,
        0,
        "a finished delivery is never due"
    );
}

#[tokio::test]
async fn a_certain_failure_ends_in_a_return() {
    let t = TestApp::with(&[("DELIVERY_COURIER_FAILURE_RATE", "1")]).await;
    t.shipped(2, "client").await;
    for step in 1..=7 {
        t.courier_after(61 * step).await;
    }
    assert_eq!(t.status(2).await, "RETURNED");
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM deliveries WHERE order_id = 2")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn paused_and_booked_deliveries_wait() {
    let t = TestApp::start().await;
    t.shop("order.paid", 3, "client").await;
    let id = t.shipped(4, "client").await;
    t.call(
        "PUT",
        &format!("/api/v1/deliveries/{id}/courier/paused"),
        Some(&crate::support::client("client")),
        Some(serde_json::json!({"paused": true})),
    )
    .await;
    assert_eq!(t.courier_after(10_000).await, 0);
    assert_eq!(t.status(3).await, "BOOKED");
    assert_eq!(t.status(4).await, "PACKED");
}

#[tokio::test]
async fn two_couriers_never_step_one_delivery_twice() {
    let t = TestApp::start().await;
    for order in 10..40 {
        t.shipped(order, "client").await;
    }
    let now = chrono::Utc::now() + chrono::Duration::seconds(61);
    let (a, b) = tokio::join!(
        t.app.courier.run_due(&t.app.pool, now),
        t.app.courier.run_due(&t.app.pool, now)
    );
    assert_eq!(a.unwrap() + b.unwrap(), 30);
    let in_transit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM deliveries WHERE status = 'IN_TRANSIT'")
            .fetch_one(&t.app.pool)
            .await
            .unwrap();
    assert_eq!(in_transit, 30);
}

#[tokio::test]
async fn outcomes_repeat_for_the_same_seed() {
    let first = TestApp::with(&[("DELIVERY_COURIER_FAILURE_RATE", "0.5")]).await;
    let second = TestApp::with(&[("DELIVERY_COURIER_FAILURE_RATE", "0.5")]).await;
    let mut stories = Vec::new();
    for t in [&first, &second] {
        let mut statuses = Vec::new();
        for order in 1..=12 {
            t.shipped(order, "client").await;
        }
        for step in 1..=3 {
            t.courier_after(61 * step).await;
        }
        for order in 1..=12 {
            statuses.push(t.status(order).await);
        }
        stories.push(statuses);
    }
    assert_eq!(stories[0], stories[1]);
    assert!(stories[0].iter().any(|s| s == "FAILED_ATTEMPT"));
    assert!(stories[0].iter().any(|s| s == "DELIVERED"));
}
