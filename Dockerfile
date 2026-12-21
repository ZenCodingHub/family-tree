FROM cgr.dev/chainguard/rust:latest AS builder

WORKDIR /app

ENV CARGO_HOME=/usr/local/cargo

COPY --chown=nonroot:nonroot Cargo.toml Cargo.lock ./

RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs

# Cache dependencies
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry,uid=65532,gid=65532 \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git,uid=65532,gid=65532 \
    --mount=type=cache,id=cargo-target,target=/app/target,uid=65532,gid=65532 \
    cargo build --release

COPY --chown=nonroot:nonroot src ./src
COPY --chown=nonroot:nonroot static ./static
COPY --chown=nonroot:nonroot templates ./templates
COPY --chown=nonroot:nonroot build.rs ./build.rs

ARG APP_VERSION=development
ENV APP_VERSION=${APP_VERSION}

RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry,uid=65532,gid=65532 \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git,uid=65532,gid=65532 \
    --mount=type=cache,id=cargo-target,target=/app/target,uid=65532,gid=65532 \
    cargo build --release \
    && mkdir -p /app/data \
    && cp /app/target/release/family-tree /app/family-tree

FROM cgr.dev/chainguard/glibc-dynamic:latest AS runtime

WORKDIR /app

COPY --from=builder --chown=65532:65532 \
    /app/family-tree ./family-tree

COPY --from=builder --chown=65532:65532 \
    /app/data ./data

ENV PORT=8088

EXPOSE 8088

USER 65532:65532

ENTRYPOINT ["./family-tree"]
