FROM cgr.dev/chainguard/rust:latest AS builder

WORKDIR /app

COPY Cargo.toml Cargo.lock ./

RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs

RUN cargo build --release

COPY src ./src
COPY static ./static
COPY templates ./templates

RUN touch src/main.rs \
    && cargo build --release

RUN mkdir -p /app/data \
    && chown -R 65532:65532 /app/data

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
