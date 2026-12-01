FROM rust:1-bookworm AS builder
RUN apt-get update && apt-get install -y libclang-dev clang && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY vendor ./vendor
RUN cargo build --release

FROM gcr.io/distroless/cc-debian12
COPY --from=builder /build/target/release/oxigraph-server /usr/local/bin/oxigraph-server
ENV DATA_DIR=/data BIND=0.0.0.0:3030
VOLUME /data
EXPOSE 3030
HEALTHCHECK --interval=30s --timeout=5s CMD ["/usr/local/bin/oxigraph-server", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/oxigraph-server"]
