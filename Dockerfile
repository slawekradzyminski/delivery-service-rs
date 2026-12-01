# syntax=docker/dockerfile:1
# Keep the Rust version in step with rust-toolchain.toml, and the Debian release (trixie = 13)
# in step with the distroless runtime image below.
#   docker build -t delivery-service-rs:local .

# The micro-frontend is plain JavaScript: built once on the build platform for every target.
FROM --platform=$BUILDPLATFORM node:24.22.1-alpine@sha256:06d7adf3e0ef61a13f1d28682726366f97a15aa1888c934d3ecec86c33918b53 AS mfe
WORKDIR /mfe
COPY mfe/package.json mfe/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY mfe/ ./
RUN npm run build

FROM rust:1.100-trixie AS chef
# cargo-chef compiles the dependencies from a recipe that changes only with Cargo.toml and
# Cargo.lock, so a code change recompiles only this crate.
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /app

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
COPY openapi ./openapi
COPY src ./src
# The binary embeds the micro-frontend (rust-embed).
COPY --from=mfe /mfe/dist ./mfe/dist
RUN cargo build --release --locked

# Distroless has no shell: the healthcheck is the binary itself.
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /app/target/release/delivery-service-rs /delivery-service-rs
EXPOSE 4006
HEALTHCHECK --interval=10s --timeout=5s --start-period=10s --retries=6 \
  CMD ["/delivery-service-rs", "healthcheck"]
ENTRYPOINT ["/delivery-service-rs"]
