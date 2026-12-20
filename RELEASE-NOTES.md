# Kadrift 3.14 for AMD Radeon on Windows x64

- **1080p presentation.** On a matching SDR display, the XeSS swap chain stays at 1920×1080 when the game supplies a 4K UI or loading plane. Kadrift scales the planes during presentation. The scene uses the render scale selected in F10. The window can use exact-size borderless presentation on the compatible path.
- **XeSS and MVFG.** The Intel-signed SDK provides XeSS upscaling and XeSS FG. The experimental integration tested here enables XeSS 5× on the RX 6600 XT and adapts generated-frame pacing from vodka-rdna and OptiScaler / AMD-NR. Frame numbers remain sequential across the XeLL presentation path. F9 and F10 count reported XeSS output over a sampling window. MVFG at 3× and above can present the real frame up to 5 ms earlier when the minimum spacing fits.
- **Visual stability.** XeSS upscaling can use the reactive mask. MVFG has improved handling of confidence at moving edges and selects more stable motion for shadow fringes. Areas to assess include animated clothing and moving vehicle shadows.
- **DirectStorage.** Staging limits adapt to installed RAM. Urgent reads have a real-time class. Bounded recovery retries certain file-backed zlib requests and checks the result before delivery.
- **CPU and memory.** Batch presentation barriers and avoid a driver query when obtaining new list scratch. Reclaim cold scratch buffers under VRAM pressure and trim returned pager pages under RAM pressure. DXGI supplies the VRAM budget.
- **Launch and preset.** `Kadrift.cmd` uses quiet play mode. `Diagnostics.cmd` gathers timing and memory data. The recommended profile requests XeSS FG 5× with the tested graphics settings. This package uses a separate settings directory and initializes XeSS 5× on a new profile.

## Local observations

On a Core i3‑12100F and Radeon RX 6600 XT with a 1080p 100 Hz monitor, I saw about 14 base FPS in a previous 4K-output test. In my later 1080p-output session with a local XeSS 5× configuration, I saw 22–26 base FPS and around 90 with generation. Camera movement felt smooth and input delay was barely noticeable to me. I also saw cleaner character clothing and less grain under cars in that session. These are observations from two play sessions. They do not establish a controlled FPS gain or a measured input-to-display latency. The experimental mode changes SDK behavior at runtime. The Intel DLL on disk comes from XeSS SDK 3.0.2.

[Quick start](QUICKSTART.md) · [Credits](CREDITS.md) · [Notice](NOTICE.md)
