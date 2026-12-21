# Kadrift v3.15

- Adjusted mouse packet delivery across camera blends so each camera consumes a packet once per game tick. XeLL early input is the default with active XeSS frame generation. It can be changed in F10 and takes effect on restart.
- First-run settings use 1920×1080, a 60 FPS limit, FSR Balanced, XeSS 5×, early XeLL and Ultra tree quality. The initial language is Russian. English is available in F10. F10 provides individual graphics settings, profile import and export, and the green F9 overlay reports base and generated rates separately.
- Reuse FSR depth and motion bindings, query texture allocator statistics once for the frame budget, and retire cold D3D12 command allocators when VRAM is under pressure.
- Deduplicate pending decoded-block writes in DirectStorage. Limit the optional in-memory write backlog to 64 MiB on systems with up to 16 GiB RAM. Keep the 4 GiB disk cache cap and low-disk-space safeguards.
- Reclaim ended GPU views that pin superseded render pools after live graphics changes, including changes to global illumination. Keep the existing recording grace period and wait for the GPU work to finish before clearing the views. Reset FSR temporal history after render rebuilds and pass the discontinuity to frame generation.
- Optional Radeon foliage experiment from VODKA-RDNA / LarpCity #3535. Skips the quad query where an alpha kill is followed by sampling that needs implicit derivatives. Disabled by default. Enable it in F10 → Graphics → Level of detail → Foliage edges (experimental) and restart the game. The maintainer did not observe a clear visual change from the experiment on the RX 6600 XT. In the tested scene, distant trees had a different draw range on Low and Ultra.
- The optional -CpuExperiment switch reserves a worker for urgent pipelines and limits background pipeline creation to one worker after the known pipelines are ready.
- On the test PC with a Core i3-12100F and Radeon RX 6600 XT, the maintainer observed approximately 300–500 MB lower VRAM usage in selected scenes and about 100 MB lower RAM usage on average across informal comparisons. The mouse response and performance observations depend on the scene and system.

See [Quick start](QUICKSTART.md) and [Credits](CREDITS.md).
