//! SQL for deliveries, their timeline and the event-consumer bookkeeping. Every function takes
//! a connection, so callers decide the transaction.

use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::domain::{Actor, Attempt, Delivery, Destination, Status, Transition};

const COLUMNS: &str = "id, order_id, username, tracking_code, status, attempts, max_attempts, \
     destination_city, destination_zip, destination_country, paused, script, discrepancy, \
     next_step_at, created_at, updated_at";

/// One entry of a delivery's timeline.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEntry {
    pub status: Status,
    pub location: String,
    pub description: String,
    pub actor: String,
    pub occurred_at: DateTime<Utc>,
}

fn delivery(row: &PgRow) -> Result<Delivery, sqlx::Error> {
    let status: String = row.try_get("status")?;
    let script: Vec<String> = row.try_get("script")?;
    let city: Option<String> = row.try_get("destination_city")?;
    let zip: Option<String> = row.try_get("destination_zip")?;
    let country: Option<String> = row.try_get("destination_country")?;
    let destination =
        (city.is_some() || zip.is_some() || country.is_some()).then_some(Destination {
            city,
            zip_code: zip,
            country,
        });
    Ok(Delivery {
        id: row.try_get("id")?,
        order_id: row.try_get("order_id")?,
        username: row.try_get("username")?,
        tracking_code: row.try_get("tracking_code")?,
        status: Status::parse(&status)
            .ok_or_else(|| sqlx::Error::Decode(format!("unknown status {status}").into()))?,
        attempts: row.try_get("attempts")?,
        max_attempts: row.try_get("max_attempts")?,
        destination,
        paused: row.try_get("paused")?,
        script: script.iter().filter_map(|a| Attempt::parse(a)).collect(),
        discrepancy: row.try_get("discrepancy")?,
        next_step_at: row.try_get("next_step_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn one(
    conn: &mut PgConnection,
    filter: &str,
    lock: bool,
    bind: impl FnOnce(
        sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
    ) -> sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
) -> Result<Option<Delivery>, sqlx::Error> {
    let lock = if lock { " FOR UPDATE" } else { "" };
    let sql = format!("SELECT {COLUMNS} FROM deliveries WHERE {filter}{lock}");
    let row = bind(sqlx::query(sqlx::AssertSqlSafe(sql)))
        .fetch_optional(&mut *conn)
        .await?;
    row.as_ref().map(delivery).transpose()
}

pub async fn by_id(
    conn: &mut PgConnection,
    id: i64,
    lock: bool,
) -> Result<Option<Delivery>, sqlx::Error> {
    one(conn, "id = $1", lock, |q| q.bind(id)).await
}

pub async fn by_order(
    conn: &mut PgConnection,
    order_id: i64,
    lock: bool,
) -> Result<Option<Delivery>, sqlx::Error> {
    one(conn, "order_id = $1", lock, |q| q.bind(order_id)).await
}

pub async fn by_code(conn: &mut PgConnection, code: &str) -> Result<Option<Delivery>, sqlx::Error> {
    let code = code.to_owned();
    one(conn, "tracking_code = $1", false, |q| q.bind(code)).await
}

/// Creates the order's delivery in `BOOKED` unless it exists; returns it locked either way and
/// whether it was created.
pub async fn book(
    conn: &mut PgConnection,
    order_id: i64,
    username: &str,
    max_attempts: i32,
    destination: Option<&Destination>,
    source_event_id: Option<Uuid>,
    now: DateTime<Utc>,
) -> Result<(Delivery, bool), sqlx::Error> {
    let destination = destination.cloned().unwrap_or(Destination {
        city: None,
        zip_code: None,
        country: None,
    });
    // A clash of the random code is retried with a fresh one.
    for _ in 0..5 {
        let code = crate::domain::tracking_code(rand::random());
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO deliveries (order_id, username, tracking_code, status, max_attempts, \
             destination_city, destination_zip, destination_country, created_at, updated_at) \
             VALUES ($1, $2, $3, 'BOOKED', $4, $5, $6, $7, $8, $8) \
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(order_id)
        .bind(username)
        .bind(&code)
        .bind(max_attempts)
        .bind(&destination.city)
        .bind(&destination.zip_code)
        .bind(&destination.country)
        .bind(now)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = inserted {
            let (location, description) = crate::domain::booked_entry();
            append(
                conn,
                id,
                Status::Booked,
                &location,
                &description,
                Actor::Shop,
                source_event_id,
                now,
            )
            .await?;
            let created = by_id(conn, id, true).await?.expect("inserted row");
            return Ok((created, true));
        }
        if let Some(existing) = by_order(conn, order_id, true).await? {
            return Ok((existing, false));
        }
    }
    Err(sqlx::Error::Protocol("no free tracking code".into()))
}

#[allow(clippy::too_many_arguments)]
async fn append(
    conn: &mut PgConnection,
    delivery_id: i64,
    status: Status,
    location: &str,
    description: &str,
    actor: Actor,
    source_event_id: Option<Uuid>,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO delivery_events (delivery_id, status, location, description, actor, \
         source_event_id, occurred_at) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(delivery_id)
    .bind(status.as_str())
    .bind(location)
    .bind(description)
    .bind(actor.as_str())
    .bind(source_event_id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Writes a transition and its timeline entry; returns the updated delivery.
pub async fn apply(
    conn: &mut PgConnection,
    current: &Delivery,
    transition: &Transition,
    actor: Actor,
    next_step_at: Option<DateTime<Utc>>,
    source_event_id: Option<Uuid>,
    now: DateTime<Utc>,
) -> Result<Delivery, sqlx::Error> {
    let script: Vec<&str> = transition.script.iter().map(|a| a.as_str()).collect();
    sqlx::query(
        "UPDATE deliveries SET status = $2, attempts = $3, script = $4, discrepancy = $5, \
         next_step_at = $6, updated_at = $7 WHERE id = $1",
    )
    .bind(current.id)
    .bind(transition.to.as_str())
    .bind(transition.attempts)
    .bind(&script)
    .bind(transition.discrepancy)
    .bind(next_step_at)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    append(
        conn,
        current.id,
        transition.to,
        &transition.location,
        &transition.description,
        actor,
        source_event_id,
        now,
    )
    .await?;
    Ok(by_id(conn, current.id, false).await?.expect("updated row"))
}

pub async fn set_controls(
    conn: &mut PgConnection,
    id: i64,
    paused: bool,
    script: &[Attempt],
    next_step_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let script: Vec<&str> = script.iter().map(|a| a.as_str()).collect();
    sqlx::query(
        "UPDATE deliveries SET paused = $2, script = $3, next_step_at = $4, updated_at = $5 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(paused)
    .bind(&script)
    .bind(next_step_at)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn timeline(
    conn: &mut PgConnection,
    delivery_id: i64,
) -> Result<Vec<TimelineEntry>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT status, location, description, actor, occurred_at FROM delivery_events \
         WHERE delivery_id = $1 ORDER BY id",
    )
    .bind(delivery_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|row| {
            let status: String = row.try_get("status")?;
            Ok(TimelineEntry {
                status: Status::parse(&status).unwrap_or(Status::Booked),
                location: row.try_get("location")?,
                description: row.try_get("description")?,
                actor: row.try_get("actor")?,
                occurred_at: row.try_get("occurred_at")?,
            })
        })
        .collect()
}

/// A page of deliveries, newest first; returns the page and the total count.
pub async fn list(
    conn: &mut PgConnection,
    username: Option<&str>,
    status: Option<Status>,
    page: i64,
    size: i64,
) -> Result<(Vec<Delivery>, i64), sqlx::Error> {
    let filter = "($1::text IS NULL OR username = $1) AND ($2::text IS NULL OR status = $2)";
    let status = status.map(Status::as_str);
    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM deliveries WHERE {filter}"
    )))
    .bind(username)
    .bind(status)
    .fetch_one(&mut *conn)
    .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM deliveries WHERE {filter} ORDER BY id DESC LIMIT $3 OFFSET $4"
    )))
    .bind(username)
    .bind(status)
    .bind(size)
    .bind(page * size)
    .fetch_all(&mut *conn)
    .await?;
    Ok((rows.iter().map(delivery).collect::<Result<_, _>>()?, total))
}

