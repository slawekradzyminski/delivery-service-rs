//! delivery-service-rs: last-mile deliveries of paid orders, a simulated courier, and the
//! tracking micro-frontend.

pub mod api;
pub mod backend;
pub mod bugs;
pub mod config;
pub mod courier;
pub mod db;
pub mod domain;
pub mod error;
pub mod events;
pub mod jwt;
pub mod mfe;
pub mod request_id;
pub mod store;

use std::sync::Arc;

use sqlx::PgPool;

use crate::backend::BackendClient;
use crate::config::Config;
use crate::courier::Courier;
use crate::events::EventProcessor;
use crate::jwt::TokenValidator;

/// Shared state of the HTTP handlers and background jobs.
#[derive(Clone)]
pub struct App {
    pub pool: PgPool,
    pub validator: Arc<TokenValidator>,
    pub courier: Arc<Courier>,
    pub processor: Arc<EventProcessor>,
}

impl App {
    #[must_use]
    pub fn new(config: &Config, pool: PgPool) -> Self {
        let backend = BackendClient::new(&config.backend_base_url, config.service_token.clone());
        let courier = Arc::new(Courier::new(config.courier.clone()));
        Self {
            validator: Arc::new(TokenValidator::new(
                backend.clone(),
                config.jwks_refresh_interval,
            )),
            processor: Arc::new(EventProcessor::new(
                pool.clone(),
                backend,
                courier.clone(),
                config.events.max_age,
            )),
            courier,
            pool,
        }
    }

    /// Starts the courier and the event feed poller.
    pub fn start_background(&self, config: &Config, jobs: &mut tokio::task::JoinSet<()>) {
        if config.courier.enabled {
            jobs.spawn((*self.courier).clone().run(self.pool.clone()));
        } else {
            tracing::info!("Courier scheduler disabled; deliveries move only by advance");
        }
        if !config.events.enabled {
            tracing::info!("Event consumption disabled");
            return;
        }
        jobs.spawn(self.processor.clone().run_feed(config.events.poll_interval));
    }
}
