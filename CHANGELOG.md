# Kadrift v3.16-pre.1

This prerelease packages the tested Unified Pro runner. The executable retains its v3.15 Unified Pro label and is byte-identical to the build used for the rollback playtest.

- Choose Xbox Series S, Xbox Series X, or the experimental PS5 Pro graphics profile under F10 → PS5 Pro → Console profile. Restart to apply. The PS5 Pro profile uses the Series X engine path, keeps its own graphics settings and shares saved games.
- On first selecting Pro with 8 GiB or less of detected dedicated VRAM, reduce BVH quality, reflections and high-detail vehicles, and disable distant RT shadows and full-resolution fog. A faster Radeon with at least 12 GiB is recommended for the full Pro profile.
- Changing the scale of an inactive external upscaler no longer requests a render reset. The setting is retained for later use. Removed DittoSR from the menu because it selected the built-in upscaler. Reduced reference-count operations during FSR dispatch.
- The initial 1080p profile uses FSR Quality 62.5%, XeSS 5× with early XeLL, Low soft shadows and the game's default tree quality. Existing profiles keep their saved values.

# Kadrift v3.15

- Adjusted mouse packet delivery across camera blends so each camera consumes a packet once per game tick. XeLL early input is the default with active XeSS frame generation. It can be changed in F10 and takes effect on restart.
- First-run settings use the maintainer's active configuration, including 1080p, a 60 FPS limit, FSR Balanced, XeSS 5×, early XeLL and Ultra tree quality. F10 provides individual graphics settings, profile import and export, and the green F9 overlay reports base and generated rates separately.
- Reuse FSR depth and motion bindings, query texture allocator statistics once for the frame budget, and retire cold D3D12 command allocators when VRAM is under pressure.
- Deduplicate pending decoded-block writes in DirectStorage. Limit the optional in-memory write backlog to 64 MiB on systems with up to 16 GiB RAM. Keep the 4 GiB disk cache cap and low-disk-space safeguards.
- Reclaim ended views that pin old render pools after settings changes, and reset temporal history after a render rebuild.
- Add opt-in Radeon foliage shader handling. Enable it in F10 → Graphics → Level of detail → Foliage edges (experimental) and restart the game.
- The optional -CpuExperiment switch reserves a worker for urgent pipelines and limits background pipeline creation to one worker after the known pipelines are ready.
- On the test PC with a Core i3-12100F and Radeon RX 6600 XT, the maintainer observed approximately 300–500 MB lower VRAM usage in selected scenes and about 100 MB lower RAM usage on average across informal comparisons. The mouse response and performance observations depend on the scene and system.

See [Quick start](QUICKSTART.md) and [Credits](CREDITS.md).

# Kadrift 3.13

Based on LARP-AMD amd-4.7.4, commit `b6f894917840c34f46832ac6b3f46abc65f25790`. See [credits](CREDITS.md).

- Integrate LarpCity MVFG, the short-tail presentation option, conservative scheduling and paired mouse-axis delivery. Ship a recommended 4× profile and expose 2× through 6× in F10.
- Integrate current CPU work in command preparation, descriptor handling and resource tracking. Keep GPU memory budgets automatic.
- Provide a direct CMD entry point, F10 settings in English and Russian, and separate counters for real frames and frames with generation.
- Read console profile and budgets from F10 on restart. Separate normal play from diagnostic capture and keep benchmark and profile restore controls.

Texture arrival and frame-time spikes in dense scenes remain open. The experimental storage queue changes are outside this release.
