# Build Stage
FROM rust:1.100.1-slim AS build

WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev libvips-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
# Stub main.rs to cache deps independently of source code changes
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src target/release/caby-service target/release/deps/caby_service* \
       target/release/.fingerprint/caby-service-*

COPY src ./src
# COPY keeps the checkout's mtimes, older than the stub build, so cargo would reuse the stub.
RUN touch src/main.rs && cargo build --release --locked

# Release Stage
FROM debian:13-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    libvips ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

ENV CABY_HOME_PATH=/app/cabynet
ENV CABY_DIRECTORY_META_FILENAME=.cabydir
EXPOSE 8080

COPY --from=build /app/target/release/caby-service .
CMD ["./caby-service"]
