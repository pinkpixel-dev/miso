FROM node:22-bookworm-slim AS client
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts
COPY tsconfig.json vite.config.ts index.html ./
COPY public ./public
COPY src ./src
RUN npm run build

FROM rust:1-bookworm AS server
WORKDIR /app
COPY src/server/db/migrations ./src/server/db/migrations
COPY rust ./rust
RUN cargo build --locked --release --manifest-path rust/Cargo.toml

FROM debian:bookworm-slim
WORKDIR /app
ENV MISO_HOST=0.0.0.0 MISO_PORT=5171 MISO_DATA_DIR=/data
RUN mkdir /data && chown 10001:10001 /data
COPY --from=client /app/dist/client ./dist/client
COPY --from=server /app/rust/target/release/miso-rust /usr/local/bin/miso-rust
USER 10001:10001
EXPOSE 5171
VOLUME ["/data"]
CMD ["miso-rust"]
