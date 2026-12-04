//! Commerce events from the backend's feed, applied once each.
//!
//! | Event | Effect |
//! | --- | --- |
//! | `order.paid` | book the delivery (`BOOKED`) |
//! | `shipment.shipped` | `BOOKED → PACKED`, booking first if `order.paid` was never seen |
//! | `order.cancelled` | `BOOKED → CANCELLED` |
//! | `shipment.delivered` | close as `DELIVERED`, or flag a delivery the courier is returning |
//!
//! Each event is applied in one transaction together with its id in `processed_events`, so a
//! redelivered event changes nothing. A malformed event (no id, no order id) is parked: written
//! to `parked_events` with the reason (and recorded as processed when it has an id), so it stays
//! visible and the feed moves on. Events older than `EVENTS_MAX_AGE` are recorded without
//! effect: a first start does not book and ship the feed's 30 days of history.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::backend::{BackendClient, FeedEvent};
use crate::courier::Courier;
use crate::domain::{self, Actor, Delivery, Destination};
use crate::store;

pub const CONSUMER: &str = "delivery-service";
pub const TYPES: [&str; 4] = [
    "order.paid",
    "order.cancelled",
    "shipment.shipped",
    "shipment.delivered",
];

#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// The event can never be applied (missing id, order or user).
    #[error("malformed event: {0}")]
    Malformed(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    Ignored,
    Duplicate,
    TooOld,
}

pub struct EventProcessor {
    pool: PgPool,
    backend: BackendClient,
    courier: Arc<Courier>,
    max_age: Duration,
}

impl EventProcessor {
    #[must_use]
    pub fn new(
        pool: PgPool,
        backend: BackendClient,
        courier: Arc<Courier>,
        max_age: Duration,
    ) -> Self {
        Self {
            pool,
            backend,
            courier,
            max_age,
        }
    }

    async fn destination(&self, order_id: i64) -> Option<Destination> {
        if !self.backend.has_token() {
            return None;
        }
        match self.backend.destination(order_id).await {
            Ok(destination) => destination,
            Err(error) => {
                tracing::debug!("No destination for order {order_id}: {error}");
                None
            }
        }
    }

    pub async fn process(
        &self,
        event: &FeedEvent,
        now: DateTime<Utc>,
    ) -> Result<Outcome, ProcessError> {
        let id = event
            .id
            .ok_or_else(|| ProcessError::Malformed("event without id".into()))?;
        let kind = event.kind.as_deref().unwrap_or_default();
        if !TYPES.contains(&kind) {
            return Ok(Outcome::Ignored);
        }
        let order_id = event
            .order_id
            .ok_or_else(|| ProcessError::Malformed(format!("{kind} {id} without orderId")))?;
        let too_old = event
            .occurred_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| {
                now.signed_duration_since(at)
                    .to_std()
                    .is_ok_and(|age| age > self.max_age)
            });
        // The address is read before the transaction, so no connection is held during the call.
        let destination = if !too_old && matches!(kind, "order.paid" | "shipment.shipped") {
            self.destination(order_id).await
        } else {
            None
        };

