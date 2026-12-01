use crate::support::{TestApp, event};

#[tokio::test]
async fn the_feed_is_read_from_the_stored_cursor() {
    let t = TestApp::start().await;
    t.backend.publish(event("order.paid", 1, "client"));
    t.backend.publish(event("shipment.shipped", 1, "client"));
    t.backend.publish(event("order.paid", 2, "other"));
    assert_eq!(t.app.processor.poll_feed().await.unwrap(), 3);
    assert_eq!(t.status(1).await, "PACKED");
    assert_eq!(t.status(2).await, "BOOKED");
    assert_eq!(
        t.app.processor.poll_feed().await.unwrap(),
        0,
        "the cursor moved"
    );
    t.backend.publish(event("order.cancelled", 2, "other"));
    assert_eq!(t.app.processor.poll_feed().await.unwrap(), 1);
    assert_eq!(t.status(2).await, "CANCELLED");
}

#[tokio::test]
async fn a_feed_outage_keeps_the_cursor_and_bad_events_are_skipped() {
    let t = TestApp::start().await;
    t.backend.set_feed_down(true);
    assert!(t.app.processor.poll_feed().await.is_err());
    t.backend.set_feed_down(false);
    let mut bad = event("order.paid", 3, "client");
    bad["username"] = serde_json::Value::Null;
    t.backend.publish(bad);
    t.backend.publish(event("order.paid", 4, "client"));
    assert_eq!(t.app.processor.poll_feed().await.unwrap(), 1);
    assert_eq!(t.status(4).await, "BOOKED");
    assert_eq!(t.app.processor.poll_feed().await.unwrap(), 0);
}

#[tokio::test]
async fn more_than_one_page_is_followed() {
    let t = TestApp::start().await;
    for order in 1..=250 {
        t.backend.publish(event("order.paid", order, "client"));
    }
    assert_eq!(t.app.processor.poll_feed().await.unwrap(), 250);
}
