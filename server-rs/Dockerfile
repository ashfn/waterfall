# Build: release binary with LTO. .cargo/config.toml (target-cpu=native) is not
# copied in, so the binary runs on whatever CPU Railway gives it.
FROM rust:1-slim AS build
WORKDIR /app

# Build dependencies first so code changes don't rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src/bin static \
 && echo 'fn main() {}' > src/main.rs \
 && echo 'fn main() {}' > src/bin/bench.rs \
 && cargo build --release --bin waterfall \
 && rm -rf src static

COPY src src
COPY static static
RUN touch src/main.rs && cargo build --release --bin waterfall

# Run: tiny image with just the binary (glibc + libgcc, no shell).
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /app/target/release/waterfall /waterfall

# Railway sets PORT. Rows are subdomains (r1-r9.<host>) on that one port,
# and "::" listens on IPv4 and IPv6.
ENV PORT=8080 \
    BIND=:: \
    ROW_PORTS=0
EXPOSE 8080
ENTRYPOINT ["/waterfall"]
