FROM cgr.dev/chainguard/rust:latest AS builder

WORKDIR /app

COPY --chown=nonroot:nonroot Cargo.toml Cargo.lock ./

RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs

RUN cargo build --release

COPY --chown=nonroot:nonroot src ./src
COPY --chown=nonroot:nonroot static ./static
COPY --chown=nonroot:nonroot templates ./templates
COPY --chown=nonroot:nonroot build.rs ./build.rs

RUN touch src/main.rs \
    && cargo build --release

ARG APP_VERSION=development
ENV APP_VERSION=${APP_VERSION}

RUN mkdir -p /app/data

FROM cgr.dev/chainguard/glibc-dynamic:latest AS runtime

WORKDIR /app

COPY --from=builder --chown=65532:65532 \
    /app/target/release/family-tree \
    ./family-tree

COPY --from=builder --chown=65532:65532 \
    /app/data \
    ./data

ENV PORT=8088

EXPOSE 8088

USER 65532:65532

ENTRYPOINT ["./family-tree"]
