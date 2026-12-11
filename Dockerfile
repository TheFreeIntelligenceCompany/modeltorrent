# Container for the public Discovery Hub (`modeltorrent hub serve`), e.g. on Railway.
# The hub is a small HTTP/JSON service; it never moves model files.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml ./
COPY src ./src
COPY tests ./tests
RUN cargo build --release --locked 2>/dev/null || cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home /nonexistent --shell /usr/sbin/nologin hub
COPY --from=build /src/target/release/modeltorrent /usr/local/bin/modeltorrent
COPY hub/allowlist.json /etc/modeltorrent/allowlist.json
USER hub
ENV MODELTORRENT_HUB_ALLOWLIST=/etc/modeltorrent/allowlist.json
EXPOSE 8787
# Railway sets PORT; elsewhere the hub listens on 8787. Curated mode is always on in this image.
CMD ["sh", "-c", "exec modeltorrent hub serve --listen 0.0.0.0:${PORT:-8787}"]
