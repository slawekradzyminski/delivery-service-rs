//! The broker transport against a real Artemis (the stack's image and topology,
//! `commerce-events.properties` as in awesome-localstack): events sent like the backend's relay
//! are applied, and a poison message ends in this service's dead-letter queue after five
//! deliveries.

#![expect(
    clippy::cast_possible_wrap,
    clippy::zombie_processes,
    dead_code,
    reason = "shared test support"
)]

#[path = "../flows/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use delivery_service_rs::broker;
use delivery_service_rs::config::BrokerConfig;
use fe2o3_amqp::sasl_profile::SaslProfile;
use fe2o3_amqp::types::messaging::{AmqpValue, ApplicationProperties, Body, Message};
use fe2o3_amqp::types::primitives::{Symbol, Value};
use fe2o3_amqp::{Connection, Receiver, Sender, Session};
use support::{TestApp, docker_available, event, skip_without_docker, start_container};

const ARTEMIS_IMAGE: &str =
    "apache/artemis:2.55.0@sha256:a192eee9c46e6352625ca9dbf0beebe4a34c363111c628bbb10c4aff1227341d";
const ADDRESS: &str = "awesome.commerce.events";

fn start_artemis() -> u16 {
    let properties = format!(
        "{}/tests/broker/commerce-events.properties",
        env!("CARGO_MANIFEST_DIR")
    );
    start_container(
        &format!("delivery-service-rs-test-artemis-{}", std::process::id()),
        &[
            "-e",
            "ARTEMIS_USER=admin",
            "-e",
            "ARTEMIS_PASSWORD=admin",
            "-e",
            "EXTRA_ARGS=--no-autotune",
            "-v",
            &format!("{properties}:/var/lib/artemis-config/commerce-events.properties:ro"),
        ],
        ARTEMIS_IMAGE,
        &[
            "run",
            "--properties",
            "/var/lib/artemis-config/commerce-events.properties",
        ],
        61616,
    )
}

async fn connect(port: u16) -> fe2o3_amqp::connection::ConnectionHandle<()> {
    for _ in 0..240 {
        if let Ok(connection) = Connection::builder()
            .container_id(format!("test-{}", uuid::Uuid::new_v4()))
            .sasl_profile(SaslProfile::Plain {
                username: "admin".into(),
                password: "admin".into(),
            })
            .open(format!("amqp://127.0.0.1:{port}").as_str())
            .await
        {
            return connection;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("Artemis did not start");
}

/// Sends like the backend's relay: a text body on the multicast address, `type` as property.
async fn send(sender: &mut Sender, kind: &str, body: &str) {
    let message = Message::builder()
        .application_properties(
            ApplicationProperties::builder()
                .insert("type", kind.to_owned())
                .build(),
        )
        .body(Body::Value(AmqpValue(Value::String(body.to_owned()))))
        .build();
    sender
        .send(message)
        .await
        .unwrap()
        .accepted_or("not accepted")
        .unwrap();
}

async fn wait_for(t: &TestApp, order_id: i64, status: &str) {
    for _ in 0..100 {
        let current: Option<String> =
            sqlx::query_scalar("SELECT status FROM deliveries WHERE order_id = $1")
                .bind(order_id)
                .fetch_optional(&t.app.pool)
                .await
                .unwrap();
        if current.as_deref() == Some(status) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("order {order_id} never reached {status}");
}

#[tokio::test]
async fn events_are_consumed_from_the_queue_and_poison_ends_in_the_dead_letter_queue() {
    if !docker_available() {
        skip_without_docker("broker tests");
    }
    let port = start_artemis();
    let t = TestApp::start().await;
    let mut connection = connect(port).await;
    let mut session = Session::begin(&mut connection).await.unwrap();
    let mut sender = Sender::builder()
        .name("relay")
        .target(
            fe2o3_amqp::types::messaging::Target::builder()
                .address(ADDRESS)
                .capabilities(vec![Symbol::from("topic")])
                .build(),
        )
        .attach(&mut session)
        .await
        .unwrap();

    let connected = Arc::new(AtomicBool::new(false));
    let consumer = tokio::spawn(broker::run(
        BrokerConfig {
            host: "127.0.0.1".into(),
            port,
            user: "admin".into(),
            password: "admin".into(),
            address: ADDRESS.into(),
        },
        t.app.processor.clone(),
        connected.clone(),
    ));
    for _ in 0..100 {
        if connected.load(Ordering::Relaxed) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(connected.load(Ordering::Relaxed), "listener attached");

    let paid = event("order.paid", 1, "client");
    send(&mut sender, "order.paid", &paid.to_string()).await;
    // The same event again (a relay resend): applied once.
    send(&mut sender, "order.paid", &paid.to_string()).await;
    // A type the queue filter excludes never reaches the service.
    send(
        &mut sender,
        "refund.booked",
        &event("refund.booked", 1, "client").to_string(),
    )
    .await;
    send(
        &mut sender,
        "shipment.shipped",
        &event("shipment.shipped", 1, "client").to_string(),
    )
    .await;
    wait_for(&t, 1, "PACKED").await;
    let processed: i64 = sqlx::query_scalar("SELECT count(*) FROM processed_events")
        .fetch_one(&t.app.pool)
        .await
        .unwrap();
    assert_eq!(processed, 2);

    send(&mut sender, "order.paid", "this is not an event").await;
    let mut dead_letters = Receiver::builder()
        .name("dlq-reader")
        .source("commerce.events.DLA::DLQ.awesome.commerce.events.delivery-service")
        .attach(&mut session)
        .await
        .unwrap();
    let dead = tokio::time::timeout(Duration::from_secs(40), dead_letters.recv::<Body<Value>>())
        .await
        .expect("the poison message reaches the dead-letter queue")
        .unwrap();
    dead_letters.accept(&dead).await.unwrap();
    assert!(
        matches!(dead.body(), Body::Value(AmqpValue(Value::String(text))) if text == "this is not an event")
    );

    // The consumer keeps working after the poison message.
    send(
        &mut sender,
        "order.paid",
        &event("order.paid", 2, "client").to_string(),
    )
    .await;
    wait_for(&t, 2, "BOOKED").await;
    consumer.abort();
}
