# Miso Rust preview

The Rust service runs the existing React interface and local audio library without a Node server, GPU, or audio.cpp process. Text-to-music generation, single-melody WAV transcription and two-stem separation run in Rust. Other models use an existing audio.cpp server. The original Compose deployment is unchanged.

## Start an isolated library

From the repository root, with Docker Compose installed, run

```sh
docker compose -f rust/compose.yaml up --build -d
```

Open [the Rust preview](http://127.0.0.1:5172). Create a project, import a WAV, play it from Library, then choose **Export as WAV** to save the original bytes. An offline audio.cpp banner is expected. The preview stores files in its own named volume. Stop it with `docker compose -f rust/compose.yaml down`. The volume stays in place.

## Generate a song with vocals

1. In **Models**, install **ACE-Step 1.5 Turbo · Rust**. Allow at least 6.34 GB for the five pinned files. No Python runtime, audio.cpp server or separate planning model is needed for this mode.
2. In a project's **Create** view, choose **ACE-Step 1.5 Turbo · Rust**. Use **Custom** to describe genre, instruments and voice, or choose a vocal mode under **Guided**. Paste your lyrics with section headings such as `[Verse]` and `[Chorus]`. Write each variation out in full. To repeat the previous chorus verbatim, put `[Repeat Chorus]` on its own line after a `[Chorus]` section. The queue saves the expanded words. Set **Vocal language** to the language of your lyrics, for example `en`. For an instrumental, leave lyrics empty and describe an instrumental.
3. Start with 5 seconds to check the installation. Set the duration to fit the words for the full take. Choose **Generate**, follow progress in the queue and play the 48 kHz stereo WAV in the library. A new duration generates a fresh performance. Long CPU jobs can be slow and only queued jobs can be cancelled.

The local task `generate.acestep` requires model ID `rust-ace-step-turbo`. It accepts whole durations of 5–300 seconds (default 180), optional BPM (40–220), key, meter and a 32-bit unsigned seed. The library saves a random seed when you leave it blank. The caption and lyrics have separate limits of 256 and 2,048 tokens including formatting. Input is rejected if it exceeds either budget. Vocal delivery, lyric alignment and musical details can vary.

The Rust worker runs Qwen3 caption encoding, separate lyric and timbre encoders, eight Turbo diffusion steps across the whole track and an Oobleck decoder. Attention runs in tiles. The decoder uses surrounding context for each section and discards the overlap. The worker reads BF16 weights a layer at a time and computes in F32 by default. Use fast local storage. The model is read repeatedly during generation.

If the words may run past the chosen duration, **Create** offers a longer take. The estimate counts explicit chorus repeats, allows four seconds per sung line or 72 words per minute (whichever needs more time) and adds 15 seconds for instrumental passages. This is a pacing suggestion. It never changes your duration automatically.

**Lyric focus** under **Advanced options** adjusts how much the diffusion transformer attends to supplied lyric tokens. The default of 1 preserves the original attention balance for existing seeds. At 1.15 the lyric tokens have 15% more weight relative to the caption and timbre before normalization. A higher setting can change the arrangement or reduce clarity. Compare the same seed and duration when adjusting it. The control has no effect on instrumentals. A short installation test may end before the singer starts.

### Guide the vocal performance

In **Create**, **Cover** or **Repaint**, start with one sung line per line of text. Compare takes at the same seed and length. The following local settings are optional and saved with the job.

- **Follow words in order** (`lyricGuide=ordered`) gives each occurrence of a word its own place in the song. It gives the singer some room to look ahead and reduces attention to earlier phrases more quickly. The time window follows the number of lines, so it stays narrow on a long lyric sheet. Each explicit chorus repeat is treated separately. For songs of at least 45 seconds with a chorus starting in the second half of the lyric plan, the last chorus and any remaining lines get up to 25% more phrasing time from the outro, capped at 5% of the song. This changes ordered timing for those seeds without moving earlier lines. Standalone `[Break]`, `[Instrumental]`, `[Instrumental Break]`, `[Interlude]` and `[Solo]` cues reserve extra space. This mode replaces the line timing setting. It uses a soft guide and can still miss words.
- **Free or line timing** (`lyricGuide=lines`, the default) preserves the previous behavior. **Line timing** under **Advanced options** (`lyricTiming`, 0–2) softly favors successive lines as the song progresses. Try 1 for skipped or repeated lines, or 0 for free phrasing. The guide uses relative line lengths and reserves time at the beginning and end. It needs at least two sung lines and ignores section headings. For repaint it follows the selected interval. It cannot force exact word alignment.
- **Lead vocal** (`vocalStyle`) adds performance direction to the caption. **Clear studio lead** (`clear`) asks for precise diction and sparse accompaniment. **Warm and intimate** (`warm`) asks for softer dynamics. **Follow prompt** (`original`) leaves the caption alone.
- **Vocal presence** (`vocalPresence`, 0–3 dB) adds broad 2.6 kHz EQ to the stereo center before export. Try 1 dB if the vocal is buried. This also affects centered instruments. It runs before the repaint splice, keeping the surrounding audio intact.
- **De-essing** (`deEss`, 0–6 dB) reduces harsh S sounds when the 6.8 kHz band is prominent in the stereo center. Start with 2 dB if consonants sound piercing. It can also soften centered cymbals. Like presence EQ it runs before the repaint splice.

The default follows your prompt with free timing. Both EQ controls default to 0 dB. Blank lyrics leave these controls inactive.

### Check for skipped words and repeated lines

For English songs, **Models → Whisper base.en · Rust** installs an optional 293 MB package. It runs locally on the CPU. The singer still uses ACE-Step. The checker receives the generated mix without the written lyrics or prompt, then the app compares its transcript with the expanded lyric sheet. You can use word timing in other languages with checking off.

1. In **Create**, choose the local ACE-Step package. Enter your lyrics and set the vocal language to `en`. Write out intentional variations and use `[Repeat Chorus]` for verbatim repeats. Make sure the song has enough time for the words.
2. Try **Follow words in order** with **Clear studio lead**. Under **English lyric check**, choose **Check once** (`lyricCheck=report`) to score one take or **Compare takes** (`lyricCheck=compare`) to try another timing mode if the first transcript differs. Choose **Quick repair** (`lyricCheck=quick`) for edits without further generation or **Auto-repaint errors** (`lyricCheck=repair`) to also try new vocals. The default is **Off** (`off`).
3. Open **Lyric check** on the finished job or under **Lyrics** in the take details. The report remains available after you clear the queue. Review possible missing words, line numbers in the expanded lyrics, extra repeated phrases and the transcript. Listen before editing. Singing, backing vocals, pronunciation and loud instruments can all cause recognition errors. For an isolated mistake, use **Repaint** on that phrase with the replacement words.

**Compare takes** can roughly double generation time. It keeps the same seed, caption, duration and lyrics. If you start with word timing, the alternate uses line timing at your previous strength or 1 when it was off. Otherwise the alternate uses word timing. The score counts word edits, with an additional penalty per missing or repeated word. Written repetitions are allowed. The first take wins ties and is preserved if the alternate fails. Only the selected WAV is published. The queue retains your submitted settings and the `lyricReview` field records the selected timing mode, both scores when available and the selected transcript. Scores estimate word coverage. Judge musical quality by ear.

For offline setup, place `config.json`, `tokenizer.json` and `model.safetensors` from the [pinned Whisper base.en revision](https://huggingface.co/openai/whisper-base.en/tree/911407f4214e0e1d82085af863093ec0b66f9cd6) in `$MISO_DATA_DIR/models/whisper-base.en/`. The installer and reader verify checksums. The following optional test transcribes a 48 kHz stereo PCM16 WAV containing English vocals. Set `MISO_WHISPER_LYRICS` to a text file with the expanded lyrics to print the comparison.

```sh
MISO_WHISPER_DIR="$MISO_DATA_DIR/models/whisper-base.en" \
MISO_WHISPER_WAV=/path/to/take.wav MISO_WHISPER_LYRICS=/path/to/lyrics.txt \
cargo test --release --locked --manifest-path rust/Cargo.toml whisper_checkpoint -- --ignored --nocapture
```

### Automatically repair English lyrics

Install **ACE-Step 1.5 Turbo · Rust** and **Whisper base.en · Rust** under **Models**. The checker runs on the CPU and ACE-Step uses your configured devices.

- **New song** — In **Create**, set the vocal language to `en`, supply the full lyrics and choose **English lyric check → Auto-repaint errors**. Try **Follow words in order** and give the singer enough time for every chorus.
- **Saved take or imported WAV** — Open **Remix → Repair English lyrics**. Check the full lyric sheet. The form can reuse a saved song's lyrics and settings. For an import, supply the complete words and optionally describe the music and voice. Choose **Quick repair**, **Whole song**, **Final chorus only**, **Missing words only**, **Extra repeats only** or **Recover verse lines**. The source stays in your project and the job saves a separate take.
- **Choruses** — Mark the last one with `[Chorus]` or `[Final Chorus]`. Use `[Repeat Chorus]` after a written `[Chorus]` for a verbatim repeat. Write variations in full. The final-only option requires a chorus heading.

**Quick repair** checks the whole song and tries up to three edits without another ACE-Step pass. Use it first when you hear a doubled phrase or a missing line in a repeated chorus.

- For an immediately doubled ending, the transcript must contain extra words and two adjacent matching phrases with enough separation. The app lowers centered vocal frequencies in just the second copy. This can also soften instruments in the center and may leave some vocal behind. Mono sources skip this step. Repeats written into the lyrics are expected.
- For one entirely missing line in an otherwise identical chorus, the app can crossfade a clean earlier rendition of that line into the gap. The words must all be recognized after repair. A complete closing chorus can also be recovered from a clean earlier performance. For a full chorus of at least 12 words, one substitution is allowed. Both edits copy the backing music along with the vocal.

**Alternate take** is optional in Remix. Supply a different 1–300 second mono or stereo PCM WAV in the same project. Choose another performance of the same song with matching lyrics and a similar arrangement. The checker aligns each take to the sheet independently, so timestamps can differ. It checks the alternate once if the plan contains a missing line or word. A donor passage must fit at its original speed, leave room for the adjacent vocals and have no missing, extra or repeated words. At most one substitution is allowed across two or more lines totaling at least 12 words. Both audio channels are copied with a level adjustment and 200 ms crossfades. The report gives the source time in the alternate. With **Quick repair**, a failed match leaves the original passage in place.

**Recover verse lines** is available in Create and Remix. It targets completely absent lines outside chorus sections. When a single line has no timing anchor, its neighbor can be included. For one or two lines spanning 5–12 seconds, the worker tries a short independent generation with ordered word timing, the original seed and at least 1.15 lyric focus. This skips source encoding and diffusion over the surrounding context. The backing and singer can change, so listen to the transitions. Other eligible lengths use ordinary repaint. Select **Missing words only** for individual omissions.

**Auto-repaint errors** and the other Remix scopes also try ACE-Step if a fast edit is unavailable or rejected. The app prioritizes omissions and repeats ahead of substitutions, with preference for the final chorus. When the whole song contains omissions or repeats, automatic mode leaves substitution-only lines alone. It avoids a neural pass when the only difference on a single line is a common reduction such as “want to” sung as “wanna”. The literal discrepancy remains in the score. Select **Missing words only** to try repainting that difference. The worker selects up to three non-overlapping sections of 2–24 seconds. It can request backing alone for an isolated extra phrase. A missing final chorus needs a preceding vocal anchor and enough room at the end. Unreliable alignments can be skipped.

Automatic repaint uses about 3.2 seconds of musical context per side. It skips encoding the masked interior except for convolution overlap, decodes only the replacement and its edges, and reuses verified model files within each job. Manual **Repaint** still uses up to eight seconds of context per side.

After each edit the app rechecks affected Whisper windows and compares the full transcript to the expanded lyrics. If a new word falls on a recognition boundary, the cut can move by up to one second inside the edit. Other windows retain their original cuts. Both section and full-song penalties must fall. Total word edits cannot increase, and no line can gain missing or repeated words. Neighboring lines cannot score worse. The checker tolerates a single additional substitution on a distant unchanged line because Whisper may transcribe the same audio differently. Ties, failures and worse results keep the previous audio.

**Lyric check** shows before and after counts, affected lines, time ranges, processing times and outcomes. Listen for transitions and remaining mistakes. Recognition errors can cause false positives, and repaint changes the full mix inside the edit. Only accepted spans change in the working stereo mix. The source file is preserved and export is stereo PCM16 at 48 kHz.

API clients can set `lyricCheck` to `quick`, `verse` or `repair` on `generate.acestep`. For a saved source use the following job body with a complete lyric sheet. Replace both asset IDs, or omit the alternate input for a single take. The optional `repairScope` can be `whole` (default), `final`, `repeats`, `missing`, `verse` or `quick`. Entries in `lyricReview.repairs` use seconds and one-based line numbers in the expanded sheet. The optional `method` is `center`, `reuse`, `alternate`, `retake` or `repaint`. A saved alternate edit includes `alternateFrom` in seconds. The `elapsedMs` field covers the section's attempts and rechecks, excluding the initial transcription.

```json
{
  "modelId": "rust-ace-step-turbo",
  "taskId": "remix.repair",
  "inputs": [
    { "role": "source", "assetId": "SOURCE_ASSET_ID" },
    { "role": "alternate", "assetId": "ALTERNATE_ASSET_ID" }
  ],
  "params": {
    "lyrics": "[Verse]\nMorning finds my window open\n[Chorus]\nTake the long road through the valley\nWhere the river turns to gold\n[Repeat Chorus]",
    "repairScope": "quick",
    "vocalStyle": "clear",
    "seed": 234
  }
}
```

### Cover or repaint a WAV

Choose a 1–300 second mono or stereo PCM WAV in a project and open **Remix**. Select **ACE-Step 1.5 Turbo (local Rust)**. Both tools use the existing five files and save a separate take linked to the source. They run with audio.cpp offline. Use the workbench to export compressed audio as WAV first.

- **Cover a take** uses the acoustic encoder and quantizes groups of five frames into musical structure cues. Describe the new style and enter any words to sing. It does not transcribe the source. The output follows the source duration.
- **Repaint a section** accepts a waveform selection or start and end times. Set a strength from 0 to 1. Zero preserves the converted source. Higher strengths use more of the eight-step noise schedule. The prompt and replacement lyrics are optional. The model receives up to eight seconds of surrounding context per side, rounded to latent frames. A short crossfade stays inside the requested interval.

Both export stereo PCM16 at 48 kHz. For 48 kHz stereo PCM16 input, repaint preserves every sample outside the edit. Other inputs are resampled, duplicated from mono if needed and quantized to the output format.

API clients can use `remix.cover` or `remix.repaint` with `modelId` set to `rust-ace-step-turbo` and one `source` input. Read `modelFields[modelId]` on the task for package-specific controls, falling back to `fields`. For example, POST this body to `/api/projects/{projectId}/jobs`.

```json
{
  "taskId": "remix.repaint",
  "modelId": "rust-ace-step-turbo",
  "inputs": [{"role": "source", "assetId": "your-wav-asset-id"}],
  "params": {
    "regionStart": 12.5, "regionEnd": 22, "strength": 0.75,
    "prompt": "fingerpicked acoustic bridge", "seed": 234
  }
}
```

### Offline ACE-Step installation

Copy these paths from [the pinned ACE-Step release](https://huggingface.co/ACE-Music/Ace-Step1.5/tree/19671f406d603126926c1b7e2adc169acbcade22) under `$MISO_DATA_DIR/models/ace-step-1.5/` (Compose uses `/data` as its data root). Preserve the subdirectories. The app checks each file's SHA-256 before inference.

- `Qwen3-Embedding-0.6B/tokenizer.json`
- `Qwen3-Embedding-0.6B/model.safetensors`
- `acestep-v15-turbo/silence_latent.pt`
- `acestep-v15-turbo/model.safetensors`
- `vae/diffusion_pytorch_model.safetensors`

To exercise the pinned model directly, run the optional integration tests. They check the acoustic encoder and decoder against independent NumPy calculations and verify the output length, finite samples, signal and stereo difference. Set `MISO_ACE_SECONDS=180` to exercise the three-minute path.

```sh
MISO_ACE_DIR="$MISO_DATA_DIR/models/ace-step-1.5" \
  cargo test --release --locked --manifest-path rust/Cargo.toml ace_checkpoint -- --ignored --test-threads=1
```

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

CPU is the default. CUDA accelerates the ACE-Step encoders, diffusion transformer and stereo decoder, the MusicGen text encoder, autoregressive decoder and EnCodec waveform decoder, plus the RoFormer transformer. Tokenization, token sampling, WAV I/O and RoFormer FFTs stay on CPU. Each selected GPU must initialize successfully for ACE-Step. MusicGen and RoFormer run on the first device.

The ACE-Step worker caches cross-attention keys and values for the current song first. The remaining cache holds reusable diffusion weights. `MISO_ACE_CACHE_MIB` sets the combined cache budget per device in MiB, from 0 to 8192. The default is 1024 on CUDA and 192 on CPU. Set it to 0 to disable this cache on a constrained device. Activations, attention masks, audio and temporary buffers still need memory. The worker releases this cache before decoding. CUDA builds targeting compute capability 8.0 or higher transfer checkpoint tensors in BF16 and widen them to F32 on the device.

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

### Multiple NVIDIA GPUs

For native builds use `MISO_DEVICE=cuda:0,1` to select two visible devices. Supply a comma-separated list of up to 24 distinct indices in the order you want. Single-card settings such as `cuda:1` still work. Use GPUs compatible with the same CUDA build target. The first card also handles text encoding, source encoding and the sampler. Put the card with the most headroom first.

For Docker, the multi-GPU overlay exposes all host GPUs to the container. It replaces the single-card overlay. The example assumes both cards support the SM 8.6 build.

```sh
CUDA_COMPUTE_CAP=86 MISO_DEVICE=cuda:0,1 docker compose -f rust/compose.yaml -f rust/compose.multi-gpu.yaml up --build -d
```

The 24 diffusion layers are split into contiguous groups. Each runs in sequence on its owner, with separate weight and attention caches. Activations move through host memory between GPUs so peer access is optional. After diffusion each GPU loads a decoder and processes independent audio windows in parallel. Faster cards can claim more windows. The result is reassembled in time order. VRAM remains separate and each card needs room for its own temporary buffers and decoder. The queue still runs one song at a time. Transfer overhead can make short jobs slower.

**Optional mixed precision** uses `MISO_ACE_PRECISION=bf16` for the diffusion layers’ attention and feed-forward matrix multiplications and their stored weights. This requires a CUDA build with `CUDA_COMPUTE_CAP` of 80 or higher and compatible hardware on each card. Attention scores, normalization, residuals and waveform decoding stay in F32. The default is `f32`. Switching precision can change the waveform at the same seed.

For a native Linux comparison with the installed checkpoint, set `MISO_ACE_DIR` to the directory containing `vae`, `Qwen3-Embedding-0.6B` and `acestep-v15-turbo`. Run this from the repository root. Each test reports elapsed time including checkpoint verification. Repeat runs to account for filesystem caching. Monitor both devices with `nvidia-smi -l 1` in another terminal.

```sh
export CUDA_COMPUTE_CAP=86 MISO_ACE_SECONDS=30
export MISO_ACE_DIR="$MISO_DATA_DIR/models/ace-step-1.5"
for devices in cuda:0 cuda:0,1; do
  for precision in f32 bf16; do
    echo "$devices $precision"
    MISO_DEVICE="$devices" MISO_ACE_PRECISION="$precision" cargo test --release --locked --manifest-path rust/Cargo.toml --features cuda ace_checkpoint_vocal_render -- --ignored --nocapture || exit 1
  done
done
```

The ignored `ace_checkpoint_sharded_replay` test compares single and dual execution on CPU with the same weights. Run it at default precision. The Linux CUDA 13 build was compiled and linked for SM 8.6. Physical NVIDIA execution, the CUDA container and throughput remain unverified.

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

Other ACE-Step variants, MiniMax, HeartMuLa, YuE, Stable Audio, other separation models, voice conversion and MuScriptor still depend on audio.cpp. The local ACE-Step task takes supplied lyrics. Automatic lyric writing is pending. Remote inference accepts up to 512 MiB per response, including base64 overhead. The remote integration has been exercised with a simulated server and recorded fixtures. Local ACE-Step, MusicGen and RoFormer inference have been tested on CPU with the actual checkpoints.

## Development checks

```sh
cargo fmt --manifest-path rust/Cargo.toml --check
cargo clippy --manifest-path rust/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked
```

Task definitions, model registration options and catalog cards are embedded as JSON. Tests compare Rust request payloads against minimal and fully populated TypeScript examples for each task. After changing the TypeScript registry or vendored specs, regenerate them with `node --import tsx rust/registry/export.mjs` from the repository root. CI checks that the snapshots match.
