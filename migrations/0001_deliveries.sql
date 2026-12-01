-- One delivery per paid order, its timeline, and the event-consumer bookkeeping.

CREATE TABLE deliveries (
    id                  BIGSERIAL PRIMARY KEY,
    order_id            BIGINT      NOT NULL UNIQUE,
    username            TEXT        NOT NULL,
    tracking_code       TEXT        NOT NULL UNIQUE,
    status              TEXT        NOT NULL,
    attempts            INTEGER     NOT NULL DEFAULT 0,
    max_attempts        INTEGER     NOT NULL,
    destination_city    TEXT,
    destination_zip     TEXT,
    destination_country TEXT,
    paused              BOOLEAN     NOT NULL DEFAULT FALSE,
    script              TEXT[]      NOT NULL DEFAULT '{}',
    discrepancy         BOOLEAN     NOT NULL DEFAULT FALSE,
    next_step_at        TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL,
    updated_at          TIMESTAMPTZ NOT NULL,
    CONSTRAINT deliveries_status_check CHECK (status IN (
        'BOOKED', 'PACKED', 'IN_TRANSIT', 'OUT_FOR_DELIVERY', 'FAILED_ATTEMPT',
        'RETURNING', 'DELIVERED', 'RETURNED', 'CANCELLED'))
);

CREATE INDEX deliveries_due_idx ON deliveries (next_step_at) WHERE next_step_at IS NOT NULL;
CREATE INDEX deliveries_username_idx ON deliveries (username, id DESC);

CREATE TABLE delivery_events (
    id              BIGSERIAL PRIMARY KEY,
    delivery_id     BIGINT      NOT NULL REFERENCES deliveries (id) ON DELETE CASCADE,
    status          TEXT        NOT NULL,
    location        TEXT        NOT NULL,
    description     TEXT        NOT NULL,
    actor           TEXT        NOT NULL,
    source_event_id UUID,
    occurred_at     TIMESTAMPTZ NOT NULL
);

CREATE INDEX delivery_events_delivery_idx ON delivery_events (delivery_id, id);

CREATE TABLE processed_events (
    event_id     UUID PRIMARY KEY,
    processed_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE event_cursors (
    consumer      TEXT PRIMARY KEY,
    last_sequence BIGINT      NOT NULL,
    updated_at    TIMESTAMPTZ NOT NULL
);
