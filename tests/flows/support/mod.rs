//! Flow-test support: a disposable PostgreSQL container (one per test binary, removed when the
//! process exits; `TEST_DATABASE_URL` points at an existing server instead), a fresh database
//! per test, a fake backend (JWKS, event feed, order snapshots) and RS256 access tokens. The
//! background jobs are not started: tests drive the courier and the feed explicitly.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use delivery_service_rs::backend::FeedEvent;
use delivery_service_rs::config::Config;
use delivery_service_rs::events::Outcome;
use delivery_service_rs::{App, api, db};
use http_body_util::BodyExt;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tower::ServiceExt;
use uuid::Uuid;

const KEY: &str = include_str!("test-key.pem");
const OTHER_KEY: &str = include_str!("other-key.pem");
const MODULUS: &str = include_str!("test-key.n");
pub const KID: &str = "test-key";
pub const SERVICE_TOKEN: &str = "test-delivery-token";

/// The stack's PostgreSQL image (awesome-localstack's Compose pin).
pub const POSTGRES_IMAGE: &str =
    "postgres:19.0-trixie@sha256:4ea94de574c17f0372722806c949757050fbb1cd7648410fe45d6bba275cc00e";

struct Database {
    host: String,
    port: u16,
    user: String,
    password: String,
}

static DATABASE: OnceLock<Database> = OnceLock::new();
static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn docker_available() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Without Docker: fail in CI, skip loudly elsewhere.
pub fn skip_without_docker(what: &str) -> ! {
    assert!(
        std::env::var_os("CI").is_none(),
        "Docker is required for the {what} in CI"
    );
    let _ = writeln!(
        std::io::stderr(),
        "\nSKIPPED: the {what} need Docker; none of them ran\n"
    );
    std::process::exit(0);
}

fn database() -> &'static Database {
    DATABASE.get_or_init(|| {
        if let Ok(url) = std::env::var("TEST_DATABASE_URL") {
            let rest = url.trim_start_matches("postgres://");
            let (credentials, location) = rest.split_once('@').expect("user:password@host:port");
            let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
            let location = location.split('/').next().unwrap();
            let (host, port) = location.split_once(':').unwrap_or((location, "5432"));
            return Database {
                host: host.into(),
                port: port.parse().unwrap(),
                user: user.into(),
                password: password.into(),
            };
        }
        if !docker_available() {
            skip_without_docker("flow tests");
        }
        let port = start_container(
            &format!("delivery-service-rs-test-postgres-{}", std::process::id()),
            &["-e", "POSTGRES_PASSWORD=test"],
            POSTGRES_IMAGE,
            &["-c", "max_connections=400", "-c", "fsync=off"],
            5432,
        );
        Database {
            host: "127.0.0.1".into(),
            port,
            user: "postgres".into(),
            password: "test".into(),
        }
    })
}

