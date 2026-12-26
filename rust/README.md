# Miso Rust preview

The Rust service runs the existing React interface and local audio library without a Node server, GPU, or audio.cpp process. The original Compose project remains available for model-based work.

## Start an isolated library

From the repository root, with Docker Compose installed, run

```sh
docker compose -f rust/compose.yaml up --build -d
```

Open [the Rust preview](http://127.0.0.1:5172). Create a project, import a WAV, play it from Library, then choose **Export as WAV** to save the original bytes. An offline audio.cpp banner is expected. The preview stores files in its own named volume. Stop it with `docker compose -f rust/compose.yaml down`. The volume stays in place.

## Build locally

Use current stable Rust, a C compiler for bundled SQLite, and Node 22.12 or later to build the client. Run from the repository root. These shell commands use an isolated directory and port.

```sh
npm ci --ignore-scripts
npm run build
cargo test --locked --manifest-path rust/Cargo.toml
MISO_DATA_DIR=./.tmp/rust-preview MISO_PORT=5172 cargo run --locked --release --manifest-path rust/Cargo.toml
```

The binary reads `MISO_HOST` (default `127.0.0.1`), `MISO_PORT` (5171), `MISO_DATA_DIR` (./data), `MISO_CLIENT_DIR` (./dist/client), and `MISO_BACKEND_URL` (http://127.0.0.1:8080). Relative paths use the process working directory. Keep the unauthenticated preview on localhost.

## What works

- SQLite migrations 001 through 010, settings, saved prompts and lyrics, projects, job history and dismissal of completed jobs.
- Library import, metadata, playback and seeking, rename, export and deletion. Raw uploads carry a URI-encoded `x-miso-filename` and are capped at 200 MiB. Symphonia probes the container and decodes the first audio packet. This does not validate an entire recording.
- WAV waveform extraction for up to four channels and storage of browser-generated peaks. The browser handles compressed waveforms.
- Existing stem sets can be mixed to PCM16 WAV with gains, clipping counts, saved waveform and lineage. ZIP export streams job outputs. Existing MIDI and ABC artifacts can be listed and downloaded.
- Model catalog, backend health and storage reporting are read-only. The client still shows controls for features under development.

## Compatibility and limits

Use a **copy** of a stopped Miso instance's complete data directory to try existing projects. Never share a live directory between processes. Startup applies migrations, creates a Rust-specific pending file removal table, retries committed removals and sweeps abandoned UUID upload files. A crash between final file publication and SQL commit can leave an unreferenced file. Startup deliberately leaves unrecognized files alone.

Model installation, the generation queue and worker, lyrics assistance, stem separation, transcription and native inference are pending. New AI jobs still require the original stack. No GPU or model performance claims are made for this preview.

## Development checks

```sh
cargo fmt --manifest-path rust/Cargo.toml --check
cargo clippy --manifest-path rust/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked
```

Task descriptions and model catalog cards are embedded as JSON. After changing the TypeScript registry or vendored specs, regenerate them with `node --import tsx rust/registry/export.mjs` from the repository root. CI checks that the snapshots match.
