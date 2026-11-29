# Multi-stage production build: React SPA + single static Rust backend binary.

FROM node:22-slim AS web-builder
WORKDIR /build/web
COPY web/package.json web/package-lock.json web/.npmrc ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1-slim-bookworm AS rust-builder
WORKDIR /build/arena
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config ca-certificates && rm -rf /var/lib/apt/lists/*
COPY arena/Cargo.toml arena/Cargo.lock ./
# Pre-build dependencies layer
RUN mkdir -p src && echo 'fn main(){}' > src/main.rs && cargo build --release && rm -rf src
COPY arena/src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release

FROM debian:bookworm-slim AS runtime
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=rust-builder /build/arena/target/release/arena /app/arena
COPY --from=web-builder /build/web/dist /app/web/dist
COPY docs/DATA.md /app/docs/DATA.md
COPY factory/data_contract/contract.yaml /app/factory/data_contract/contract.yaml
RUN mkdir -p /app/data /app/runs /app/strategies

ENV ARENA_HOST=0.0.0.0
ENV PORT=8080
ENV ARENA_ROOT=/app
ENV ARENA_DATA_DIR=/app/data
ENV ARENA_RUNS_DIR=/app/runs
ENV ARENA_WEB_DIST=/app/web/dist
# Public production defaults: browsing showcase is free, live runs require BYOK headers,
# raw bar previews disabled to respect market data licensing.
ENV ARENA_ALLOW_SERVER_KEYS=false
ENV ARENA_PUBLIC_DATA_PREVIEW=false
ENV ARENA_MAX_CONCURRENT_RUNS=2

EXPOSE 8080
CMD ["/app/arena"]
