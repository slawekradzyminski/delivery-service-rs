//! The simulated courier: moves every due delivery one step, and the shared step logic used by
//! the scheduler and the manual `advance` control.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};

use crate::config::CourierConfig;
use crate::domain::{self, Actor, Delivery};
use crate::store;

#[derive(Debug, Clone)]
pub struct Courier {
    pub config: CourierConfig,
}

impl Courier {
    #[must_use]
    pub fn new(config: CourierConfig) -> Self {
        Self { config }
    }

    /// When the next step of a delivery that just changed is due: one interval plus the
    /// configured jitter at most.
    #[must_use]
    pub fn next_step(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let jitter = if self.config.jitter.is_zero() {
            Duration::ZERO
        } else {
            self.config.jitter.mul_f64(rand::random::<f64>())
        };
        now + chrono::Duration::from_std(self.config.step_interval + jitter)
            .unwrap_or(chrono::Duration::MAX)
    }

    /// The estimated delivery time of a delivery heading for `DELIVERED`.
    #[must_use]
    pub fn estimate(&self, delivery: &Delivery) -> Option<DateTime<Utc>> {
        if delivery.paused {
            return None;
        }
        let steps = domain::steps_to_delivery(delivery.status)?;
        let next = delivery.next_step_at?;
        let interval = chrono::Duration::from_std(self.config.step_interval).ok()?;
        Some(next + interval * (steps - 1))
    }

    /// One step of `delivery` (locked by the caller); `None` when it does not move.
    pub async fn step(
        &self,
        conn: &mut PgConnection,
        delivery: &Delivery,
        actor: Actor,
        now: DateTime<Utc>,
    ) -> Result<Option<Delivery>, sqlx::Error> {
        let Some(transition) = domain::courier_step(delivery, |attempt| {
            domain::attempt_fails(
                delivery.order_id,
                attempt,
                &self.config.seed,
                self.config.failure_rate,
            )
        }) else {
            return Ok(None);
        };
        let next = transition.to.is_moving().then(|| self.next_step(now));
        store::apply(conn, delivery, &transition, actor, next, None, now)
            .await
            .map(Some)
    }

    /// Steps every due delivery once; returns how many moved.
    pub async fn run_due(&self, pool: &PgPool, now: DateTime<Utc>) -> Result<usize, sqlx::Error> {
        let mut moved = 0;
        loop {
            let mut tx = pool.begin().await?;
            let due = store::due(&mut tx, now, 50).await?;
            let batch = due.len();
            for delivery in &due {
                if self
                    .step(&mut tx, delivery, Actor::Courier, now)
                    .await?
                    .is_some()
                {
                    moved += 1;
                } else {
                    // Not moving any more (finished by a shop event): nothing is due.
                    sqlx::query("UPDATE deliveries SET next_step_at = NULL WHERE id = $1")
                        .bind(delivery.id)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            tx.commit().await?;
            if batch < 50 {
                return Ok(moved);
            }
        }
    }

    /// The scheduler loop; errors are logged and retried on the next tick.
    pub async fn run(self, pool: PgPool) {
        tracing::info!(
            "Courier started: a step every {:?}, failure rate {}, {} attempt(s)",
            self.config.step_interval,
            self.config.failure_rate,
            self.config.max_attempts
        );
        let mut ticker = tokio::time::interval(self.config.tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match self.run_due(&pool, Utc::now()).await {
                Ok(0) => {}
                Ok(moved) => tracing::debug!("Courier moved {moved} delivery(ies)"),
                Err(error) => tracing::warn!("Courier step failed: {error}"),
            }
        }
    }
}
