# Match rust-toolchain.toml. The source context needs no Git history.
FROM rust:1.94.1-bookworm AS build
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*
COPY .cargo/config.toml .cargo/
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY xtask xtask
ARG RELEASE_VERSION=local
RUN cargo build --locked --release --bin mokeql

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/mokeql /usr/local/bin/mokeql
COPY LICENSE NOTICE /usr/share/doc/mokeql/
USER 65532:65532
ENV HOST=0.0.0.0 PORT=3000
EXPOSE 3000
HEALTHCHECK --interval=15s --timeout=3s --start-period=10s \
    CMD curl -fsS --noproxy '*' "http://127.0.0.1:${PORT}/health" || exit 1
ENTRYPOINT ["/usr/local/bin/mokeql"]
