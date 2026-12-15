FROM rust:1.99.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler \
    && cargo build --locked --release --bin mokeql-postgres

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/mokeql-postgres /usr/local/bin/
COPY LICENSE.txt /usr/share/doc/mokeql-postgres/LICENSE.txt
USER 10001:10001
ENTRYPOINT ["mokeql-postgres"]
CMD ["serve", "--configuration", "/etc/connector"]
