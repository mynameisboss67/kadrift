# Kadrift

[Русский](README.ru.md) · [Quick start](QUICKSTART.md) · [Release notes](RELEASE-NOTES.md) · [Credits](CREDITS.md)

Kadrift 3.13 is a Windows x64 compatibility runner based on LARP-AMD 4.7.4. Extract the Windows x64 package and run `Kadrift.cmd`. Graphics, frame generation, language and the performance panel are configured inside the game.

The recommended preset starts at 1080p with FSR and MVFG 4×. The VRAM budget follows the active adapter. The runner can detect a single adapter with at least 12 GiB of dedicated memory and choose Series X. Automatic uses Series S when capacity detection is inconclusive. F10 holds the player’s overrides and marks settings applied at the next start.

## Build from source

Use an x64 Visual Studio developer shell with C++ build tools, Windows SDK with DXC and Rust via rustup. The repository pins the toolchain. Supply your title files outside the source tree.

```powershell
$env:LARP_RELEASE_VERSION = '4.7.4 Kadrift 3.13'
$env:VODKA_BUILD_ID = 'kadrift313-public'
cargo build --locked --release -p larp
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\tools\Test-Public.ps1
```

Place the x64 `D3D12Core.dll` from [Agility SDK 1.620.2](https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2) under `D3D12`. Run `powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\tools\Stage-Runtime.ps1 -RequireBinaries` to stage the executable, CMD scripts and built replacement shaders. The redistributable package additionally uses the AMD FSR SDK 2.4.0 signed x64 DLLs and `LICENSE.md` under `target\vendor\fsr`, SDL3.dll and `LICENSE.txt` under `target\vendor\sdl`, and `D3D12\LICENSE.txt`. Stage AMD’s `THIRD-PARTY-NOTICES.md` next to its license and the Windows dependency notices as `target\vendor\Rust-dependencies.txt`. Pass `-WithRedistributables` to include them. See [credits](CREDITS.md).

Kadrift is licensed under GPL-3.0-or-later. See [LICENSE](LICENSE).