/// Starts a container removed when this process exits; returns the host port of `port`.
pub fn start_container(name: &str, env: &[&str], image: &str, args: &[&str], port: u16) -> u16 {
    let started = Command::new("docker")
        .args(["run", "-d", "--rm", "--name", name])
        .args(env)
        .args(["-p", &format!("127.0.0.1::{port}")])
        .arg(image)
        .args(args)
        .output()
        .expect("docker run");
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    Command::new("sh")
        .arg("-c")
        .arg(format!(
            "while kill -0 {} 2>/dev/null; do sleep 1; done; docker rm -f {name} >/dev/null 2>&1",
            std::process::id()
        ))
        .spawn()
        .expect("watcher");
    let mapping = Command::new("docker")
        .args(["port", name, &format!("{port}/tcp")])
        .output()
        .expect("docker port");
    String::from_utf8(mapping.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .rsplit(':')
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

async fn fresh_database() -> HashMap<String, String> {
    let db = database();
    let options = sqlx::postgres::PgConnectOptions::new()
        .host(&db.host)
        .port(db.port)
        .username(&db.user)
        .password(&db.password)
        .database("postgres");
    let mut admin = None;
    for _ in 0..120 {
        if let Ok(connection) = PgConnection::connect_with(&options).await {
            admin = Some(connection);
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let mut admin = admin.expect("PostgreSQL did not start");
    let name = format!(
        "t{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    HashMap::from([
        (
            "DATABASE_URL".to_owned(),
            format!("postgres://{}:{}/{name}", db.host, db.port),
        ),
        ("DATABASE_USERNAME".to_owned(), db.user.clone()),
        ("DATABASE_PASSWORD".to_owned(), db.password.clone()),
    ])
}

// ---------------------------------------------------------------- fake backend

#[derive(Default)]
struct Inner {
    events: Vec<Value>,
    cities: HashMap<i64, String>,
    feed_down: bool,
    jwks_down: bool,
    tokens_seen: Vec<Option<String>>,
}

#[derive(Clone)]
pub struct FakeBackend {
    inner: Arc<Mutex<Inner>>,
    pub url: String,
}

type Shared = Arc<Mutex<Inner>>;

fn record_token(inner: &mut Inner, headers: &axum::http::HeaderMap) {
    inner.tokens_seen.push(
        headers
            .get("x-service-token")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned),
    );
}

async fn jwks_handler(State(inner): State<Shared>, headers: axum::http::HeaderMap) -> Response {
    let mut inner = inner.lock().unwrap();
    record_token(&mut inner, &headers);
    if inner.jwks_down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    axum::Json(jwks()).into_response()
}

async fn events_handler(
    State(inner): State<Shared>,
    headers: axum::http::HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mut inner = inner.lock().unwrap();
    record_token(&mut inner, &headers);
    if inner.feed_down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let after: i64 = query.get("after").and_then(|a| a.parse().ok()).unwrap_or(0);
    let limit: usize = query
        .get("limit")
        .and_then(|a| a.parse().ok())
        .unwrap_or(100);
    let types: Vec<&str> = query
        .get("types")
        .map_or_else(Vec::new, |t| t.split(',').collect());
    let matching: Vec<&Value> = inner
        .events
        .iter()
        .filter(|e| e["sequence"].as_i64().unwrap() > after)
        .filter(|e| types.is_empty() || types.contains(&e["type"].as_str().unwrap_or("")))
        .collect();
    let page: Vec<Value> = matching.iter().take(limit).map(|e| (*e).clone()).collect();
    let next = page
        .last()
        .map_or(after, |e| e["sequence"].as_i64().unwrap());
    axum::Json(json!({"events": page, "nextCursor": next, "hasMore": matching.len() > limit}))
        .into_response()
}

async fn order_handler(
    State(inner): State<Shared>,
    headers: axum::http::HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let mut inner = inner.lock().unwrap();
    record_token(&mut inner, &headers);
    match inner.cities.get(&id) {
        Some(city) => axum::Json(json!({
            "id": id,
            "shippingAddress": {"street": "1 Main St", "city": city, "zipCode": "00-001", "country": "Poland"}
        }))
        .into_response(),
        None => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "Order not found"})))
            .into_response(),
    }
}

impl FakeBackend {
    pub async fn start() -> Self {
        let inner: Shared = Arc::default();
        let router = Router::new()
            .route("/internal/v1/jwks.json", get(jwks_handler))
            .route("/internal/v1/events", get(events_handler))
            .route("/internal/v1/orders/{id}", get(order_handler))
            .with_state(inner.clone());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { inner, url }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        f(&mut self.inner.lock().unwrap())
    }

    /// Appends an event to the feed; returns it.
    pub fn publish(&self, mut event: Value) -> Value {
        self.with(|inner| {
            event["sequence"] = json!(inner.events.len() as i64 + 1);
            inner.events.push(event.clone());
            event
        })
    }

    pub fn city(&self, order_id: i64, city: &str) {
        self.with(|inner| inner.cities.insert(order_id, city.into()));
    }

    pub fn set_feed_down(&self, down: bool) {
        self.with(|inner| inner.feed_down = down);
    }

    pub fn set_jwks_down(&self, down: bool) {
        self.with(|inner| inner.jwks_down = down);
    }

    pub fn tokens_seen(&self) -> Vec<Option<String>> {
        self.with(|inner| inner.tokens_seen.clone())
    }
}

pub fn jwks() -> Value {
    json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256", "kid": KID, "n": MODULUS.trim(), "e": "AQAB"}]})
}

// ---------------------------------------------------------------- events

/// A feed event of `kind` for `order_id`, owned by `username`, that just happened.
pub fn event(kind: &str, order_id: i64, username: &str) -> Value {
    json!({
        "id": Uuid::new_v4().to_string(),
        "type": kind,
        "occurredAt": Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        "orderId": order_id,
        "username": username,
        "data": {"orderId": order_id, "status": "PAID", "totalAmount": 20.00},
        "requestId": null, "traceId": null, "spanId": null
    })
}

pub fn feed_event(value: &Value) -> FeedEvent {
    FeedEvent::from_json(value).unwrap()
}

