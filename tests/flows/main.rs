//! Flow tests: the service against a real PostgreSQL and a fake backend.

#![expect(
    clippy::cast_possible_wrap,
    clippy::zombie_processes,
    dead_code,
    reason = "test code: small casts of counters, a watcher process that outlives the test \
              binary on purpose, and shared helpers not every flow uses"
)]

mod support;

mod courier;
mod events;
mod feed;
mod http;
