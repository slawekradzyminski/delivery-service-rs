# delivery-service-rs

Last-mile deliveries for the [awesome-localstack](https://github.com/slawekradzyminski/awesome-localstack)
shop: every paid order gets a delivery, a simulated courier moves it to the customer's door (or
back to the sender), and a tracking micro-frontend shows it inside the shop's frontend.

It is an independent product: it reads the shop's commerce events, never writes to the shop,
and ships its own UI.

| Item | Value |
| --- | --- |
| Stack | Rust (axum, sqlx, fe2o3-amqp), PostgreSQL; micro-frontend in TypeScript + Lit |
| Port | 4006 |
| Image | `slawekradzyminski/delivery-service-rs` (distroless, amd64 + arm64) |
| Healthcheck | `/delivery-service-rs healthcheck` (probes `GET /actuator/health`) |
| OpenAPI | `GET /v3/api-docs` ("Delivery service"); behind the gateway `/delivery/v3/api-docs` |
| Micro-frontend | `GET /mfe/delivery/remote.js` |

## Domain

```text
            order.paid                    shipment.shipped (handover)
  (none) ─────────────▶ BOOKED ───────────────────────────▶ PACKED
                          │ order.cancelled                    │ courier step
                          ▼                                    ▼
                      CANCELLED                            IN_TRANSIT
                                                               │ courier step
                                                               ▼
                                     ┌──────────────── OUT_FOR_DELIVERY ◀───────┐
                         success     │                         │ failure        │ step (attempt < max)
                                     ▼                         ▼                │
                                 DELIVERED ◀── shipment.delivered ── FAILED_ATTEMPT
                                                               │ step (attempt = max)
                                                               ▼
                                                          RETURNING ──step──▶ RETURNED
```

- A delivery is **booked** when the order is paid; every paid order already holds its stock.
- The courier starts when the warehouse **hands the parcel over** (`shipment.shipped`).
- Each courier step takes `DELIVERY_COURIER_STEP_INTERVAL`. A doorstep attempt fails with
  probability `DELIVERY_COURIER_FAILURE_RATE`, decided by a hash of the order id, the attempt
  and `DELIVERY_COURIER_SEED`: the same order always tells the same story.
- After `DELIVERY_COURIER_MAX_ATTEMPTS` failed attempts the parcel goes back to the sender.
- The shop's `shipment.delivered` closes an open delivery as delivered. If the courier is
  already returning the parcel, the delivery keeps its state and is flagged `discrepancy`:
  two systems that disagree, visible to testers.
- Failed and returned deliveries are facts of this service only; the order in the shop is not
  changed.

### Test controls

Per delivery, so nobody changes everyone's courier on a shared site:

| Request | Who | Effect |
| --- | --- | --- |
| `POST /api/v1/deliveries/{id}/courier/advance` | owner, admin, warehouse | One step now (409 before the handover or when finished) |
| `PUT /api/v1/deliveries/{id}/courier/script` `{"attempts":["FAIL","DELIVER"]}` | owner, admin | Fixes the outcome of the next attempts |
| `PUT /api/v1/deliveries/{id}/courier/paused` `{"paused":true}` | owner, admin | Freezes the scheduler for this delivery |

## Events consumed

| Event | Effect |
| --- | --- |
| `order.paid` | Book (`BOOKED`); the destination city is read from the backend's order snapshot |
| `shipment.shipped` | `BOOKED → PACKED` (books first if `order.paid` was never seen) |
| `order.cancelled` | `BOOKED → CANCELLED`; later states are left alone |
| `shipment.delivered` | Close as `DELIVERED`, or flag a returning delivery |

The service polls `GET /internal/v1/events` with an `X-Service-Token`. Every event is applied
in one transaction with its id in `processed_events`, so a repeated event is harmless. A
malformed event (no id, order id or username) is written to `parked_events` with the reason and
recorded as processed, so the feed moves on; a database or backend failure ends the run and the
next poll retries the page. To apply a parked event again after a fix, delete its
`processed_events` row and move the cursor back before its `sequence`. Events older than
`EVENTS_MAX_AGE` are recorded without effect.

## API

| Method and path | Access |
| --- | --- |
| `GET /api/v1/deliveries?status=&username=&page=&size=` | own deliveries; admin and warehouse: all |
| `GET /api/v1/deliveries/{id}` | owner, admin, warehouse |
| `GET /api/v1/orders/{orderId}/delivery` | owner, admin, warehouse |
| `GET /api/v1/deliveries/track/{trackingCode}` | public (no order, user or address) |
| `GET /api/v1/admin/deliveries/courier` | admin |
| courier test controls | see above |

