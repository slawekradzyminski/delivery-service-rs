//! Broker transport (`EVENTS_TRANSPORT=broker`): an AMQP 1.0 receiver on this service's queue
//! of the commerce address, `<address>::<address>.delivery-service`, on Artemis's default
//! acceptor. The backend's relay sends JMS text messages; their body arrives as an `AmqpValue`
//! string holding one feed event.
//!
//! A handled (or duplicate) message is settled `accepted`. Any failure is settled `modified`
//! with `delivery-failed`: Artemis redelivers after 1, 2, 4 and 8 seconds, then moves the
//! message to `DLQ.<queue>`. A lost connection is retried every 5 seconds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::Utc;
use fe2o3_amqp::link::delivery::Delivery;
use fe2o3_amqp::sasl_profile::SaslProfile;
use fe2o3_amqp::types::messaging::{Body, Modified};
use fe2o3_amqp::types::primitives::Value;
use fe2o3_amqp::{Connection, Receiver, Session};

use crate::backend::FeedEvent;
use crate::config::BrokerConfig;
use crate::events::{CONSUMER, EventProcessor};

const RECOVERY_INTERVAL: Duration = Duration::from_secs(5);

/// This service's queue by its fully qualified name.
#[must_use]
pub fn queue_of(address: &str) -> String {
    format!("{address}::{address}.{CONSUMER}")
}

/// Consumes until the task is aborted; `connected` tells the health endpoint whether the
/// receiver is attached.
pub async fn run(config: BrokerConfig, processor: Arc<EventProcessor>, connected: Arc<AtomicBool>) {
    let queue = queue_of(&config.address);
    loop {
        let task = tokio::spawn({
            let config = config.clone();
            let queue = queue.clone();
            let processor = processor.clone();
            let connected = connected.clone();
            async move { session(&config, &queue, &processor, &connected).await }
        });
        let result = task.await;
        connected.store(false, Ordering::Relaxed);
        match result {
            Ok(Ok(())) => tracing::warn!("Event broker link to {queue} closed; reconnecting"),
            Ok(Err(error)) => tracing::warn!(
                "Event broker unavailable ({error}); reconnecting to {queue} in {} s",
                RECOVERY_INTERVAL.as_secs()
            ),
            Err(panic) => tracing::error!("Event broker consumer failed: {panic}"),
        }
        tokio::time::sleep(RECOVERY_INTERVAL).await;
    }
}

async fn session(
    config: &BrokerConfig,
    queue: &str,
    processor: &EventProcessor,
    connected: &AtomicBool,
) -> Result<(), String> {
    let url = format!("amqp://{}:{}", config.host, config.port);
    let mut connection = Connection::builder()
        .container_id(format!("delivery-service-rs-{}", uuid::Uuid::new_v4()))
        .sasl_profile(SaslProfile::Plain {
            username: config.user.clone(),
            password: config.password.clone(),
        })
        .open(url.as_str())
        .await
        .map_err(|error| error.to_string())?;
    let mut session = Session::begin(&mut connection)
        .await
        .map_err(|error| error.to_string())?;
    let mut receiver = Receiver::builder()
        .name(CONSUMER)
        .source(queue)
        .attach(&mut session)
        .await
        .map_err(|error| error.to_string())?;
    connected.store(true, Ordering::Relaxed);
    tracing::info!("Listening for commerce events on {queue}");
    let result = loop {
        let delivery = match receiver.recv::<Body<Value>>().await {
            Ok(delivery) => delivery,
            Err(error) => break Err(error.to_string()),
        };
        let settled = if handle(&delivery, processor).await {
            receiver.accept(&delivery).await
        } else {
            receiver
                .modify(
                    delivery,
                    Modified {
                        delivery_failed: Some(true),
                        undeliverable_here: None,
                        message_annotations: None,
                    },
                )
                .await
        };
        if let Err(error) = settled {
            break Err(error.to_string());
        }
    };
    let _ = receiver.close().await;
    let _ = session.end().await;
    let _ = connection.close().await;
    result
}

async fn handle(delivery: &Delivery<Body<Value>>, processor: &EventProcessor) -> bool {
    let event = match parse(delivery.body()) {
        Ok(event) => event,
        Err(error) => {
            tracing::warn!("Event message rolled back for redelivery: {error}");
            return false;
        }
    };
    match processor.process(&event, Utc::now()).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!("Event message rolled back for redelivery: {error}");
            false
        }
    }
}

/// The feed event in a message body.
pub fn parse(body: &Body<Value>) -> Result<FeedEvent, String> {
    let text = match body {
        Body::Value(value) => match &value.0 {
            Value::String(text) => text,
            _ => return Err("event message is not a text message".into()),
        },
        _ => return Err("event message is not a text message".into()),
    };
    let json: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("not a feed event: {error}"))?;
    let event =
        FeedEvent::from_json(&json).map_err(|error| format!("not a feed event: {error}"))?;
    if event.id.is_none() || event.kind.is_none() {
        return Err("event message has no id or type".into());
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe2o3_amqp::types::messaging::AmqpValue;

    #[test]
    fn the_queue_is_addressed_by_its_fully_qualified_name() {
        assert_eq!(
            queue_of("awesome.commerce.events"),
            "awesome.commerce.events::awesome.commerce.events.delivery-service"
        );
    }

    #[test]
    fn only_text_bodies_with_an_id_and_type_are_events() {
        let text = |s: &str| Body::Value(AmqpValue(Value::String(s.into())));
        let event = parse(&text(
            r#"{"id":"7c9e6679-7425-40de-944b-e07fc1f90ae7","type":"order.paid","orderId":1}"#,
        ))
        .unwrap();
        assert_eq!(event.order_id, Some(1));
        assert!(parse(&text("not json")).is_err());
        assert!(parse(&text(r#"{"type":"order.paid"}"#)).is_err());
        assert!(parse(&Body::Value(AmqpValue(Value::Long(5)))).is_err());
    }
}