        let mut tx = self.pool.begin().await?;
        if !store::mark_processed(&mut tx, id, now).await? {
            return Ok(Outcome::Duplicate);
        }
        if too_old {
            tx.commit().await?;
            return Ok(Outcome::TooOld);
        }
        let existing = store::by_order(&mut tx, order_id, true).await?;
        let shop = ShopEvent {
            id,
            order_id,
            username: event.username.clone().filter(|u| !u.is_empty()),
            reason: event.data.get("reason").and_then(|r| r.as_str()),
            destination: destination.as_ref(),
            now,
        };
        let applied = match kind {
            "order.paid" => self.on_paid(&mut tx, &shop).await?,
            "shipment.shipped" => self.on_shipped(&mut tx, &shop, existing).await?,
            "order.cancelled" => on_cancelled(&mut tx, &shop, existing).await?,
            "shipment.delivered" => on_shop_delivered(&mut tx, &shop, existing).await?,
            _ => false,
        };
        tx.commit().await?;
        Ok(if applied {
            Outcome::Applied
        } else {
            Outcome::Ignored
        })
    }

    async fn book(
        &self,
        tx: &mut PgConnection,
        shop: &ShopEvent<'_>,
        kind: &str,
    ) -> Result<(Delivery, bool), ProcessError> {
        let username = shop.username.as_deref().ok_or_else(|| {
            ProcessError::Malformed(format!("{kind} {} without username", shop.id))
        })?;
        Ok(store::book(
            tx,
            shop.order_id,
            username,
            self.courier.config.max_attempts,
            shop.destination,
            Some(shop.id),
            shop.now,
        )
        .await?)
    }

    async fn on_paid(
        &self,
        tx: &mut PgConnection,
        shop: &ShopEvent<'_>,
    ) -> Result<bool, ProcessError> {
        Ok(self.book(tx, shop, "order.paid").await?.1)
    }

    async fn on_shipped(
        &self,
        tx: &mut PgConnection,
        shop: &ShopEvent<'_>,
        existing: Option<Delivery>,
    ) -> Result<bool, ProcessError> {
        let delivery = if let Some(delivery) = existing {
            delivery
        } else {
            tracing::info!(
                "Adopting order {}: shipped before it was booked",
                shop.order_id
            );
            self.book(tx, shop, "shipment.shipped").await?.0
        };
        let Some(transition) = domain::on_shipped(&delivery) else {
            return Ok(false);
        };
        let next = self.courier.next_step(shop.now);
        store::apply(
            tx,
            &delivery,
            &transition,
            Actor::Shop,
            Some(next),
            Some(shop.id),
            shop.now,
        )
        .await?;
        Ok(true)
    }

    /// One feed run: pages after the stored cursor until none is left (at most 20 pages).
    /// A malformed event is parked; a database or backend failure ends the run without moving
    /// the cursor past the failed page.
    pub async fn poll_feed(&self) -> Result<usize, String> {
        let mut handled = 0;
        for _ in 0..20 {
            let mut conn = self.pool.acquire().await.map_err(|e| e.to_string())?;
            let after = store::cursor(&mut conn, CONSUMER)
                .await
                .map_err(|e| e.to_string())?;
            drop(conn);
            let page = self
                .backend
                .events(after, 100, &TYPES)
                .await
                .map_err(|e| e.to_string())?;
            for event in &page.events {
                match self.process(event, Utc::now()).await {
                    Ok(_) => handled += 1,
                    Err(ProcessError::Malformed(reason)) => {
                        tracing::error!(
                            "Feed event #{} cannot be handled and is parked: {reason}",
                            event.sequence
                        );
                        let mut conn = self.pool.acquire().await.map_err(|e| e.to_string())?;
                        store::park(&mut conn, event, &reason, Utc::now())
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    Err(ProcessError::Database(error)) => return Err(error.to_string()),
                }
            }
            let mut conn = self.pool.acquire().await.map_err(|e| e.to_string())?;
            store::set_cursor(&mut conn, CONSUMER, page.next_cursor, Utc::now())
                .await
                .map_err(|e| e.to_string())?;
            if !page.has_more {
                break;
            }
        }
        Ok(handled)
    }

    /// The feed poller loop.
    pub async fn run_feed(self: Arc<Self>, interval: Duration) {
        tracing::info!("Polling the event feed every {interval:?}");
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            ticker.tick().await;
            match self.poll_feed().await {
                Ok(_) => failing = false,
                Err(error) if !failing => {
                    failing = true;
                    tracing::warn!("Event feed unavailable: {error}");
                }
                Err(_) => {}
            }
        }
    }
}

/// What the handlers need of one shop event.
struct ShopEvent<'a> {
    id: Uuid,
    order_id: i64,
    username: Option<String>,
    reason: Option<&'a str>,
    destination: Option<&'a Destination>,
    now: DateTime<Utc>,
}

async fn on_cancelled(
    tx: &mut PgConnection,
    shop: &ShopEvent<'_>,
    existing: Option<Delivery>,
) -> Result<bool, ProcessError> {
    let Some(delivery) = existing else {
        return Ok(false);
    };
    let Some(transition) = domain::on_cancelled(&delivery, shop.reason) else {
        tracing::info!(
            "Order {} cancelled while its delivery is {}; left alone",
            shop.order_id,
            delivery.status.as_str()
        );
        return Ok(false);
    };
    store::apply(
        tx,
        &delivery,
        &transition,
        Actor::Shop,
        None,
        Some(shop.id),
        shop.now,
    )
    .await?;
    Ok(true)
}

async fn on_shop_delivered(
    tx: &mut PgConnection,
    shop: &ShopEvent<'_>,
    existing: Option<Delivery>,
) -> Result<bool, ProcessError> {
    let Some(delivery) = existing else {
        return Ok(false);
    };
    let Some(transition) = domain::on_shop_delivered(&delivery) else {
        return Ok(false);
    };
    // A flagged delivery keeps going back on its own clock.
    let next = if transition.to.is_moving() {
        delivery.next_step_at
    } else {
        None
    };
    store::apply(
        tx,
        &delivery,
        &transition,
        Actor::Shop,
        next,
        Some(shop.id),
        shop.now,
    )
    .await?;
    Ok(true)
}
