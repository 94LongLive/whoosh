FROM rust:1.85-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /app
COPY Cargo.toml ./
COPY crates ./crates
COPY apps/signaling ./apps/signaling
RUN cargo build --release --package whoosh-signaling

FROM alpine:3.21
WORKDIR /app
COPY --from=builder /app/target/release/whoosh-signaling /usr/local/bin/whoosh-signaling
ENV WHOOSH_BIND_ADDR=0.0.0.0:8080
EXPOSE 8080
CMD ["whoosh-signaling"]
