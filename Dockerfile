# Stage 1: Build Kong-style React + Vite dashboard
FROM oven/bun:1 AS web-builder
WORKDIR /app/web
COPY web/package.json web/bun.lock* ./
RUN bun install --frozen-lockfile || bun install
COPY web ./
RUN bun run build

# Stage 2: Rust toolchain + cargo-chef (dependency caching)
FROM lukemathwalker/cargo-chef:latest-rust-1-slim-bookworm AS chef

# Install build dependencies
RUN apt-get update && apt-get install -y \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Stage 3: Compute the dependency recipe (changes only when Cargo.toml / Cargo.lock change)
FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

# Stage 4: Build dependencies (cached layer), then the gateway binary (embeds web/dist)
FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --bin open-gateway

# Stage 5: Minimal production runtime
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y \
    ca-certificates \
    python3-venv \
    libssl3 \
    curl \
    && rm -rf /var/lib/apt/lists/*

RUN python3 -m venv /opt/sandbox && /opt/sandbox/bin/pip install --no-cache-dir e2b==2.67.1
ENV OPEN_GATEWAY_SANDBOX_PYTHON=/opt/sandbox/bin/python

# Non-root user matching typical host UID 1000 for seamless volume permissions
RUN useradd -m -u 1000 appuser

WORKDIR /app

COPY --from=builder /app/target/release/open-gateway /usr/local/bin/open-gateway

RUN mkdir -p /app/config /app/data && chown -R appuser:appuser /app

USER appuser

EXPOSE 8080

HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/_gateway/ >/dev/null || exit 1

ENTRYPOINT ["open-gateway"]
CMD ["start", "-c", "/app/config/config.toml", "--watch"]
