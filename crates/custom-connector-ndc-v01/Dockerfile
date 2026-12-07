# The NDC v0.1 custom connector (README.md). The build context is this
# directory, so only its few files go to the builder.

# The toolchain of the commit the copy was taken from: its locked
# dependencies predate newer compilers.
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
