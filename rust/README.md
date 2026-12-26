# Miso Rust preview

The Rust service runs the existing React interface and local audio library without a Node server, GPU, or audio.cpp process. Single-melody WAV transcription and two-stem separation run in Rust. Other models use an existing audio.cpp server. The original Compose deployment is unchanged.

## Start an isolated library

From the repository root, with Docker Compose installed, run

```sh
docker compose -f rust/compose.yaml up --build -d
```

Open [the Rust preview](http://127.0.0.1:5172). Create a project, import a WAV, play it from Library, then choose **Export as WAV** to save the original bytes. An offline audio.cpp banner is expected. The preview stores files in its own named volume. Stop it with `docker compose -f rust/compose.yaml down`. The volume stays in place.

## Try offline transcription

1. Import a WAV with a single clear pitched instrument or voice.
2. Open **Sound design** and find **Transcriptions**. If MuScriptor is installed too, select **Local Rust · single melody**.
3. Choose the take and click **Transcribe**. When the job finishes, use **Download** to save the MIDI file.

The local engine uses YIN pitch estimation, a 10 ms hop and a 50 ms minimum note duration. It estimates one pitch at a time, roughly 65–1,500 Hz. Chords, background accompaniment, vibrato and fast passages can produce incorrect notes. Silence or an unstable pitch can produce no notes. The recording stays on the Rust service.

## Separate vocals locally

1. Open **Models** and click **Install** under **Mel-Band RoFormer · Rust**. This downloads a 913 MB checkpoint from Hugging Face. The remote server can stay offline.
2. Import a mono or stereo WAV and open **Remix → Split into stems** for the take. Choose **Mel-Band RoFormer · Rust (local)** if another separator is installed.
3. Click **Split into stems**. Both vocals and instrumental appear in the same project once the job succeeds. Audio stays on the Rust service.

The job uses `stems.separate` with model ID `rust-mel-roformer`. Candle runs the 60-band transformer on CPU by default. The worker reads up to eight seconds at a time with a four-second crossfade and releases the model after each job. It saves 44.1 kHz float WAVs with the original channel count. Other input rates pass through the existing PCM16 resampler. The instrumental is the working mix minus the vocal prediction. Short and final windows use their actual length. This can produce different results from engines that pad to eight seconds.

Allow several GB of free RAM for loading the checkpoint and running inference. Use a release build. CPU processing can be much slower than playback. An 8.1-second synthetic stereo test took about 62 seconds in one five-thread CPU run. This measures the pipeline on a test host and says nothing about separation quality on real recordings.

### Offline install and verification

For offline use, copy [model.safetensors from the pinned MLX checkpoint](https://huggingface.co/mlx-community/mel-roformer-mlx/tree/639de4848eb79a9e29cc8cba3c01170ddf165eef) to `$MISO_DATA_DIR/models/mel-roformer-mlx/model.safetensors`. In Compose the data directory is `/data` inside the studio container. The installer verifies the file before publishing it. Every job checks the size and SHA-256 again before parsing any tensors. The expected digest is `86eee1472d825bf978bc6b6bb104bb71cb7950c4fea9dd192a8c55ed2db28b27`.

To check a local copy against independent NumPy and SciPy reference samples, run from the repository root

```sh
MISO_ROFORMER_CHECKPOINT=/absolute/path/to/model.safetensors \
  cargo test --release --locked --manifest-path rust/Cargo.toml roformer_checkpoint_matches_reference -- --ignored
```

### Experimental CUDA build

The supplied Compose image uses CPU. With an NVIDIA GPU, drivers and CUDA build tools including `nvcc`, build the client as below and run

```sh
MISO_DEVICE=cuda MISO_DATA_DIR=./.tmp/rust-preview MISO_PORT=5172 \
  cargo run --locked --release --manifest-path rust/Cargo.toml --features cuda
```

This selects device 0 for the transformer. WAV processing and FFTs stay on CPU. A requested CUDA device must initialize successfully. CUDA has not been tested on hardware.

## Optional model backend

Set **Settings → Backend URL** to the address of a trusted audio.cpp server reachable **from the Rust process**. In Docker, localhost points to the preview container. For an existing server on the Docker Desktop host, a typical address is `http://host.docker.internal:8080`. The Rust Compose file also accepts `MISO_BACKEND_URL` as the initial default. Saved settings take precedence.

The preview does not start a model server or download weights on startup. For remote model installation and deletion, the separate server must allow UI management. Use a dedicated backend because selecting another model can unload existing models. Keep both services on a trusted network.

For remote jobs the Rust worker sends model requests and any selected audio inputs to that backend. It serializes jobs, prioritizes the resident model, retries busy responses up to ten total attempts, and refreshes expired uploads once. Only queued jobs can be cancelled. Startup resumes queued work and marks interrupted staging or inference jobs failed. Remote jobs submitted in Rust record the selected backend. They fail if the configured URL changes before dispatch. Older queued jobs use the configured backend on their first claim.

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
- Local WAV-to-MIDI transcription using `analyze.midi` with model ID `rust-yin`. The worker stores a standard MIDI file, note preview and source link.
- Job submission and cancellation, model registration and unloading, package installation and progress polling, stopping downloads, partial cleanup and package removal.
- Requests for all 14 existing task definitions. WAV preparation includes sample-rate conversion for separation, a transcription lead-in for MuScriptor and restoration of the source rate after voice conversion. The worker saves audio, stem sets, MIDI and ABC results together with their job state.

## Compatibility and limits

Use a **copy** of a stopped Miso instance's complete data directory to try existing projects. Never share a live directory between processes. Startup applies migrations, creates Rust-specific tables for job destinations and pending file removals, retries committed removals and sweeps abandoned UUID upload files. A crash between final file publication and SQL commit can leave an unreferenced file. Startup deliberately leaves unrecognized files alone.

AI generation, other separation models, voice conversion and MuScriptor still depend on audio.cpp. Lyrics assistance is pending. Remote inference accepts up to 512 MiB per response, including base64 overhead. The remote integration has been exercised with a simulated server and recorded fixtures. Local RoFormer inference has been tested on CPU with the actual checkpoint and synthetic signals.

## Development checks

```sh
cargo fmt --manifest-path rust/Cargo.toml --check
cargo clippy --manifest-path rust/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked
```

Task definitions, model registration options and catalog cards are embedded as JSON. Tests compare Rust request payloads against minimal and fully populated TypeScript examples for each task. After changing the TypeScript registry or vendored specs, regenerate them with `node --import tsx rust/registry/export.mjs` from the repository root. CI checks that the snapshots match.
