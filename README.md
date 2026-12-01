<div align="center">

# SVI-next

**Run your own copy of an Xbox Series title on a Windows PC — tuned for mid-range hardware.**

![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-0078D6)
![Language](https://img.shields.io/badge/Rust-2024%20edition-B7410E)
![Graphics](https://img.shields.io/badge/graphics-Direct3D%2012-6E4AFF)
![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)

[Status](#status) · [Performance](#performance) · [Quick start](#quick-start) · [Launcher options](#launcher-options) · [Known issues](#known-issues) · [Architecture](#architecture) · [Development](#development) · [Credits](#credits)

</div>

---

SVI-next is a compatibility layer: it loads the title's x86-64 executable and runs it **directly on the host CPU**, answers the console system calls it makes, and translates its GPU work — command lists, resources and shaders — to **Direct3D 12**.

It builds on [VIctory](https://github.com/Marvisak/VIctory) and its forks (most directly Vice-Tay). Those projects target high-end cards such as the RTX 4090. SVI-next focuses on getting the game to **fit and run on an 8 GB GPU with 24 GB of RAM**.

> [!IMPORTANT]
> **This repository contains no game files, keys or executables**, and nothing in it decrypts or bypasses copy protection. You need your own legally obtained copy. Keep the game, its data and every generated cache **outside** this folder, and never share generated files. Both `.gitignore` and `cargo xtask policy` enforce this.

## Status

| | |
| --- | --- |
| **Works** | Boot, menus, world loading and gameplay, with or without ray tracing |
| **Goal** | 30 rendered FPS in the open world with correct visuals |
| **Biggest limits** | System RAM (24 GB is tight), frame time in heavy scenes, ray-tracing artifacts |
| **Not yet measured** | DLSS / FSR upscaling and frame generation on the reference PC |

### Reference PC

| Component | |
| --- | --- |
| CPU | AMD Ryzen 7 5700X3D — 8 cores / 16 threads |
| GPU | NVIDIA GeForce RTX 3060 Ti — 8 GB (driver 32.0.16.1088) |
| RAM | 24 GB DDR4-3000 (16 GB + 8 GB) |
| OS | Windows 11 Pro (build 26200) |

## Performance

Measured on the reference PC with the Series S profile, grouped by scene load (draw calls per frame):

| Scene | Without ray tracing | With ray tracing | Ray tracing cost |
| --- | ---: | ---: | ---: |
| Light (500–2k draws) | **~16 FPS** (50 ms) | ~7.6 FPS (117 ms) | −53% |
| Medium (2k–3.5k draws) | **~15 FPS** (59 ms) | ~6.5 FPS (130 ms) | −57% |
| Heavy (3.5k+ draws) | **~10.6 FPS** (82 ms) | ~5 FPS (206 ms) | −53% |

> [!TIP]
> Ray tracing roughly halves the frame rate in every scene. On an 8 GB card, play **without `-RayTracing`**, and close memory-hungry programs (browsers, IDEs, Java tools) before launching: with less than ~1 GB of free RAM the game starts paging and can run out of memory.

### What SVI-next changes

| Change | Effect |
| --- | --- |
| **Shader-written buffers kept on the card** — buffers under 16 MiB that shaders write to get a copy in VRAM | `GatherCopy` went from ~70 ms to ~0.1 ms per frame |
| **Single-copy render pool** — the title's render pool lives in VRAM only, not duplicated in RAM | Less RAM and less copying |
| **Typed `XMemAlloc` GPU memory with write tracking** — each allocation gets its real memory kind and a write watch | Only changed memory is uploaded again |
| **Per-site memory accounting** — every allocation site is measured | Shows exactly where RAM goes |

## Quick start

### Requirements

- Your own copy of the title, in a folder outside this repository
- Windows 10 or 11 x64 and a CPU with AVX2
- A Direct3D 12 GPU with Shader Model 6.6 and mesh shaders — **8 GB of VRAM minimum tested**
- **24 GB of RAM** recommended, plus a large page file
- [Rust](https://rustup.rs) (the version is pinned in [`rust-toolchain.toml`](rust-toolchain.toml))
- Visual Studio Build Tools with the **C++ workload** and a Windows SDK

### 1. Get the code

```powershell
git clone https://github.com/Sfrh/SVI-next.git
cd SVI-next
```

### 2. Configure

```powershell
Copy-Item .\svi.example.toml .\svi.toml
```

Edit `svi.toml` and set `game_dir` to your game folder. Every path has to be outside the repository.

```toml
[paths]
game_dir = 'D:\svi-data\game'
```

You can also use environment variables instead, and they take precedence over the file: `SVI_GAME_DIR`, `SVI_CACHE_DIR`, `SVI_DATA_DIR`, and `SVI_CONFIG` to point at another config file. Caches and saves go to `%LOCALAPPDATA%\svi` by default.

### 3. Build

```powershell
cargo build --locked --profile diag -p svi --features diagnostics
```

This produces `target\diag\svi.exe`, which includes the performance overlay. For a build without the overlay, use `cargo build --locked --release -p svi`.

### 4. Play

```powershell
.\scripts\play.ps1 -Exe 'D:\svi-data\game\game.exe' -Console series-s
```

You can also double-click [`Play-SVI.cmd`](Play-SVI.cmd), which asks for the executable's path. **F11** or **Alt+Enter** toggles full screen, and **F3** hides the overlay.

> [!NOTE]
> On the first launch, every shader is translated before the game starts, which takes a while. Later launches reuse the cache. To prepare it ahead of time:
> ```powershell
> .\target\diag\svi.exe shaders
> .\target\diag\svi.exe warm --used
> ```

## Launcher options

`scripts/play.ps1` sets up the recommended settings and passes these switches through:

| Switch | What it does |
| --- | --- |
| `-Console series-s` | Lighter console profile. **Recommended for 8 GB cards.** The default is `series-x`. |
| `-Machine <preset>` | Hardware preset: `auto` (default), `3060`, `laptop`, `4070`, `4070tisuper`, `4090`, `7900xtx` |
| `-Safe` | Turns off the newer fast paths. Try this first when something looks wrong. |
| `-RayTracing` | Ray-traced indirect lighting, at about half the frame rate. |
| `-Windowed` / `-NoPanel` | Starts in a window, or without the performance overlay. |
| `-Dlss <q>` / `-Fsr <q>` | PC upscaling on Series S, where `<q>` is `quality`, `balanced` or `performance`. |
| `-Dlss4K <q>` / `-Fsr4K <q>` | Upscaling to 3840×2160. |
| `-FrameGen` | AMD FidelityFX frame generation. |
| `-FrameIntervalMs <ms>` | Frame interval, for example `16.67`. `0` removes the limit. |
| `-SkipShaders` | Starts even when the shader cache is cold. |
| `-WarmPipelines` | Pre-builds the pipelines seen in earlier runs. |
| `-Build release` | Uses `target\release\svi.exe` instead of the diagnostics build. |
| `-More @{SVI_X='1'}` | Sets any other `SVI_*` setting for this run. |

> [!WARNING]
> Run the launcher from a normal window, **not as administrator**. As administrator, the driver keeps its shader cache in a different place and has to compile everything again.

## Known issues

- **Ray-tracing flicker and spikes.** 23 updatable acceleration structures (BLAS) arrive with a NaN bounding box. The result is dark flicker and 100 ms frame spikes with `-RayTracing`. The stage that builds them has not been found yet.
- **Memory pressure.** The title's memory windows are what really fill system RAM. When free RAM drops under ~1 GB, Windows starts paging and you get long stalls, sometimes an out-of-memory exit. Closing other programs helps.
- **Texture glitches.** Some textures are wrong or missing in certain scenes.
- **Uneven frame time.** Frames take 50–82 ms without ray tracing, depending on how heavy the scene is.
- **Rendering gaps.** Colour banding, flat surfaces and missing shading still show up in some scenes.

## Architecture

```
 game.exe (x86-64)                                         your GPU
       │                                                       ▲
       ▼                                                       │
 svi-loader ──► svi-hle ──► svi-gpu ──────────────► Direct3D 12
 maps the exe   console      command lists,              ▲
 into memory    services     resources, memory           │
                             (XMem, BVH, I/O…)    svi-shader
                                                  console shaders → DXIL
```

| Crate | Responsibility |
| --- | --- |
| [`svi-loader`](crates/svi-loader) | Maps the title's executable and resolves its imports |
| [`svi-hle`](crates/svi-hle) | Console system services: memory, threads, files, input, BVH builder… |
| [`svi-gpu`](crates/svi-gpu) | Translates console command lists, resources and memory to D3D12 |
| [`svi-shader`](crates/svi-shader) | Recompiles console shaders, including wave64 on NVIDIA |
| [`svi-pipeline`](crates/svi-pipeline) | Offline conversion of your game data into host formats, with a cache |
| [`svi-formats`](crates/svi-formats) | Texture, audio (XMA) and BCPack formats |
| [`svi-pe`](crates/svi-pe) | PE executable parsing |
| [`svi-core`](crates/svi-core) | Shared config, paths and the asset policy |
| [`svi-game`](crates/svi-game) | Title-specific code: its container formats and build details |
| [`apps/svi`](apps/svi) | The `svi` command line: `run`, `shaders`, `warm`, `config`… |
| [`xtask`](xtask) | Repository checks (`cargo xtask policy`) |

## Development

```powershell
cargo test --workspace --locked      # unit and integration tests
cargo clippy --workspace --locked    # lints
cargo xtask policy                   # makes sure no game data is committed
```

- Enable the pre-commit hook, which runs the policy check, with `git config core.hooksPath .githooks`.
- To compare a performance change, use the same route, the same base build and the same session length, and change one setting at a time.
- Some GPU tests need a D3D12 device and can behave differently from one driver to another.

## Credits

SVI-next exists thanks to the work of these projects and their contributors:

- [Marvisak/VIctory](https://github.com/Marvisak/VIctory) — the loader, console runtime, Direct3D 12 backend and shader recompiler
- [TaynanGT/Vice-Tay](https://github.com/TaynanGT/Vice-Tay) — the direct base of this project
- [fxceless/victory-fork](https://github.com/fxceless/victory-fork), [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX), **codec-d/cool_fox**, [DexNom/VIctory](https://github.com/DexNom/VIctory), [Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD), [FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY), [myokex/victory-amd](https://github.com/myokex/victory-amd)
- The README layout takes inspiration from [ProjectLeonida/mandy](https://github.com/ProjectLeonida/mandy)

Imported work keeps its original authorship in the commit history.

## License

[GPL-3.0-or-later](LICENSE), inherited from VIctory.

SVI-next is an independent project. It is not affiliated with or endorsed by the title's developer, its publisher or Microsoft. All trademarks belong to their owners.
