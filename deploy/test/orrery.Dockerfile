# Test-only image: never publish or use as a production release artifact.
# Both index digests include Linux arm64 and amd64. See IMAGES.md.
FROM rust:1.94.0-bookworm@sha256:365468470075493dc4583f47387001854321c5a8583ea9604b297e67f01c5a4f AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
# The workspace patches sqlx-sqlite with this empty stand-in (7bd62e35).
COPY vendor/ vendor/
# Contract vectors the crates embed with include_str!.
COPY docs/contracts/ docs/contracts/
ARG CARGO_BUILD_JOBS=4
# Test-only cargo features, e.g. `failpoints` for chaos scenario C-OR-02; the
# binary's --version then names them. Empty by default.
ARG ORRERY_FEATURES=""
ENV CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=debuginfo
RUN cargo build --locked --release --package orrery-server --bin orrery --jobs "$CARGO_BUILD_JOBS" \
    ${ORRERY_FEATURES:+--features "$ORRERY_FEATURES"}

FROM debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3 AS runtime
LABEL org.opencontainers.image.title="orrery campaign test image" \
      org.opencontainers.image.description="Local fault-injection tests only; never publish" \
      io.orrery.test-only="true"
# Native-root TLS also permits a test CA bundle mounted inside this container.
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /src/target/release/orrery /usr/local/bin/orrery
RUN groupadd --gid 10001 orrery \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/orrery --no-create-home --shell /usr/sbin/nologin orrery \
    && mkdir -p /var/lib/orrery/blobs \
    && chown -R 10001:10001 /var/lib/orrery
USER 10001:10001
WORKDIR /var/lib/orrery
ENV ORRERY_LISTEN=0.0.0.0:8484 \
    ORRERY_OTLP_GRPC_LISTEN=0.0.0.0:4317 \
    ORRERY_AUTH=api-key \
    ORRERY_BLOB_URL=file:///var/lib/orrery/blobs \
    ORRERY_LOG_FORMAT=json
EXPOSE 8484 4317
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/orrery"]
CMD ["--role", "all"]
