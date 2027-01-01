#!/usr/bin/env bash
# Boots the image against a real PostgreSQL and a busybox stub of the backend's internal API
# (JWKS and an event feed with order.paid and shipment.shipped for order 101) and checks the
# container contract: migrations, the feed consumer, RS256 verification, the courier controls,
# the healthcheck subcommand, OpenAPI and the embedded micro-frontend.
#   scripts/container-smoke.sh delivery-service-rs:ci
set -euo pipefail

IMAGE="${1:?usage: container-smoke.sh IMAGE}"
BUSYBOX_IMAGE="busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec"
POSTGRES_IMAGE="postgres:19.0-trixie@sha256:a3b48114862b375a73475637947e96ac529f8833eb805f85e9b3c7257e5f03e8"
RUN_ID="delivery-rs-smoke-$$"
PORT="${SMOKE_PORT:-17106}"

cleanup() {
  status=$?
  if [[ $status -ne 0 ]]; then
    echo "--- delivery-service log ---" >&2
    docker logs "$RUN_ID-app" >&2 2>&1 || true
  fi
  docker rm -f "$RUN_ID-app" "$RUN_ID-db" "$RUN_ID-backend" >/dev/null 2>&1 || true
  docker network rm "$RUN_ID" >/dev/null 2>&1 || true
  rm -rf "$WORK"
  exit $status
}
WORK=$(mktemp -d)
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
hex_b64url() { tr -d '\n' | perl -e 'local $/; print pack("H*", <STDIN>)' | b64url; }

openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$WORK/key.pem" 2>/dev/null
MODULUS=$(openssl rsa -in "$WORK/key.pem" -noout -modulus | cut -d= -f2 | hex_b64url)
KID="smoke-key"
mkdir -p "$WORK/srv/internal/v1"
printf '{"keys":[{"kty":"RSA","use":"sig","alg":"RS256","kid":"%s","n":"%s","e":"AQAB"}]}' \
  "$KID" "$MODULUS" > "$WORK/srv/internal/v1/jwks.json"
NOW=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
cat > "$WORK/srv/internal/v1/events" <<JSON
{"events":[
 {"sequence":1,"id":"6f1c1f0e-0000-4000-8000-000000000001","type":"order.paid","occurredAt":"$NOW","orderId":101,"username":"smoke-client","data":{"orderId":101,"status":"PAID","totalAmount":20.00}},
 {"sequence":2,"id":"6f1c1f0e-0000-4000-8000-000000000002","type":"shipment.shipped","occurredAt":"$NOW","orderId":101,"username":"smoke-client","data":{"orderId":101,"status":"SHIPPED","totalAmount":20.00}}
],"nextCursor":2,"hasMore":false}
JSON
chmod -R a+rX "$WORK/srv"

token() {
  local header payload
  header=$(printf '{"alg":"RS256","kid":"%s","typ":"JWT"}' "$KID" | b64url)
  payload=$(printf '{"sub":"%s","auth":[{"authority":"%s"}],"iat":%d,"exp":%d}' "$1" "$2" "$(date +%s)" "$(( $(date +%s) + 600 ))" | b64url)
  printf '%s.%s.%s' "$header" "$payload" "$(printf '%s.%s' "$header" "$payload" | openssl dgst -sha256 -sign "$WORK/key.pem" -binary | b64url)"
}

docker network create "$RUN_ID" >/dev/null
docker run -d --name "$RUN_ID-db" --network "$RUN_ID" -e POSTGRES_PASSWORD=smoke "$POSTGRES_IMAGE" >/dev/null
docker run -d --name "$RUN_ID-backend" --network "$RUN_ID" -v "$WORK/srv:/srv:ro" \
  "$BUSYBOX_IMAGE" httpd -f -p 4001 -h /srv >/dev/null
for _ in $(seq 1 60); do
  docker exec "$RUN_ID-db" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
  sleep 1
done

docker run -d --name "$RUN_ID-app" --network "$RUN_ID" -p "127.0.0.1:$PORT:4006" \
  -e DATABASE_URL="postgres://$RUN_ID-db:5432/postgres" \
  -e DATABASE_USERNAME=postgres -e DATABASE_PASSWORD=smoke \
  -e BACKEND_BASE_URL="http://$RUN_ID-backend:4001" \
  -e DELIVERY_SERVICE_TOKEN=smoke-token \
  -e EVENTS_POLL_INTERVAL=PT1S -e LOG_FORMAT=json \
  "$IMAGE" >/dev/null

BASE="http://127.0.0.1:$PORT"
for _ in $(seq 1 60); do
  docker exec "$RUN_ID-app" /delivery-service-rs healthcheck && break
  sleep 1
done
docker exec "$RUN_ID-app" /delivery-service-rs healthcheck || fail "healthcheck subcommand"
echo "ok healthcheck subcommand"

[[ $(docker inspect -f '{{.Config.User}}' "$IMAGE") == "65532" || $(docker inspect -f '{{.Config.User}}' "$IMAGE") == "nonroot" ]] \
  || fail "the image does not run as nonroot"
echo "ok runs as nonroot"

CLIENT=$(token smoke-client ROLE_CLIENT)
for _ in $(seq 1 30); do
  STATUS=$(curl -s -H "Authorization: Bearer $CLIENT" "$BASE/api/v1/orders/101/delivery" | sed -n 's/.*"status":"\([A-Z_]*\)".*/\1/p' | head -1)
  [[ "$STATUS" == PACKED ]] && break
  sleep 1
done
[[ "$STATUS" == PACKED ]] || fail "order 101 is not PACKED from the feed (got '$STATUS')"
echo "ok feed consumed: order 101 PACKED"

CODE=$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/v1/orders/101/delivery")
[[ "$CODE" == 401 ]] || fail "anonymous read answered $CODE"
CODE=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $(token intruder ROLE_CLIENT)" "$BASE/api/v1/orders/101/delivery")
[[ "$CODE" == 404 ]] || fail "another customer's read answered $CODE"
echo "ok access rules"

ID=$(curl -s -H "Authorization: Bearer $CLIENT" "$BASE/api/v1/orders/101/delivery" | sed -n 's/^{"id":\([0-9]*\).*/\1/p')
curl -sf -X PUT -H "Authorization: Bearer $CLIENT" -H 'Content-Type: application/json' \
  -d '{"attempts":["DELIVER"]}' "$BASE/api/v1/deliveries/$ID/courier/script" >/dev/null || fail "script"
for expected in IN_TRANSIT OUT_FOR_DELIVERY DELIVERED; do
  GOT=$(curl -sf -X POST -H "Authorization: Bearer $CLIENT" "$BASE/api/v1/deliveries/$ID/courier/advance" \
    | sed -n 's/.*"status":"\([A-Z_]*\)".*/\1/p' | head -1)
  [[ "$GOT" == "$expected" ]] || fail "advance gave '$GOT', expected $expected"
done
echo "ok courier controls: delivered"

curl -sf "$BASE/v3/api-docs" | grep -q '"title": *"Delivery service"' || fail "OpenAPI title"
curl -sf "$BASE/actuator/health" | grep -q '"status":"UP"' || fail "health"
curl -sfI "$BASE/mfe/delivery/remote.js" | grep -qi 'content-type: .*javascript' || fail "micro-frontend"
echo "ok OpenAPI, health and micro-frontend"

docker logs "$RUN_ID-app" 2>&1 | head -1 | grep -q '^{' || fail "logs are not JSON"
echo "ok JSON logs"
echo "Container contract verified for $IMAGE"
