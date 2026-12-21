# Credits

Kadrift maintainer: [mynameisboss67](https://github.com/mynameisboss67).

- [LARP-AMD](https://github.com/iceboerg00/larp-amd) and its contributors. The baseline is amd-4.7.4, commit `b6f894917840c34f46832ac6b3f46abc65f25790`.
- [LarpCity](https://github.com/larpcity/larp), [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp), [VIctory](https://github.com/Marvisak/VIctory) and their contributors. MVFG incorporates the LarpCity integration from `d659cb9a8f767c9dcc6a5c412fabce8f62fdfca8`.
- [VODKA](https://github.com/skuza-oss/vodka) and [vodka-rdna](https://github.com/VGLALALA/vodka-rdna) for texture layout, detile and sampler work adapted during development.
- [VODKA v0.8.1](https://github.com/skuza-oss/vodka/releases/tag/v0.8.1) for the idle GPU allocation and returned pager memory policies adapted in Kadrift Next.
- [vodka-rdna v1.5.0-pre.2](https://github.com/VGLALALA/vodka-rdna/tree/bcc6cc1b38b45ac727ff074632a1eade11641b05) for DirectStorage staging and read recovery. The recovery follows upstream VODKA and @faisalkindi's recompdev/tequila work. The queue's real-time class follows LarpCity.
- The optional Radeon foliage discard mode follows [LarpCity #3535](https://git.gtahub.st/gamingwithhomie69/larpcity/pulls/3535) as integrated in vodka-rdna. Kadrift limits it to qualifying branches that lead to implicit-derivative texture samples.
- The XeSS multi-frame and pacing integration follows vodka-rdna v1.5.0-pre.2 and retains the OptiScaler / AMD-NR (Coldwood1026) GPL-3.0 attribution in the imported modules.
- [VI-Ultrawide](https://github.com/outcome/VI-Ultrawide) by outcome. The bundled copy retains the MIT notice.
- [Darner](https://github.com/tyr0nsur/Darner) for DualSense, button prompts and mouse camera work. MrEikka and jaxe for RX 6000 work.
- [Microsoft Direct3D 12 Agility SDK](https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2), [AMD FSR SDK](https://gpuopen.com/amd-fsr-sdk/) and [SDL](https://github.com/libsdl-org/SDL/releases/tag/release-3.4.22) have separate licenses.

- [VODKA v0.8.1 PS5 Pro graphics preset](https://github.com/skuza-oss/vodka/blob/v0.8.1/launcher/src/graphics-presets.ts), adapted from recompdev/tequila v0.3.0 and LMB v0.6.3 in VODKA.

Kadrift source is distributed under [GPL-3.0-or-later](LICENSE). The release includes the runtime dependency notices. The source bundle retains vendored library notices and per-file attribution.
