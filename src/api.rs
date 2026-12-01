//! The REST API (`/api/v1/deliveries/**`, `/api/v1/orders/{id}/delivery`), the `OpenAPI`
//! document, health, and the micro-frontend's files.

use std::sync::atomic::Ordering;

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::App;
use crate::config::Transport;
use crate::domain::{Actor, Attempt, Delivery, Destination, Status};
use crate::error::{ApiError, ApiResult};
use crate::jwt::{self, Principal, ROLE_ADMIN, ROLE_WAREHOUSE};
use crate::store::{self, TimelineEntry};

const OPENAPI: &str = include_str!("../openapi/api-docs.json");

pub fn router(app: App) -> Router {
    Router::new()
        .route("/api/v1/deliveries", get(list))
        .route("/api/v1/deliveries/{id}", get(by_id))
        .route("/api/v1/deliveries/track/{code}", get(track))
        .route("/api/v1/deliveries/{id}/courier/advance", post(advance))
        .route("/api/v1/deliveries/{id}/courier/script", put(script))
        .route("/api/v1/deliveries/{id}/courier/paused", put(paused))
        .route("/api/v1/orders/{order_id}/delivery", get(by_order))
        .route("/api/v1/admin/deliveries/courier", get(courier_settings))
        .route("/v3/api-docs", get(openapi))
        .route("/actuator/health", get(health))
        .route("/mfe/delivery/{*path}", get(crate::mfe::serve))
        .fallback(|| async { ApiError::not_found("Not found") })
        .layer(axum::middleware::from_fn(crate::request_id::middleware))
        .with_state(app)
}

/// The authenticated caller.
pub struct Auth(pub Principal);

impl FromRequestParts<App> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let token = jwt::extract_token(header).ok_or_else(ApiError::unauthorized)?;
        if token.is_empty() {
            return Err(ApiError::unauthorized());
        }
        app.validator.authenticate(token).await.map(Auth)
    }
}

fn is_staff(principal: &Principal) -> bool {
    principal.has_any_role(&[ROLE_ADMIN, ROLE_WAREHOUSE])
}

fn can_view(principal: &Principal, delivery: &Delivery) -> bool {
    principal.username == delivery.username || is_staff(principal)
}

fn can_control(principal: &Principal, delivery: &Delivery) -> bool {
    principal.username == delivery.username || principal.is_admin()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryDto {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub tracking_code: String,
    pub status: Status,
    pub attempts: i32,
    pub max_attempts: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<Option<Destination>>,
    pub paused: bool,
    pub scripted: Vec<Attempt>,
    pub discrepancy: bool,
    pub next_step_at: Option<DateTime<Utc>>,
    pub estimated_delivery: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub events: Vec<TimelineEntry>,
}

async fn dto(app: &App, delivery: Delivery, public: bool) -> ApiResult<DeliveryDto> {
    let mut conn = app.pool.acquire().await?;
    let events = store::timeline(&mut conn, delivery.id).await?;
    let estimated_delivery = app.courier.estimate(&delivery);
    let next_step_at = if delivery.paused {
        None
    } else {
        delivery.next_step_at
    };
    Ok(DeliveryDto {
        id: delivery.id,
        order_id: (!public).then_some(delivery.order_id),
        username: (!public).then(|| delivery.username.clone()),
        tracking_code: delivery.tracking_code,
        status: delivery.status,
        attempts: delivery.attempts,
        max_attempts: delivery.max_attempts,
        destination: (!public).then_some(delivery.destination),
        paused: delivery.paused,
        scripted: delivery.script,
        discrepancy: delivery.discrepancy,
        next_step_at,
        estimated_delivery,
        created_at: delivery.created_at,
        updated_at: delivery.updated_at,
        events,
    })
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    status: Option<String>,
    username: Option<String>,
    page: Option<String>,
    size: Option<String>,
}

fn number(
    value: Option<&str>,
    name: &str,
    default: i64,
    range: std::ops::RangeInclusive<i64>,
) -> ApiResult<i64> {
    match value {
        None => Ok(default),
        Some(text) => text
            .parse()
            .ok()
            .filter(|n| range.contains(n))
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "{name} must be between {} and {}",
                    range.start(),
                    range.end()
                ))
            }),
    }
}

