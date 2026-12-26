# Miso Rust migration — foundation

This is an **experimental, incomplete** Rust service. The current Node/TypeScript server and C++ `audio.cpp` inference server remain unchanged. **Do not replace the production Miso service with this binary yet.**

## Scope of this first increment

- Axum HTTP listener with the existing `MISO_HOST` and `MISO_PORT` environment variables.
- SQLite database creation and read-only health query; WAL and foreign keys enabled. Existing Miso schema migrations have **not** been ported.
- `GET /api/health` returning `{ "ok": true, "version": "0.1.0" }` when the database is reachable.
- `GET /api/backend/status` checks the existing audio.cpp endpoint, using the existing basic response shape and a four-second network timeout.
- Static React/Vite app hosting, with SPA fallback for client routes.

## Development

```sh
npm ci
npm run build
cd rust
cargo check
cargo test
cargo run
```

Set `MISO_CLIENT_DIR` to the absolute path of the built `dist/client` when launching outside the repository root. The other environment variables are `MISO_DATA_DIR`, `MISO_HOST`, `MISO_PORT`, and `MISO_BACKEND_URL`.

**Compatibility warning:** The TypeScript database schema, settings, project and take APIs, job worker, model management, downloads, audio processing, and inference are not implemented in Rust. A live frontend will not function correctly against this prototype.

## Migration sequence

1. Port schema migrations and settings with compatibility tests on copied databases.
2. Port projects, library, assets, imports and exports; compare HTTP fixtures.
3. Port model catalog, installation and backend management.
4. Port queue and all generation/remix/transcription task orchestration.
5. Replace `audio.cpp` inference, model family by model family, with a Rust-native inference implementation or Rust-compatible runtimes. **A Rust HTTP frontend to audio.cpp does not eliminate C++.**
6. Switch Compose only after integration tests, model output validation and GPU benchmarking pass.

The goal is a Rust-native Miso stack, but reproducing the C++ model kernels and CUDA/Vulkan integrations is a separate substantial effort from the web service rewrite.
