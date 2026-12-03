//! The backend's internal API (`/internal/v1`, `X-Service-Token`): the access-token keys, the
//! domain event feed and order snapshots.

use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;

use crate::domain::Destination;

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("backend unreachable: {0}")]
    Unavailable(String),
    #[error("backend answered {0}")]
    Status(u16),
    #[error("backend answer unreadable")]
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jwk {
    pub kty: Option<String>,
    pub kid: Option<String>,
    pub alg: Option<String>,
    pub n: Option<String>,
    pub e: Option<String>,
}

/// One domain event of the feed, or one broker message body.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedEvent {
    pub sequence: i64,
    pub id: Option<Uuid>,
    pub kind: Option<String>,
    pub occurred_at: Option<String>,
    pub order_id: Option<i64>,
    pub username: Option<String>,
    pub data: Value,
}

impl FeedEvent {
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let object = value.as_object().ok_or("event is not a JSON object")?;
        let text = |name: &str| -> Result<Option<String>, String> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(format!("field {name} has the wrong type")),
            }
        };
        let long = |name: &str| -> Result<Option<i64>, String> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Number(n)) => n
                    .as_i64()
                    .map(Some)
                    .ok_or_else(|| format!("field {name} has the wrong type")),
                Some(Value::String(s)) => s
                    .parse()
                    .map(Some)
                    .map_err(|_| format!("field {name} has the wrong type")),
                Some(_) => Err(format!("field {name} has the wrong type")),
            }
        };
        let id = match text("id")? {
            None => None,
            Some(id) => Some(Uuid::parse_str(&id).map_err(|_| "field id is not a UUID")?),
        };
        Ok(Self {
            sequence: long("sequence")?.unwrap_or(0),
            id,
            kind: text("type")?,
            occurred_at: text("occurredAt")?,
            order_id: long("orderId")?,
            username: text("username")?,
            data: object.get("data").cloned().unwrap_or(Value::Null),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeedPage {
    pub events: Vec<FeedEvent>,
    pub next_cursor: i64,
    pub has_more: bool,
}

#[derive(Clone)]
pub struct BackendClient {
    http: reqwest::Client,
    base_url: String,
    service_token: Option<String>,
}

impl std::fmt::Debug for BackendClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackendClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl BackendClient {
    #[must_use]
    pub fn new(base_url: &str, service_token: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .expect("HTTP client");
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            service_token,
        }
    }

    #[must_use]
    pub fn has_token(&self) -> bool {
        self.service_token.is_some()
    }

    async fn get(&self, path: &str) -> Result<Option<Value>, BackendError> {
        let mut request = self.http.get(format!("{}{path}", self.base_url));
        if let Some(token) = &self.service_token {
            request = request.header("X-Service-Token", token);
        }
        if let Some(ids) = crate::request_id::current() {
            request = request.header("X-Request-Id", ids);
        }
        let response = request
            .send()
            .await
            .map_err(|error| BackendError::Unavailable(error.to_string()))?;
        let status = response.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(BackendError::Status(status));
        }
        response
            .json::<Value>()
            .await
            .map(Some)
            .map_err(|_| BackendError::Unreadable)
    }

    pub async fn jwks(&self) -> Result<Vec<Jwk>, BackendError> {
        let value = self
            .get("/internal/v1/jwks.json")
            .await?
            .ok_or(BackendError::Status(404))?;
        let Some(Value::Array(keys)) = value.get("keys") else {
            return Err(BackendError::Unreadable);
        };
        Ok(keys
            .iter()
            .map(|key| {
                let text =
                    |name: &str| key.get(name).and_then(Value::as_str).map(ToOwned::to_owned);
                Jwk {
                    kty: text("kty"),
                    kid: text("kid"),
                    alg: text("alg"),
                    n: text("n"),
                    e: text("e"),
                }
            })
            .collect())
    }

    pub async fn events(
        &self,
        after: i64,
        limit: u32,
        types: &[&str],
    ) -> Result<FeedPage, BackendError> {
        let value = self
            .get(&format!(
                "/internal/v1/events?after={after}&limit={limit}&types={}",
                types.join(",")
            ))
            .await?
            .ok_or(BackendError::Status(404))?;
        let events = match value.get("events") {
            Some(Value::Array(events)) => events
                .iter()
                .map(FeedEvent::from_json)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| BackendError::Unreadable)?,
            _ => return Err(BackendError::Unreadable),
        };
        Ok(FeedPage {
            events,
            next_cursor: value
                .get("nextCursor")
                .and_then(Value::as_i64)
                .unwrap_or(after),
            has_more: value
                .get("hasMore")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    /// The order's shipping address, or `None` when the order is unknown.
    pub async fn destination(&self, order_id: i64) -> Result<Option<Destination>, BackendError> {
        let Some(order) = self.get(&format!("/internal/v1/orders/{order_id}")).await? else {
            return Ok(None);
        };
        let address = order.get("shippingAddress").unwrap_or(&Value::Null);
        let text = |name: &str| {
            address
                .get(name)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        // Bug mode B48.
        if crate::bugs::on(crate::bugs::Bug::B48) {
            return Ok(Some(Destination {
                city: text("country"),
                zip_code: text("zipCode"),
                country: text("country"),
            }));
        }
        Ok(Some(Destination {
            city: text("city"),
            zip_code: text("zipCode"),
            country: text("country"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_feed_event_binds_every_field_it_uses() {
        let event = FeedEvent::from_json(&json!({
            "sequence": 42, "id": "7c9e6679-7425-40de-944b-e07fc1f90ae7", "type": "order.paid",
            "occurredAt": "2026-12-01T10:00:00.000Z", "orderId": 17, "username": "client",
            "data": {"orderId": 17, "status": "PAID", "totalAmount": 20.00},
            "requestId": null, "traceId": null, "spanId": null
        }))
        .unwrap();
        assert_eq!(event.sequence, 42);
        assert_eq!(event.kind.as_deref(), Some("order.paid"));
        assert_eq!(event.order_id, Some(17));
        assert_eq!(event.username.as_deref(), Some("client"));
        assert_eq!(event.data["status"], "PAID");
    }

    #[test]
    fn malformed_events_are_refused() {
        assert!(FeedEvent::from_json(&json!([])).is_err());
        assert!(FeedEvent::from_json(&json!({"id": "nope"})).is_err());
        assert!(FeedEvent::from_json(&json!({"orderId": true})).is_err());
        let minimal = FeedEvent::from_json(&json!({"orderId": "5"})).unwrap();
        assert_eq!(minimal.order_id, Some(5));
        assert_eq!(minimal.id, None);
    }
}