async fn list(
    State(app): State<App>,
    Auth(principal): Auth,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let status = match query.status.as_deref().filter(|s| !s.is_empty()) {
        None => None,
        Some(text) => Some(
            Status::parse(&text.to_ascii_uppercase())
                .ok_or_else(|| ApiError::bad_request(format!("Unknown delivery status: {text}")))?,
        ),
    };
    let page = number(query.page.as_deref(), "page", 0, 0..=100_000)?;
    let size = number(query.size.as_deref(), "size", 20, 1..=100)?;
    let username = if is_staff(&principal) {
        query.username.filter(|u| !u.is_empty())
    } else {
        match query.username.as_deref() {
            Some(other) if !other.is_empty() && other != principal.username => {
                return Err(ApiError::forbidden());
            }
            _ => Some(principal.username.clone()),
        }
    };
    let mut conn = app.pool.acquire().await?;
    let (deliveries, total) =
        store::list(&mut conn, username.as_deref(), status, page, size).await?;
    drop(conn);
    let mut content = Vec::with_capacity(deliveries.len());
    for delivery in deliveries {
        content.push(dto(&app, delivery, false).await?);
    }
    Ok(Json(json!({
        "content": content,
        "page": page,
        "size": size,
        "totalElements": total,
        "totalPages": (total + size - 1) / size,
    })))
}

fn visible(principal: &Principal, delivery: Option<Delivery>) -> ApiResult<Delivery> {
    let delivery = delivery.ok_or_else(|| ApiError::not_found("Delivery not found"))?;
    if !can_view(principal, &delivery) {
        return Err(ApiError::forbidden());
    }
    Ok(delivery)
}

async fn by_id(
    State(app): State<App>,
    Auth(principal): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<DeliveryDto>> {
    let id: i64 = id
        .parse()
        .map_err(|_| ApiError::bad_request("Invalid delivery id"))?;
    let mut conn = app.pool.acquire().await?;
    let found = store::by_id(&mut conn, id, false).await?;
    drop(conn);
    let delivery = visible(&principal, found)?;
    Ok(Json(dto(&app, delivery, false).await?))
}

async fn by_order(
    State(app): State<App>,
    Auth(principal): Auth,
    Path(order_id): Path<String>,
) -> ApiResult<Json<DeliveryDto>> {
    let order_id: i64 = order_id
        .parse()
        .map_err(|_| ApiError::bad_request("Invalid order id"))?;
    let mut conn = app.pool.acquire().await?;
    let found = store::by_order(&mut conn, order_id, false).await?;
    drop(conn);
    let delivery = visible(&principal, found)?;
    Ok(Json(dto(&app, delivery, false).await?))
}

async fn track(State(app): State<App>, Path(code): Path<String>) -> ApiResult<Json<DeliveryDto>> {
    let mut conn = app.pool.acquire().await?;
    let found = store::by_code(&mut conn, &code.to_ascii_uppercase()).await?;
    drop(conn);
    let delivery = found.ok_or_else(|| ApiError::not_found("Delivery not found"))?;
    Ok(Json(dto(&app, delivery, true).await?))
}

/// Loads the delivery locked for a control, checking access.
async fn controlled(
    tx: &mut sqlx::PgConnection,
    principal: &Principal,
    id: &str,
    check: fn(&Principal, &Delivery) -> bool,
) -> ApiResult<Delivery> {
    let id: i64 = id
        .parse()
        .map_err(|_| ApiError::bad_request("Invalid delivery id"))?;
    let delivery = store::by_id(tx, id, true)
        .await?
        .ok_or_else(|| ApiError::not_found("Delivery not found"))?;
    if !can_view(principal, &delivery) || !check(principal, &delivery) {
        return Err(ApiError::forbidden());
    }
    Ok(delivery)
}

async fn advance(
    State(app): State<App>,
    Auth(principal): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<DeliveryDto>> {
    let now = Utc::now();
    let mut tx = app.pool.begin().await?;
    let delivery = controlled(&mut tx, &principal, &id, can_view).await?;
    if delivery.status == Status::Booked {
        return Err(ApiError::conflict(
            "The warehouse has not handed the parcel over yet",
        ));
    }
    let Some(moved) = app
        .courier
        .step(&mut tx, &delivery, Actor::Tester, now)
        .await?
    else {
        return Err(ApiError::conflict("Delivery is finished"));
    };
    tx.commit().await?;
    Ok(Json(dto(&app, moved, false).await?))
}

#[derive(Debug, Deserialize)]
pub struct ScriptBody {
    attempts: Option<Vec<String>>,
}

async fn script(
    State(app): State<App>,
    Auth(principal): Auth,
    Path(id): Path<String>,
    body: Option<Json<ScriptBody>>,
) -> ApiResult<Json<DeliveryDto>> {
    let attempts = body
        .and_then(|Json(body)| body.attempts)
        .ok_or_else(|| ApiError::bad_request("attempts is required"))?;
    let script: Vec<Attempt> = attempts
        .iter()
        .map(|a| {
            Attempt::parse(&a.to_ascii_uppercase()).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "Unknown attempt outcome: {a} (use DELIVER or FAIL)"
                ))
            })
        })
        .collect::<ApiResult<_>>()?;
    let now = Utc::now();
    let mut tx = app.pool.begin().await?;
    let delivery = controlled(&mut tx, &principal, &id, can_control).await?;
    if delivery.status.is_terminal() {
        return Err(ApiError::conflict("Delivery is finished"));
    }
    let remaining = usize::try_from(delivery.max_attempts - delivery.attempts).unwrap_or(0);
    if script.is_empty() || script.len() > remaining {
        return Err(ApiError::bad_request(format!(
            "attempts must hold 1 to {remaining} outcome(s)"
        )));
    }
    store::set_controls(
        &mut tx,
        delivery.id,
        delivery.paused,
        &script,
        delivery.next_step_at,
        now,
    )
    .await?;
    let updated = store::by_id(&mut tx, delivery.id, false)
        .await?
        .expect("row");
    tx.commit().await?;
    Ok(Json(dto(&app, updated, false).await?))
}

