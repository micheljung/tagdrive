# syntax=docker/dockerfile:1
#
# TagDrive container image (plan M7).
#
#   docker build -t tagdrive .                        # runtime image (default, last stage)
#   docker build --target mock-idp -t tagdrive-mock-idp .   # mock OIDC provider + tagdrive-cli (tests, smoke)
#
# Stages: `web` builds the SPA, `build` compiles static musl binaries (mimalloc allocator, embedded UI), `runtime`
# is distroless/static with only the `tagdrive` binary, running as UID 10001 with the data dir on the /data volume.

ARG RUST_VERSION=1.100.0
ARG NODE_VERSION=22

FROM docker.io/library/node:${NODE_VERSION}-alpine AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build

FROM docker.io/library/rust:${RUST_VERSION}-alpine AS build
ARG RUST_VERSION
# C toolchain for the bundled SQLite, ring and mimalloc. musl targets link statically by default.
RUN apk add --no-cache musl-dev
# Use the image's toolchain; rust-toolchain.toml would make rustup download clippy/rustfmt.
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION} \
    SQLX_OFFLINE=true \
    TAGDRIVE_REQUIRE_WEB=1 \
    CARGO_TERM_COLOR=never
WORKDIR /src
COPY . .
COPY --from=web /src/web/dist web/dist
# The release server is built in its own cargo invocation: building it together with tagdrive-testkit would unify
# the `test-hooks` feature into it (see docs/architecture.md). The binary is copied out before the second build.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    set -eux; \
    cargo build --release --locked -p tagdrive-server --bin tagdrive; \
    mkdir -p /out/data; \
    cp target/release/tagdrive /out/; \
    if grep -qaF '/__test/maintenance' /out/tagdrive; then echo 'test hooks in release binary' >&2; exit 1; fi; \
    cargo build --release --locked -p tagdrive-testkit --bin tagdrive-mock-idp; \
    cargo build --release --locked -p tagdrive-cli --bin tagdrive-cli; \
    cp target/release/tagdrive-mock-idp target/release/tagdrive-cli /out/; \
    for b in /out/tagdrive /out/tagdrive-mock-idp /out/tagdrive-cli; do \
      if readelf -l "$b" | grep -q 'Requesting program interpreter'; then echo "$b is not static" >&2; exit 1; fi; \
    done

# Mock OIDC provider for tests and scripts/docker-smoke.sh (not for production). Also carries tagdrive-cli.
FROM gcr.io/distroless/static-debian12:nonroot AS mock-idp
COPY --from=build /out/tagdrive-mock-idp /out/tagdrive-cli /usr/local/bin/
ENV MOCK_IDP_BIND=0.0.0.0:8081
EXPOSE 8081
# The mock IdP stops on SIGINT (ctrl-c).
STOPSIGNAL SIGINT
ENTRYPOINT ["/usr/local/bin/tagdrive-mock-idp"]

FROM gcr.io/distroless/static-debian12:nonroot AS runtime
COPY --from=build /out/tagdrive /usr/local/bin/tagdrive
COPY --from=build --chown=10001:10001 /out/data /data
ENV TAGDRIVE_SERVER__BIND=0.0.0.0:8080 \
    TAGDRIVE_STORAGE__DATA_DIR=/data
USER 10001:10001
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/tagdrive"]
CMD ["serve"]
