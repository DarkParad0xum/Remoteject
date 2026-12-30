# Remoteject server as a container. Build from this folder:
#   docker compose up -d --build

# The Rust version is fixed. The runtime image stays on bookworm-slim on purpose, so every new build brings its
# security updates along.
FROM rust:1.99-bookworm AS build
WORKDIR /src
# Cargo has to load the whole workspace, including the program at the root (Cargo.toml, build.rs, src). Only the server
# is built from it, the Windows dependencies are not touched on Linux.
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY server ./server
# tiny_http with security fixes, see vendor/tiny_http/AENDERUNGEN.txt
COPY vendor ./vendor
RUN cargo build --release --locked -p remoteject-server

FROM debian:bookworm-slim
RUN useradd --system --user-group --uid 10001 --home-dir /data remoteject \
 && mkdir -p /data && chown remoteject:remoteject /data
COPY --from=build /src/target/release/remoteject-server /usr/local/bin/remoteject-server
# Remoteject.exe, system.msi and update.json, which signed-in programs fetch as an update
COPY server/client /usr/local/share/remoteject-client
ENV REMOTEJECT_DATA=/data \
    REMOTEJECT_CLIENT=/usr/local/share/remoteject-client
VOLUME /data
EXPOSE 8444
# Starts as root, takes over the data folder (also a new bind mount such as ./data) and then goes on without root rights.
ENTRYPOINT ["/bin/sh", "-c", "chown -R remoteject:remoteject \"$REMOTEJECT_DATA\" 2>/dev/null; exec setpriv --reuid=remoteject --regid=remoteject --init-groups remoteject-server"]
