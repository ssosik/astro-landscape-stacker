# syntax=docker/dockerfile:1.7
# astro-landscape-stacker: build the browser UI (wasm, trunk) and the Rust binaries, then copy them into a
# slim runtime image.
#   docker compose up --build        (from the repository root)

# --- the browser UI: crates/ui is its own workspace, built for wasm32 with trunk
# trixie: the wasm-bindgen release binary trunk downloads needs glibc >= 2.38
FROM rust:1.100-trixie AS ui
RUN rustup target add wasm32-unknown-unknown
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    cargo install trunk --locked --version 0.22.2
WORKDIR /src
COPY . .
WORKDIR /src/crates/ui
# trunk downloads the matching wasm-bindgen and wasm-opt on first use (cached in /root/.cache)
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/crates/ui/target \
    --mount=type=cache,target=/root/.cache/trunk \
    trunk build --release --locked \
 && cp -r dist /ui

# --- the server and the command-line tool
FROM rust:1.100-bookworm AS build
WORKDIR /src
COPY . .
# cache the registry and target dir across builds (BuildKit)
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p server -p cli \
 && mkdir -p /out \
 && cp target/release/astro-server target/release/astro-stack /out/

FROM debian:bookworm-slim AS runtime
RUN useradd --system --uid 10001 --home-dir /data astro \
 && mkdir -p /data/scratch && chown -R astro /data
COPY --from=build /out/astro-server /out/astro-stack /usr/local/bin/
COPY --from=ui /ui /usr/local/share/astro-landscape-stacker/ui
USER astro
# frames and stacks are memory-mapped from scratch files on the data volume, so the OS can page
# them out (the server keeps each job's in /data/projects/<id>/cache)
ENV ASTRO_DATA=/data ASTRO_ADDR=0.0.0.0:8080 ASTRO_SCRATCH=/data/scratch \
    ASTRO_UI_DIR=/usr/local/share/astro-landscape-stacker/ui RUST_LOG=info
VOLUME /data
EXPOSE 8080
CMD ["astro-server"]