// ---------------------------------------------------------------- tokens

pub fn sign(pem: &str, kid: &str, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(
        &header,
        claims,
        &EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap(),
    )
    .unwrap()
}

pub fn token(username: &str, roles: &[&str]) -> String {
    let auth: Vec<Value> = roles.iter().map(|r| json!({"authority": r})).collect();
    sign(
        KEY,
        KID,
        &json!({"sub": username, "auth": auth, "iat": Utc::now().timestamp(), "exp": Utc::now().timestamp() + 3600}),
    )
}

pub fn client(username: &str) -> String {
    token(username, &["ROLE_CLIENT"])
}

pub fn admin() -> String {
    token("admin", &["ROLE_ADMIN"])
}

pub fn warehouse() -> String {
    token("warehouse", &["ROLE_WAREHOUSE"])
}

pub fn forged(username: &str) -> String {
    sign(
        OTHER_KEY,
        KID,
        &json!({"sub": username, "auth": [{"authority": "ROLE_ADMIN"}], "exp": Utc::now().timestamp() + 3600}),
    )
}

pub fn expired(username: &str) -> String {
    sign(
        KEY,
        KID,
        &json!({"sub": username, "auth": [{"authority": "ROLE_CLIENT"}], "exp": Utc::now().timestamp() - 60}),
    )
}

// ---------------------------------------------------------------- the service

pub struct TestApp {
    pub app: App,
    pub config: Config,
    pub backend: FakeBackend,
}

pub struct Answer {
    pub status: StatusCode,
    pub body: Value,
    pub headers: axum::http::HeaderMap,
}

impl TestApp {
    pub async fn start() -> Self {
        Self::with(&[]).await
    }

    pub async fn with(overrides: &[(&str, &str)]) -> Self {
        let backend = FakeBackend::start().await;
        let mut env = fresh_database().await;
        env.insert("BACKEND_BASE_URL".into(), backend.url.clone());
        env.insert("DELIVERY_SERVICE_TOKEN".into(), SERVICE_TOKEN.into());
        env.insert("DELIVERY_COURIER_FAILURE_RATE".into(), "0".into());
        for (key, value) in overrides {
            env.insert((*key).into(), (*value).into());
        }
        let config = Config::from_map(&env).unwrap();
        let pool = db::pool(&config.db).unwrap();
        let mut conn = pool.acquire().await.unwrap();
        db::migrate(&mut conn, &config.db.schema).await.unwrap();
        drop(conn);
        let app = App::new(&config, pool);
        Self {
            app,
            config,
            backend,
        }
    }

    pub async fn process(&self, event: &Value) -> Outcome {
        self.app
            .processor
            .process(&feed_event(event), Utc::now())
            .await
            .unwrap()
    }

    /// Publishes and applies an event; returns it.
    pub async fn shop(&self, kind: &str, order_id: i64, username: &str) -> Value {
        let event = event(kind, order_id, username);
        assert_eq!(
            self.process(&event).await,
            Outcome::Applied,
            "{kind} {order_id}"
        );
        event
    }

    /// A delivery of `username`'s order handed over to the courier; returns its id.
    pub async fn shipped(&self, order_id: i64, username: &str) -> i64 {
        self.shop("order.paid", order_id, username).await;
        self.shop("shipment.shipped", order_id, username).await;
        self.delivery_id(order_id).await
    }

    pub async fn delivery_id(&self, order_id: i64) -> i64 {
        sqlx::query_scalar("SELECT id FROM deliveries WHERE order_id = $1")
            .bind(order_id)
            .fetch_one(&self.app.pool)
            .await
            .unwrap()
    }

    pub async fn status(&self, order_id: i64) -> String {
        sqlx::query_scalar("SELECT status FROM deliveries WHERE order_id = $1")
            .bind(order_id)
            .fetch_one(&self.app.pool)
            .await
            .unwrap()
    }

    /// Runs the courier as if `seconds` had passed.
    pub async fn courier_after(&self, seconds: i64) -> usize {
        self.app
            .courier
            .run_due(
                &self.app.pool,
                Utc::now() + chrono::Duration::seconds(seconds),
            )
            .await
            .unwrap()
    }

    pub async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let request = match body {
            Some(body) => request
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = api::router(self.app.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Answer {
            status,
            body,
            headers,
        }
    }

    pub async fn get(&self, path: &str, token: Option<&str>) -> Answer {
        self.call("GET", path, token, None).await
    }
}

pub fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}
