# A static agentferry on distroless: no shell, no package manager, a non-root user. Mount the state directory and the
# harness files it writes (e.g. a volume shared with the agent containers' ~/.claude). Builds for the build machine's
# architecture (x86_64 or aarch64).
FROM rust:1.96-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools && rm -rf /var/lib/apt/lists/* \
 && rustup target add "$(uname -m)-unknown-linux-musl"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && echo '' > src/lib.rs \
 && cargo build --release --locked --target "$(uname -m)-unknown-linux-musl" && rm -rf src
COPY src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked --target "$(uname -m)-unknown-linux-musl" \
 && cp "target/$(uname -m)-unknown-linux-musl/release/agentferry" /agentferry

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /agentferry /agentferry
ENV AGENTFERRY_HOME=/state
# A container updates by its image, not in place.
ENV AGENTFERRY_AUTO_UPDATE=0
VOLUME ["/state"]
USER nonroot
ENTRYPOINT ["/agentferry"]
CMD ["daemon"]
