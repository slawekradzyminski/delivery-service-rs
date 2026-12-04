-- Feed events that can never be applied (no id, no order id). They are kept with the reason so
-- they are visible and can be applied again after a fix: delete the processed_events row (when
-- the event has an id) and move the cursor back before the sequence.

CREATE TABLE parked_events (
    id        BIGSERIAL PRIMARY KEY,
    event_id  UUID,
    sequence  BIGINT      NOT NULL,
    type      TEXT        NOT NULL,
    order_id  BIGINT,
    data      TEXT        NOT NULL,
    reason    TEXT        NOT NULL,
    parked_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX parked_events_event_id_idx ON parked_events (event_id);
