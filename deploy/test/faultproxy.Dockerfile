# Test-only proxy; same reviewed base images as orrery.Dockerfile.
FROM rust:1.94.0-bookworm@sha256:365468470075493dc4583f47387001854321c5a8583ea9604b297e67f01c5a4f AS build
WORKDIR /src
COPY harness/ ./
ENV CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=debuginfo
RUN cargo build --locked --release -p orrery-faultproxy --jobs 4

FROM debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3
LABEL io.orrery.test-only="true"
COPY --from=build /src/target/release/orrery-faultproxy /usr/local/bin/orrery-faultproxy
COPY deploy/test/proxy.sh /usr/local/bin/proxy
USER 10001:10001
ENTRYPOINT ["bash", "/usr/local/bin/proxy"]
