FROM rust:1-alpine AS builder

WORKDIR /work
COPY Cargo.toml ./
COPY src ./src

RUN cargo build --release

FROM scratch AS export
COPY --from=builder /work/target/release/selective-proxy /selective-proxy