Access tokens are the backend's RS256 JWTs, verified with the keys from
`GET /internal/v1/jwks.json` (cached by `kid`, refetched for an unknown `kid` at most every
`JWT_JWKS_REFRESH_INTERVAL`). Errors are `{"message": "..."}`.

Another customer's delivery answers 404 `Delivery not found`, like one that does not exist,
so the API never confirms that someone else's order or delivery exists. A visible delivery
whose control the caller may not use (the warehouse scripting a courier) answers 403.

## Micro-frontend

`mfe/` builds two custom elements into one ES module, embedded in the binary and served at
`/mfe/delivery/remote.js`:

```html
<script type="module" src="/mfe/delivery/remote.js"></script>
<awesome-delivery-tracking order-id="17"></awesome-delivery-tracking>
<awesome-delivery-list></awesome-delivery-list>
```

Shell contract (v1):

| Member | Meaning |
| --- | --- |
| `apiBaseUrl` property / `api-base-url` attribute | API origin; default the page origin |
| `getAccessToken` property | `() => string \| null`, called for every request |
| `delivery:unauthorized` event | A 401; the shell refreshes its session and calls `reload()` |
| `delivery:navigate` event | `detail.path`, an in-app link (`/orders/{id}/delivery`) |
| `--delivery-*` CSS custom properties | Theme (accent, text, muted, border, surface, …) |

The elements render in an open shadow root with `data-testid` attributes, so Playwright
locators reach them.

## In the stack

awesome-localstack runs version 1.0.0 as `delivery-service` (port 4006, not published), with
its own `delivery` schema and database role, and a courier step every
15 s locally (`PT1M` on the server). The gateway sends it `/api/v1/deliveries`,
`/api/v1/deliveries/*`, `/api/v1/admin/deliveries/*`, `/api/v1/orders/{id}/delivery`,
`/delivery/v3/api-docs` and `/mfe/delivery/*`; the backend's Swagger UI lists its document as
"Delivery service". The frontend (3.16.0+) loads `/mfe/delivery/remote.js` on its
`/orders/:id/delivery` and `/deliveries` pages.

## Configuration

| Variable | Default |
| --- | --- |
| `SERVER_PORT` | `4006` |
| `DATABASE_URL` / `DATABASE_USERNAME` / `DATABASE_PASSWORD` | `postgres://localhost:5432/testdb` / – / – |
| `DATABASE_SCHEMA` | `delivery` (created when missing; migrations run at start) |
| `DATABASE_MAX_CONNECTIONS` | `4` |
| `BACKEND_BASE_URL` | `http://localhost:4001` |
| `DELIVERY_SERVICE_TOKEN` | – (needed for the JWKS, the feed and order snapshots) |
| `EVENTS_ENABLED` | `true` |
| `EVENTS_POLL_INTERVAL` / `EVENTS_MAX_AGE` | `PT5S` / `PT24H` |
| `DELIVERY_COURIER_ENABLED` | `true` |
| `DELIVERY_COURIER_STEP_INTERVAL` / `_JITTER` | `PT1M` / `PT0S` |
| `DELIVERY_COURIER_FAILURE_RATE` / `_MAX_ATTEMPTS` / `_SEED` | `0.2` / `2` / `awesome` |
| `DELIVERY_COURIER_TICK` | `PT1S` (how often the scheduler looks for due steps) |
| `JWT_JWKS_REFRESH_INTERVAL` | `PT10S` |
| `LOG_FORMAT` / `LOG_LEVEL` | `text` (or `json`) / `info,sqlx=warn` |
| `APP_BUG_MODE` | `false`; `true` plants defects for manual-testing training (local only) |
| `APP_DEPLOYMENT` | – ; `production` refuses to start with `APP_BUG_MODE=true` |

## Development

```bash
(cd mfe && npm ci && npm test && npm run build)
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked          # flow tests start PostgreSQL 19
docker build -t delivery-service-rs:local .
scripts/container-smoke.sh delivery-service-rs:local
```

The Rust toolchain is pinned in `rust-toolchain.toml`. `TEST_DATABASE_URL`
(`postgres://user:password@host:port`) runs the flow tests against an existing server.

## Releases

Bump `version` in `Cargo.toml`, merge to `master`, and push a `vX.Y.Z` tag:
`publish-image.yml` runs CI, builds both architectures natively and publishes one manifest to
Docker Hub as `X.Y.Z` (and `latest`). Deployments pin `tag@sha256`.
