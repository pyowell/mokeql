# The custom connector that speaks NDC v0.1 (this directory), for the
# docker-compose service `custom_connector_ndc_v01` on port 8101. The build
# context is this directory, so only its few files go to the builder.

# The Rust version the copy was built with when it was taken (July 2024): its
# locked dependencies predate newer compilers' lints and breaking changes.
FROM rust:1.79.0-bookworm AS builder

WORKDIR /app

# Fetch and build the locked dependencies first, against a stub library and
# binary, so a change to the sources reuses this layer.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --locked \
    && rm -rf src

COPY data ./data
COPY src ./src
# Make cargo rebuild the crate itself over the stub.
RUN touch src/main.rs src/lib.rs && cargo build --locked

# Same Debian release as the builder, so the binary finds the glibc it was
# linked against; curl is for the health check.
FROM debian:bookworm-slim

RUN set -ex; \
    apt-get update; \
    apt-get install --no-install-recommends --assume-yes ca-certificates curl; \
    rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/debug/custom-connector-ndc-v01 /usr/local/bin/
ENTRYPOINT ["custom-connector-ndc-v01"]
