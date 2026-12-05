# syntax=docker/dockerfile:1

# ---- Dependency planner (cargo-chef caches deps between builds) ----
FROM lukemathwalker/cargo-chef:latest-rust-1-bookworm AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# ---- Build ----
FROM chef AS builder
# Optimised by default (CI). On low-memory machines (< 4 GB for Docker), build with:
#   --build-arg CARGO_PROFILE_RELEASE_LTO=false --build-arg CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
ARG CARGO_PROFILE_RELEASE_LTO=thin
ARG CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
# sqlx macros check queries against the committed .sqlx metadata: no database at build time.
ENV SQLX_OFFLINE=true
# Commit shown by /health/live and /health/ready (`build.commit`).
ARG GIT_SHA=""
ENV GIT_SHA=$GIT_SHA
RUN cargo build --release --locked --bin mouzoun-api --bin worker --bin email --bin migrations \
    --bin mouzoun-cli --bin media_worker

# ---- Media worker (`--target media-worker`): the same code with the native tools it calls ----
# libheif (HEIC/AVIF photos), ffmpeg (video checks, poster frames, metadata removal), poppler
# (PDF page count and thumbnail). Its own image so the API stays distroless.
FROM debian:bookworm-slim AS media-worker
# Bookworm's libheif has its HEVC decoder built in. From trixie / libheif 1.17 the codecs are
# plugins: add libheif-plugin-libde265 there, or HEIC uploads fail.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libheif-examples ffmpeg poppler-utils \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 65532 --home /app nonroot
WORKDIR /app
COPY --from=builder /app/target/release/media_worker /app/target/release/mouzoun-cli /app/
ENV LOG_JSON=true
USER nonroot
ENTRYPOINT ["/app/media_worker"]

# ---- Runtime (default target): tiny, no shell, non-root ----
FROM gcr.io/distroless/cc-debian12:nonroot
WORKDIR /app
COPY --from=builder /app/target/release/mouzoun-api /app/mouzoun-api
# Ops tools, run with `docker exec <container> /app/email list-dead` or `/app/migrations status`.
COPY --from=builder /app/target/release/worker /app/target/release/email /app/target/release/migrations \
    /app/target/release/mouzoun-cli /app/
ENV APP_HOST=0.0.0.0 APP_PORT=8080 LOG_JSON=true
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/app/mouzoun-api"]