#[derive(Debug, Deserialize)]
pub struct PausedBody {
    paused: Option<bool>,
}

async fn paused(
    State(app): State<App>,
    Auth(principal): Auth,
    Path(id): Path<String>,
    body: Option<Json<PausedBody>>,
) -> ApiResult<Json<DeliveryDto>> {
    let paused = body
        .and_then(|Json(body)| body.paused)
        .ok_or_else(|| ApiError::bad_request("paused is required"))?;
    let now = Utc::now();
    let mut tx = app.pool.begin().await?;
    let delivery = controlled(&mut tx, &principal, &id, can_control).await?;
    if delivery.status.is_terminal() {
        return Err(ApiError::conflict("Delivery is finished"));
    }
    // Resuming restarts the clock, so the next step comes one interval later.
    let next = if !paused && delivery.paused && delivery.status.is_moving() {
        Some(app.courier.next_step(now))
    } else {
        delivery.next_step_at
    };
    store::set_controls(&mut tx, delivery.id, paused, &delivery.script, next, now).await?;
    let updated = store::by_id(&mut tx, delivery.id, false)
        .await?
        .expect("row");
    tx.commit().await?;
    Ok(Json(dto(&app, updated, false).await?))
}

async fn courier_settings(State(app): State<App>, Auth(principal): Auth) -> ApiResult<Json<Value>> {
    if !principal.is_admin() {
        return Err(ApiError::forbidden());
    }
    let c = &app.courier.config;
    Ok(Json(json!({
        "enabled": c.enabled,
        "stepIntervalSeconds": c.step_interval.as_secs_f64(),
        "jitterSeconds": c.jitter.as_secs_f64(),
        "failureRate": c.failure_rate,
        "maxAttempts": c.max_attempts,
    })))
}

/// The `OpenAPI` document; the server URL is the caller's origin, so "Try it out" in the
/// backend's Swagger UI goes through the gateway.
async fn openapi(headers: HeaderMap) -> Response {
    let mut document: Value = serde_json::from_str(OPENAPI).expect("valid OpenAPI document");
    let forwarded = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(',').next().unwrap_or(v).trim().to_owned())
    };
    if let Some(host) = forwarded("x-forwarded-host").or_else(|| forwarded("host")) {
        let proto = forwarded("x-forwarded-proto").unwrap_or_else(|| "http".to_owned());
        document["servers"] =
            json!([{ "url": format!("{proto}://{host}"), "description": "Generated server url" }]);
    }
    Json(document).into_response()
}

async fn health(State(app): State<App>) -> Response {
    let database = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&app.pool)
        .await
        .is_ok();
    let broker = if app.events_transport == Transport::Broker {
        if app.broker_connected.load(Ordering::Relaxed) {
            "UP"
        } else {
            "DOWN"
        }
    } else {
        "DISABLED"
    };
    let status = if database {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if database { "UP" } else { "DOWN" },
            "components": {
                "db": { "status": if database { "UP" } else { "DOWN" } },
                "broker": { "status": broker },
            }
        })),
    )
        .into_response()
}
