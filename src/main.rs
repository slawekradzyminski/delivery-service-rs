//! Entry point. `delivery-service-rs healthcheck` probes the local `/actuator/health` and exits
//! 0 when it answers 200: the distroless image has no shell for a Compose probe.

use std::process::ExitCode;

use delivery_service_rs::App;
use delivery_service_rs::config::Config;
use delivery_service_rs::{api, db};

fn main() -> ExitCode {
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("healthcheck" | "health")
    ) {
        return health_probe();
    }
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("delivery-service-rs: {error}");
            return ExitCode::FAILURE;
        }
    };
    init_logging(config.json_logs);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Tokio runtime");
    runtime.block_on(run(config))
}

fn init_logging(json: bool) {
    let filter = tracing_subscriber::EnvFilter::try_from_env("LOG_LEVEL")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sqlx=warn"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if json {
        builder.json().flatten_event(true).init();
    } else {
        builder.init();
    }
}

async fn run(config: Config) -> ExitCode {
    tracing::info!("Starting delivery-service-rs {}", env!("CARGO_PKG_VERSION"));
    if config.service_token.is_none() {
        tracing::warn!("DELIVERY_SERVICE_TOKEN is not set: access tokens cannot be verified");
    }
    delivery_service_rs::bugs::init(config.bug_mode);
    if config.bug_mode {
        tracing::warn!("Bug mode is ON: planted defects are active (training only)");
    }
    let pool = match db::pool(&config.db) {
        Ok(pool) => pool,
        Err(error) => {
            tracing::error!("Invalid database configuration: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut migrated = false;
    for _ in 0..30 {
        match pool.acquire().await {
            Ok(mut conn) => match db::migrate(&mut conn, &config.db.schema).await {
                Ok(()) => {
                    migrated = true;
                    break;
                }
                Err(error) => {
                    tracing::error!("Database migration failed: {error}");
                    return ExitCode::FAILURE;
                }
            },
            Err(error) => {
                tracing::warn!("Database not reachable yet: {error}");
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        }
    }
    if !migrated {
        tracing::error!("Cannot connect to the database");
        return ExitCode::FAILURE;
    }
    let app = App::new(&config, pool);
    let mut jobs = tokio::task::JoinSet::new();
    app.start_background(&config, &mut jobs);
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", config.port)).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!("Cannot listen on port {}: {error}", config.port);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!("delivery-service-rs listening on port {}", config.port);
    let served = axum::serve(listener, api::router(app.clone()))
        .with_graceful_shutdown(shutdown_signal())
        .await;
    jobs.shutdown().await;
    app.pool.close().await;
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("Server failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn shutdown_signal() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! {
            _ = interrupt => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = interrupt.await;
    tracing::info!("Shutting down");
}

fn health_probe() -> ExitCode {
    use std::io::{Read, Write};
    let port = std::env::var("SERVER_PORT").unwrap_or_else(|_| "4006".to_owned());
    let probe = || -> std::io::Result<bool> {
        let address = format!("127.0.0.1:{port}");
        let mut stream = std::net::TcpStream::connect_timeout(
            &address.parse().map_err(std::io::Error::other)?,
            std::time::Duration::from_secs(3),
        )?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
        stream.write_all(b"GET /actuator/health HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
        let mut head = [0u8; 12];
        stream.read_exact(&mut head)?;
        Ok(head.starts_with(b"HTTP/1.") && &head[9..12] == b"200")
    };
    match probe() {
        Ok(true) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}
