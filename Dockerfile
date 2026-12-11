# Container for the public Discovery Hub (`modeltorrent hub serve`), e.g. on Railway.
# The hub is a small HTTP/JSON service; it never moves model files.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY tests ./tests
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home /nonexistent --shell /usr/sbin/nologin hub
COPY --from=build /src/target/release/modeltorrent /usr/local/bin/modeltorrent
COPY hub/allowlist.json /etc/modeltorrent/allowlist.json
USER hub
EXPOSE 8787
# Railway sets PORT; elsewhere the hub listens on 8787. --allowlist is in the command itself,
# so this image cannot start as an open hub.
CMD ["sh", "-c", "exec modeltorrent hub serve --listen 0.0.0.0:${PORT:-8787} --allowlist /etc/modeltorrent/allowlist.json"]
