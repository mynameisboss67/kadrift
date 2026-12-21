# Kadrift v3.16-pre.1

This prerelease is based on the Unified Pro runner used for the playtest. The executable was rebuilt to add CPU pipeline priority in F10 and disable crash reporting to disk in normal play.

- Choose Xbox Series S, Xbox Series X, or the experimental PS5 Pro graphics profile under F10 → PS5 Pro → Console profile. Restart to apply. The PS5 Pro profile uses the Series X engine path, keeps its own graphics settings and shares saved games.
- On first selecting Pro with 8 GiB or less of detected dedicated VRAM, reduce BVH quality, reflections and high-detail vehicles, and disable distant RT shadows and full-resolution fog. A faster Radeon with at least 12 GiB is recommended for the full Pro profile.
- Changing the scale of an inactive external upscaler no longer requests a render reset. The setting is retained for later use. Removed DittoSR from the menu because it selected the built-in upscaler. Reduced reference-count operations during FSR dispatch.
- Normal play disables log files, frame-time CSVs, memory traces and crash reports to disk. Select Diagnostics explicitly to collect logs. F9 still reads the performance counters for its live display.
- The initial 1080p profile uses FSR Quality 62.5%, XeSS 5× with early XeLL, Low soft shadows and the game's default tree quality. Existing profiles keep their saved values.

## Experimental features and playtest results

PS5 Pro, optional Radeon foliage edges and CPU pipeline prioritization remain experimental. Both the foliage and CPU priority toggles default to off. CPU pipeline priority is under F10 → Frame pacing → Performance and applies after a restart. Early XeLL can be toggled in F10 and is enabled in the starting profile. AMD Enhanced Sync is an Adrenalin per-application setting. Radeon GPU Profiler is a separate AMD tool for capturing graphics queues and event timings.

The separate trials for eager descriptor release and XeLL before control polling were kept outside this release after a playtest reported less smooth mouse motion and city driving. The separate D3D12 batch returned 16.28 base FPS on baseline and 15.75 on the candidate in one paired run. These trials do not establish a general performance gain.

Test setup: Core i3-12100F, Radeon RX 6600 XT 8 GiB, 16 GB of RAM and Windows 10. If this prerelease feels less smooth on your system, use [Kadrift v3.15](https://github.com/mynameisboss67/kadrift/releases/tag/v3.15).

See [Quick start](QUICKSTART.md) and [Credits](CREDITS.md).
