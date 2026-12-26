# Miso Rust preview

The Rust service runs the existing React interface and local audio library without a Node server, GPU, or audio.cpp process. Text-to-music generation, single-melody WAV transcription and two-stem separation run in Rust. Other models use an existing audio.cpp server. The original Compose deployment is unchanged.

## Start an isolated library

From the repository root, with Docker Compose installed, run

```sh
docker compose -f rust/compose.yaml up --build -d
```

Open [the Rust preview](http://127.0.0.1:5172). Create a project, import a WAV, play it from Library, then choose **Export as WAV** to save the original bytes. An offline audio.cpp banner is expected. The preview stores files in its own named volume. Stop it with `docker compose -f rust/compose.yaml down`. The volume stays in place.

## Generate music locally

1. Open **Models** and choose **Install** under **MusicGen Small · Rust**. The installer fetches the tokenizer and checkpoint from Hugging Face, about 2.37 GB in total. Meta publishes [these weights](https://huggingface.co/facebook/musicgen-small) under [CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/). Use them only for noncommercial purposes. The repository does not bundle the weights.
2. Open **Create** in a project. Select **MusicGen Small · Rust (local)**. Use the guided fields or choose **Custom** and describe an original instrumental in English. Try “warm electric piano, brushed drums, relaxed bass, sparse instrumental”.
3. Start with one second on CPU. Choose **Generate** and follow progress in the queue. The finished 32 kHz mono WAV appears in your library. Prompt and audio stay on the Rust service. After installation you can run this model offline.

The local task is `generate.musicgen` with model ID `rust-musicgen-small`. It accepts 1–30 whole seconds (default 5), up to 1,000 characters and 256 tokenizer tokens. It does not sing supplied lyrics or extend a recording. Guidance, temperature, top K and seed are under **Advanced options**. A blank seed gets a random value stored with the job. Reusing a seed is most reproducible on the same build and device. CPU and GPU arithmetic can yield different tokens.

Use a release build and allow several GB of free RAM. The worker verifies a 2.36 GB file before loading the decoder weights. Each second requires 50 audio frames. Even a one-second clip took roughly 20–27 seconds in five-thread CPU tests here. Progress measures decoder steps. Rendering and saving the WAV follow the final step. Only queued jobs can be cancelled.

### Offline MusicGen installation

Copy both files from [the pinned checkpoint revision](https://huggingface.co/facebook/musicgen-small/tree/4c8334b02c6ec4e8664a91979669a501ec497792) into `$MISO_DATA_DIR/models/musicgen-small/`. The data root is `/data` inside Compose. Checksums are verified before loading. Use **Remove** to clear an incomplete install before retrying.

| File | SHA-256 |
| --- | --- |
| `model.safetensors` | `1bdc99d43eb6c775967df24b65b0a9f847c0907e95664698d93b5a1c35f5090d` |
| `tokenizer.json` | `5f0ed8ab5b8cfa9812bb73752f1d80c292e52bcf5a87a144dc9ab2d251056cbb` |

Run the optional numerical test against your copy. It checks the T5 encoder, cached generation against full causal attention, and EnCodec across a rendering boundary with synthetic inputs. Normal CI does not download any weights.

```sh
MISO_MUSICGEN_CHECKPOINT=/absolute/path/to/model.safetensors \
  cargo test --release --locked --manifest-path rust/Cargo.toml musicgen_checkpoint_matches_reference -- --ignored
```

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

## NVIDIA acceleration

CPU is the default. CUDA accelerates the MusicGen text encoder, autoregressive decoder and EnCodec waveform decoder, plus the RoFormer transformer. Tokenization, token sampling, WAV I/O and RoFormer FFTs stay on CPU. The worker uses a single device per job. A requested CUDA device must initialize successfully.

For Docker, install NVIDIA drivers compatible with CUDA 13 and the NVIDIA Container Toolkit. Check the index and compute capability of the GPU you intend to use. Set the build argument to its compute capability without the decimal point. For example, use 86 for 8.6. The following command selects the first card and reuses the normal Rust preview volume.

```sh
nvidia-smi --query-gpu=index,name,compute_cap --format=csv
CUDA_COMPUTE_CAP=86 MISO_GPU_INDEX=0 docker compose -f rust/compose.yaml -f rust/compose.cuda.yaml up --build -d
```

To select a second GPU set `MISO_GPU_INDEX=1` and use that card’s compute capability. The overlay exposes only that GPU to the container, where it becomes device 0. The **Models** page shows the configured device. To return to CPU, run the regular Compose command with `--build --force-recreate`.

For a native build with the CUDA toolkit, including `nvcc`, build the client as below and run from the repository root

```sh
MISO_DEVICE=cuda:0 MISO_DATA_DIR=./.tmp/rust-preview MISO_PORT=5172 \
  cargo run --locked --release --manifest-path rust/Cargo.toml --features cuda
```

Select a different visible GPU with `MISO_DEVICE=cuda:1` or use `MISO_DEVICE=cpu`. To run either numerical checkpoint test on GPU, set `MISO_DEVICE=cuda` and add `--features cuda` before the test name. A Linux CUDA 13 build was compiled and linked for compute capability 8.6. Execution on a physical GPU and the CUDA container remain unverified.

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

ACE-Step, MiniMax, HeartMuLa, YuE, Stable Audio, other separation models, voice conversion and MuScriptor still depend on audio.cpp. Lyrics assistance is pending. Remote inference accepts up to 512 MiB per response, including base64 overhead. The remote integration has been exercised with a simulated server and recorded fixtures. Local MusicGen and RoFormer inference have been tested on CPU with the actual checkpoints.

## Development checks

```sh
cargo fmt --manifest-path rust/Cargo.toml --check
cargo clippy --manifest-path rust/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked
```

Task definitions, model registration options and catalog cards are embedded as JSON. Tests compare Rust request payloads against minimal and fully populated TypeScript examples for each task. After changing the TypeScript registry or vendored specs, regenerate them with `node --import tsx rust/registry/export.mjs` from the repository root. CI checks that the snapshots match.
