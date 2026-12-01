# syntax=docker/dockerfile:1.7
# astro-stacker: build the Rust binaries, then copy them into a slim runtime image.
#   docker compose up --build        (from the repository root)

FROM rust:1.99-bookworm AS build
WORKDIR /src
COPY . .
# cache the registry and target dir across builds (BuildKit)
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p server -p cli \
 && mkdir -p /out \
 && cp target/release/astro-server target/release/astro-stack /out/

FROM debian:bookworm-slim AS runtime
RUN useradd --system --uid 10001 --home-dir /data astro \
 && mkdir -p /data/scratch && chown -R astro /data
COPY --from=build /out/astro-server /out/astro-stack /usr/local/bin/
USER astro
# stacks are memory-mapped from scratch files on the data volume, so the OS can page them out
ENV ASTRO_DATA=/data ASTRO_ADDR=0.0.0.0:8080 ASTRO_SCRATCH=/data/scratch RUST_LOG=info
VOLUME /data
EXPOSE 8080
CMD ["astro-server"]
