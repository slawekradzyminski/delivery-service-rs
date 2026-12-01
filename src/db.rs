//! The connection pool (every connection works in the service's schema) and migrations.

use std::str::FromStr;
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgConnection, PgPool};

use crate::config::DbConfig;

pub fn pool(config: &DbConfig) -> Result<PgPool, sqlx::Error> {
    let mut options = PgConnectOptions::from_str(&config.url)?
        .options([("search_path", config.schema.as_str())])
        .application_name("delivery-service-rs");
    if let Some(username) = &config.username {
        options = options.username(username);
    }
    if let Some(password) = &config.password {
        options = options.password(password);
    }
    Ok(PgPoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(options))
}

/// Creates the schema when it is missing (in the stack the `delivery` role already owns it)
/// and applies the embedded migrations; their history lives in the schema too.
pub async fn migrate(conn: &mut PgConnection, schema: &str) -> Result<(), sqlx::Error> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
            .bind(schema)
            .fetch_one(&mut *conn)
            .await?;
    if !exists {
        // The schema name is validated by the configuration (lower-case letters, underscores).
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&mut *conn)
            .await?;
    }
    sqlx::migrate!("./migrations")
        .run(conn)
        .await
        .map_err(|error| sqlx::Error::Migrate(Box::new(error)))
}
