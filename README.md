# Kadrift

[Русский](README.ru.md) · [Quick start](QUICKSTART.md) · [Release notes](RELEASE-NOTES.md) · [Credits](CREDITS.md)

Kadrift v3.16-pre.1 is a Windows x64 compatibility runner based on LARP-AMD 4.7.4 and tuned for AMD Radeon. Extract the Windows x64 package, run `Kadrift.cmd`, and select the folder that contains your game executable. Graphics settings and frame generation are configured in-game with F10.

On a matching 1080p display, Kadrift can present and generate frames at 1920×1080 even when the game submits a 4K interface plane. The first-run settings request XeSS FG 5× with FSR Quality 62.5%, early XeLL, Low soft shadows and the game's default tree quality. The initial language is Russian. English is available in F10. Change individual options in F10 and restart after toggling early input. This experimental snapshot uses the original XeSS SDK DLL and modifies frame generation behavior in memory to allow 5× on the tested RX 6600 XT. The XeSS SDK is subject to its own terms. F9 and F10 show the reported XeSS output rate separately from base FPS. MVFG offers 2×–6×.

The VRAM budget comes from the active adapter. Automatic console selection uses Series X when it detects one adapter with at least 12 GiB of dedicated VRAM, and Series S otherwise. The experimental PS5 Pro option in F10 uses the Series X engine path and its own graphics settings. Existing settings remain available in F10 after updating.

## Build from source

Use an x64 Visual Studio developer shell with C++ build tools, Windows SDK with DXC and Rust via rustup. The repository pins the toolchain. Supply your title files outside the source tree.

```powershell
$env:LARP_RELEASE_VERSION = '4.7.4 Kadrift v3.15 Unified Pro'
$env:VODKA_BUILD_ID = 'kadrift-amd-response-315-pro-unified'
cargo build --locked --release -p larp
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\tools\Test-Public.ps1
```

Place the x64 `D3D12Core.dll` from [Agility SDK 1.620.2](https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2) under `D3D12`. Stage with `tools\Stage-Runtime.ps1 -RequireBinaries`. The Windows package adds the AMD FSR SDK 2.4.0 DLLs and notices under `target\vendor\fsr`, the Intel-signed XeSS SDK 3.0.2 DLLs and `LICENSE.txt` under `target\vendor\xess`, SDL3.dll and its license under `target\vendor\sdl`, the Microsoft license under `D3D12`, and `target\vendor\Rust-dependencies.txt`. Pass `-WithRedistributables` to include them.

Kadrift is distributed under GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
