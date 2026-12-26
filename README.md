# Miso Rust

Generate a song from your own lyrics, compare takes and repair a few words without replacing the whole track. This fork runs the Miso studio with a Rust service and the existing React interface. Projects, models and audio stay in a local library.

<p align="center">
  <img src="screenshots/screenshot1.png" alt="Miso project with tracks, waveforms and remix controls" width="85%">
</p>

**ACE-Step 1.5 Turbo** runs natively in Rust on CPU or NVIDIA GPUs. It generates 5–300 second songs with vocals, covers WAVs and repaints selected regions. The local workflow runs without Python, a Node server or an audio.cpp process. The Rust service is a preview. For the original deployment, see [Miso with audio.cpp](README.audio-cpp.md).

## Start the studio

With Docker Compose installed, run these commands from the repository root.

```sh
docker compose -f rust/compose.yaml up --build -d
curl --fail http://127.0.0.1:5172/api/health
```

Open [Miso at localhost:5172](http://127.0.0.1:5172). CPU is the default. The optional audio.cpp backend can show as offline while local models work normally. Keep the preview on localhost because it has no sign-in screen.

1. Under **Models**, install **ACE-Step 1.5 Turbo · Rust** (6.34 GB). For English lyric checking and repairs, install **Whisper base.en · Rust** as well (293 MB).
2. Create a project and open **Create**. Choose the Rust ACE-Step model. In **Custom**, describe the music and voice, enter one sung line per line of text and set the vocal language.
3. Choose **Follow words in order** and try **Clear studio lead**. Set the duration to leave room for every verse and chorus. A five-second test checks the installation but may end before the singer comes in.
4. Choose an **English lyric check** mode if desired, then select **Generate**. Play the saved stereo 48 kHz WAV and open **Lyric check** to review the transcript and any repairs.

Use headings such as `[Verse]`, `[Chorus]` and `[Final Chorus]`. For an exact repeat, put `[Repeat Chorus]` on its own line after a written chorus. Write any changes in full. For other languages, leave English checking off. Word timing still works.

## Recover skipped lines and repeated phrases

For an existing take or imported WAV, open **Remix → Repair English lyrics**. Supply the complete lyric sheet, including intentional repeats. Miso saves a separate take and preserves the source.

| Situation | Recommended setting |
| --- | --- |
| You have another performance of the same song | Select it under **Alternate take** and choose **Quick repair**. Miso checks both recordings against the lyrics and can borrow a matching passage even when the timing differs. |
| A phrase is doubled or a chorus line is missing | **Quick repair** can reduce an extra centered vocal in stereo or reuse a matching earlier chorus line. It skips new generation. |
| A whole verse line is absent and you have no alternate | **Recover verse lines** can generate a short independent take for the gap. Check the singer, backing and transitions by ear. |
| You need a targeted repaint | Choose **Missing words only**, **Extra repeats only** or **Final chorus only**. Use **Whole song** for a broader pass. |
| You want repairs during generation | In **Create**, choose **Auto-repaint errors** for targeted edits or **Recover verse lines** for entirely skipped lines outside choruses. |

Automatic repair tries up to three sections. It checks the edited audio against the full lyric sheet and rolls back edits that fail the checks. The report shows the original and saved counts, line numbers, timestamps, processing time and the source of reused passages. A transcript can mishear sung words. Zero omissions can still include substitutions.

The fastest option depends on the fault. Copying a passage also copies its accompaniment. Reducing a centered vocal can soften centered instruments. For precise control, use **Repaint a section** and select the time range yourself. See [repair rules and API options](rust/README.md#automatically-repair-english-lyrics).

## NVIDIA acceleration

Install the NVIDIA Container Toolkit and a driver compatible with CUDA 13. Check the GPU indices and compute capabilities first.

```sh
nvidia-smi --query-gpu=index,name,compute_cap --format=csv
```

The following shell examples assume compute capability 8.6. Replace `86` with your GPU's capability without the decimal point. Choose one configuration.

**One GPU**

```sh
CUDA_COMPUTE_CAP=86 MISO_GPU_INDEX=0 docker compose -f rust/compose.yaml -f rust/compose.cuda.yaml up --build -d
```

**Two GPUs**

```sh
CUDA_COMPUTE_CAP=86 MISO_DEVICE=cuda:0,1 docker compose -f rust/compose.yaml -f rust/compose.multi-gpu.yaml up --build -d
```

ACE-Step splits diffusion layers across the chosen cards and decodes independent windows in parallel. VRAM stays separate. Put the card with the most free memory first. Short repairs can run faster on one GPU because moving data between cards takes time. See [GPU memory, precision and benchmarking](rust/README.md#nvidia-acceleration).

## Library and development

Stop the studio with `docker compose -f rust/compose.yaml down`. The named volume retains your models, database and audio. To try existing projects, copy the complete data directory from a stopped instance. Never run two services against a live library.

- [Build from source](rust/README.md#build-locally) and [run the checks](rust/README.md#development-checks).
- [Install ACE-Step offline](rust/README.md#offline-ace-step-installation) or [cover and repaint WAVs](rust/README.md#cover-or-repaint-a-wav).
- [Generate short instrumentals](rust/README.md#generate-music-locally) with MusicGen Small, [transcribe a melody](rust/README.md#try-offline-transcription) or [separate vocals](rust/README.md#separate-vocals-locally) with Mel-Band RoFormer.
- [Connect audio.cpp](rust/README.md#optional-model-backend) for additional models. See [compatibility and limits](rust/README.md#compatibility-and-limits).

## License and credits

Miso is an original project by Pink Pixel. This fork uses the [Apache 2.0 license](LICENSE). Model weights have separate terms, including noncommercial restrictions on MusicGen Small. MP3 export uses [lamejs](https://www.npmjs.com/package/@breezystack/lamejs) under LGPL-3.0.