/// Moving, unpaused deliveries whose step is due, locked; rows another worker holds are
/// skipped.
pub async fn due(
    conn: &mut PgConnection,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<Delivery>, sqlx::Error> {
    // Bug mode B47.
    let sql = if crate::bugs::on(crate::bugs::Bug::B47) {
        format!(
            "SELECT {COLUMNS} FROM deliveries WHERE next_step_at <= $1 \
             ORDER BY next_step_at LIMIT $2 FOR UPDATE SKIP LOCKED"
        )
    } else {
        format!(
            "SELECT {COLUMNS} FROM deliveries WHERE next_step_at <= $1 AND NOT paused \
         ORDER BY next_step_at LIMIT $2 FOR UPDATE SKIP LOCKED"
        )
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(now)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;
    rows.iter().map(delivery).collect()
}

/// Records the event id; false when it was already recorded.
pub async fn mark_processed(
    conn: &mut PgConnection,
    event_id: Uuid,
    now: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO processed_events (event_id, processed_at) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(event_id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Keeps a feed event that can never be applied, with the reason, and records its id (when it
/// has one) as processed. Re-apply it (after a fix) by deleting its `processed_events` row and
/// moving the cursor back before its sequence. Nothing happens for an id already processed.
pub async fn park(
    conn: &mut PgConnection,
    event: &crate::backend::FeedEvent,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    if let Some(id) = event.id
        && !mark_processed(&mut tx, id, now).await?
    {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO parked_events (event_id, sequence, type, order_id, data, reason, parked_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(event.id)
    .bind(event.sequence)
    .bind(event.kind.as_deref().unwrap_or("null"))
    .bind(event.order_id)
    .bind(event.data.to_string())
    .bind(reason)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

pub async fn cursor(conn: &mut PgConnection, consumer: &str) -> Result<i64, sqlx::Error> {
    Ok(
        sqlx::query_scalar("SELECT last_sequence FROM event_cursors WHERE consumer = $1")
            .bind(consumer)
            .fetch_optional(&mut *conn)
            .await?
            .unwrap_or(0),
    )
}

pub async fn set_cursor(
    conn: &mut PgConnection,
    consumer: &str,
    sequence: i64,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO event_cursors (consumer, last_sequence, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (consumer) DO UPDATE SET last_sequence = EXCLUDED.last_sequence, \
         updated_at = EXCLUDED.updated_at",
    )
    .bind(consumer)
    .bind(sequence)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
