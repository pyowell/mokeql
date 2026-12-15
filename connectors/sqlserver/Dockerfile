FROM rust:1.88.0-bookworm AS build
WORKDIR /src
COPY connectors/sqlserver/Cargo.toml connectors/sqlserver/Cargo.lock ./
COPY connectors/sqlserver/crates crates
COPY connectors/sqlserver/static/introspect_stored_procedures.sql static/
RUN cargo build --release --locked --bin mokeql-sqlserver --bin mokeql-sqlserver-cli

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/mokeql-sqlserver /src/target/release/mokeql-sqlserver-cli /usr/local/bin/
COPY connectors/sqlserver/LICENSE.txt NOTICE MOKEQL_PATCHES.md /usr/share/doc/mokeql-sqlserver/
USER 65532:65532
ENV MOKEQL_CONFIGURATION_DIRECTORY=/etc/connector
ENTRYPOINT ["mokeql-sqlserver"]
CMD ["serve"]
