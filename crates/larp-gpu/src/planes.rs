//! The display planes of a present, drawn into the window's back buffer.
//!
//! The title hands the display one or two planes with each present
//! (`frame_end`): its back buffer, and, where its video settings ask for a
//! user interface of its own size (its Series S preset does), a second
//! back buffer that its HUD phase draws the whole interface into: start
//! screen, menus, map, HUD (`pass_rphase_hud_postfx_q`; with one plane it
//! draws the interface into a target of its own and lays that over its
//! back buffer itself). Each plane covers the whole screen (the placement
//! it passes is the constant 0, 0, 1, 1) whatever its size, and the
//! console's display lays them over each other.
//!
//! Here the window's back buffer is the screen: every plane is drawn over
//! all of it, stretched if it is of another size, in the order the title
//! gives them, the first as it is and each later one blended over what is
//! there by its alpha. The blend takes the plane's colours as already
//! weighted by its alpha (one, one minus alpha): that is what blending
//! interface elements into a cleared target leaves in it.
//!
//! Not read in the title: the blend its own one-plane path uses for the
//! same picture, and the order under an HDR output mode, where `frame_end`
//! gives the interface first (the layer reports no such mode).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float exposure_mul;
    float paper_white_nits;
    uint flags;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float4 texel(Corner c) : SV_Target {
    float4 col = plane.Sample(stretch, c.uv);
    // flags & 2: SDR UI plane over HDR10 PQ back buffer
    if ((flags & 2u) != 0u) {
        float3 lin709 = pow(saturate(col.rgb), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits);
        return col;
    }
    if (exposure_mul != 1.0) {
        if ((flags & 1u) != 0u) {
            col.rgb = linear_to_pq(pq_to_linear(col.rgb) * exposure_mul);
        } else {
            float3 lin = pow(max(col.rgb, 0.0), 2.2) * exposure_mul;
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
    }
    return col;
}
float4 texel_neutral(Corner c) : SV_Target {
    return plane.Sample(stretch, c.uv);
}
// Only native 1:1 SDR. Correct small luma outliers simultaneously
// on two axes. Keep ramps, hard edges and narrow lines. Opposite
// diagonal disagreement distinguishes slanted edges from checker noise.
Texture2D<float4> interfaceLayer : register(t1);
Texture2D<float4> mate : register(t2);
float lumaAt(int2 p) {
    return dot(plane.Load(int3(p,0)).rgb,float3(0.25,0.625,0.125));
}
float4 compose_pair(Corner c, bool fast) {
    int2 p = int2(c.at.xy);
    float4 base = plane.Load(int3(p,0));
    float4 hud = interfaceLayer.Load(int3(p,0));
    float y = dot(base.rgb,float3(0.25,0.625,0.125));
    float l = lumaAt(p+int2(-1,0)), r = lumaAt(p+int2(1,0));
    float u = lumaAt(p+int2(0,-1)), d = lumaAt(p+int2(0,1));
    // UNORM is finite. A zero axis error makes both lift and support
    // zero. The reference entry compiles away this entire predicate.
    bool apply = true;
    if (fast) {
        float2 test = float2(l+r,u+d)*0.5-y;
        apply = (max(0.0,min(test.x,test.y)) + min(0.0,max(test.x,test.y))) != 0.0;
    }
    [branch] if (apply) {
        float nw = lumaAt(p+int2(-1,-1)), se = lumaAt(p+int2(1,1));
        float ne = lumaAt(p+int2(1,-1)), sw = lumaAt(p+int2(-1,1));
        float2 axes = float2(l+r,u+d)*0.5-y;
        float err = max(0.0,min(axes.x,axes.y)) + min(0.0,max(axes.x,axes.y));
        float edge = max(max(abs(l-r),abs(u-d)),abs((nw+se-ne-sw)*0.5));
        float mask = saturate(1.25-6.0*edge) * saturate(1.8-7.5*abs(err));
        // Symmetric limiting: let the cross converge towards its midpoint,
        // never past it. Reject thin coherent diagonals and one-axis detail.
        float lineDiff = max(abs(nw+se-2.0*y),abs(ne+sw-2.0*y));
        float coherent = saturate(1.0-10.0*lineDiff)*saturate(9.0*edge);
        float lift = clamp(err*0.44,-0.061,0.061)*mask*(1.0-coherent);
        // Out-of-bounds loads are zero, never use them to change a border.
        // Only borrow luma from the other member of the *same* completed
        // pair. No previous-buffer feedback, no accumulation, no extra pass.
        // Neighbour agreement rejects moving edges and broad brightness
        // changes. Protect coherent fine detail, including a one-pixel wire.
        float3 diff = mate.Load(int3(p,0)).rgb - base.rgb;
        float dy = dot(diff,float3(0.25,0.625,0.125));
        float chroma = max(max(abs(diff.r-dy),abs(diff.b-dy)),abs(diff.g-dy));
        float span = max(max(l,r),max(u,d))-min(min(l,r),min(u,d));
        float mean = (l+r+u+d)*0.25;
        float pulse = mean-y;
        float patterned = saturate(48.0*abs(err)) * saturate(2.0-6.0*edge);
        float alternating = saturate(128.0*abs(err))*saturate(96.0*(abs(pulse)-0.25*span)) *
                            saturate(1.75-5.0*max(abs(l-r),abs(u-d)));
        float agreement = saturate(2.2-10.0*abs(dy))*saturate(1.25-16.0*chroma);
        float weight = (dy*pulse > 0.0) ? max(patterned,alternating)*agreement : 0.0;
        // Do not overshoot the local mean or reverse the spatial correction.
        // This is a residual against the spatial result, not a choice between
        // two competing gains. Bound the total by both the pair and neighbours.
        float toward = max(0.0, min(0.5*abs(dy),0.60*abs(pulse))-abs(lift));
        float support = saturate(56.0*abs(err))*(1.0-coherent);
        float correction = lift + sign(dy)*min(toward,0.034)*weight*support;
        correction = clamp(correction,-0.078,0.078);
        if (all(p > 0) && all(p < int2(1919,1079))) base.rgb = saturate(base.rgb+correction);
    }
    // Premultiplied HUD, including additive colour at alpha zero.
    return hud + base*(1.0-hud.a);
}
float4 texel_pair(Corner c) : SV_Target { return compose_pair(c, false); }
float4 texel_pair_fast(Corner c) : SV_Target { return compose_pair(c, true); }
// Diagnostic control: same real/synthetic inputs and premultiplied HUD.
float4 texel_pair_raw(Corner c) : SV_Target {
    int3 p = int3(int2(c.at.xy), 0);
    float4 hud = interfaceLayer.Load(p);
    return hud + plane.Load(p)*(1.0-hud.a);
}
float4 texel_clear_blend(Corner c) : SV_Target {
    float4 col = plane.Sample(stretch, c.uv);
    // ONE + INV_SRC_ALPHA in every channel. Alpha alone is insufficient:
    // even a zero-alpha texel may add its nonzero RGB into the back buffer.
    if (all(col == 0.0)) discard;
    return col;
}
"#;

/// Live exposure offset in EV (`LARP_EXPOSURE`, -2.0 to +2.0, 0.0 = off), stored as f32 bits.
static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);

/// Sets the live exposure offset in EV (clamped to `-2.0..=2.0`, 0.0 = off).
pub fn ask_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Current exposure offset in EV.
pub fn exposure_ev() -> f32 {
    f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed))
}

/// Whether a non-zero exposure offset is currently active.
pub(crate) fn exposure_active() -> bool {
    exposure_ev().abs() > 1e-4
}

/// Status string for the F10 settings menu.
pub fn exposure_status() -> String {
    let ev = exposure_ev();
    if ev.abs() <= 1e-4 {
        String::new()
    } else {
        let sign_ev = format!("{ev:+.2}");
        let mul = format!("{:.2}", ev.exp2());
        larp_core::i18n::format("status.exposure_active", &[&sign_ev, &mul])
    }
}

/// Views of planes, in a heap of ours used as a ring: a view lasts until
/// its list has run, and a present records one for each plane it draws.
const VIEWS: u32 = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Texel {
    Original,
    Neutral,
    ClearBlend,
    Pair,
    PairFast,
    PairRaw,
}

fn pair_variant(value: &str) -> Texel {
    match value {
        "fast" => Texel::PairFast,
        "raw" => Texel::PairRaw,
        _ => Texel::Pair,
    }
}

fn pair_shader() -> Texel {
    static SHADER: OnceLock<Texel> = OnceLock::new();
    *SHADER.get_or_init(|| pair_variant(&std::env::var("LARP_R36_PAIR").unwrap_or_default()))
}

fn select_texel(sdr: bool, mul: f32, byte_unorm: bool, blend: bool, neutral: bool, clear_blend: bool) -> Texel {
    if !sdr || mul != 1.0 || !byte_unorm {
        Texel::Original
    } else if blend && clear_blend {
        Texel::ClearBlend
    } else if neutral {
        Texel::Neutral
    } else {
        Texel::Original
    }
}

fn byte_unorm(format: DXGI_FORMAT) -> bool {
    format == DXGI_FORMAT_R8G8B8A8_UNORM || format == DXGI_FORMAT_B8G8R8A8_UNORM
}

/// What the planes are drawn with: the heap of their views, the root
/// signature, and a pipeline for each back buffer format, blending or not
/// (`None`: the host refused).
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, Texel, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "present planes: nothing to draw them with, only the first is shown, if it has the window's size");
            None
        }
    })
    .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let interface_range = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 1, ..range };
        let mate_range = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 2, ..range };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 3,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &interface_range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &mate_range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameter, range and
        // sampler; the blob's bytes are used before it is dropped; plain
        // heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: 3 * VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
            })
        }
    }

    /// The pipeline that draws into a target of `format`, blending over it
    /// (`blend`) or not, and using the selected shader.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool, shader: Texel) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, _, pipeline)) = made.iter().find(|m| (m.0, m.1, m.2) == (format.0, blend, shader)) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, format, blend, shader) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                if shader == Texel::Original {
                    tracing::warn!(error = %e, format = format.0, blend, "present planes: no pipeline to draw one, it is not shown");
                } else {
                    tracing::warn!(error = %e, format = format.0, blend, ?shader, "present planes: SDR specialization unavailable; using original");
                }
                None
            }
        };
        made.push((format.0, blend, shader, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool, shader: Texel) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
        let entry = match shader {
            Texel::Original => s!("texel"),
            Texel::Neutral => s!("texel_neutral"),
            Texel::ClearBlend => s!("texel_clear_blend"),
            Texel::Pair => s!("texel_pair"),
            Texel::PairFast => s!("texel_pair_fast"),
            Texel::PairRaw => s!("texel_pair_raw"),
        };
        let ps = crate::host::compile(SOURCE, entry, s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

/// Records into `list`, a list of the layer's own, the draw of `plane`
/// over all of `back`: `back` a render target of `size` and `format`,
/// `plane` readable by pixel shaders and viewed as `viewed`; blended over
/// what `back` holds (`blend`) or in place of it. The draw sets the list's
/// descriptor heap, root signature, pipeline, target, viewport, scissor
/// and topology and puts none of them back. False if nothing was drawn.
/// `last`: this is the picture's last draw before the screen, so it is fitted
/// to the window's shape ([`aspect_viewport`]) and takes the exposure; not
/// `last`: over all of `back` as it is, because a later draw does both
/// (AMD's swap chain's present callback, `crate::fsrfg::fits`: its frame
/// generation must be given the whole picture, which its depth and motion
/// vectors are of, and not one drawn smaller between black bars).
///
/// Computes an aspect-preserving viewport inside `buf` (`[buf_w, buf_h]`) for a window
/// client size `win` (`[win_w, win_h]`) so DWM's stretch onto 16:10 (`1920x1200`),
/// 21:9 (`3440x1440`), or 32:9 (`5120x1440`) monitors produces unstretched square pixels
/// with black letterbox/pillarbox bars (Issue #22). Returns `None` when the aspect ratio
/// already matches within 1% (all 16:9 monitors) or when `LARP_STRETCH=1` is set.
fn aspect_viewport_for(buf: [u32; 2], win: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || win[0] == 0 || win[1] == 0 {
        return None;
    }
    let buf_ar = buf[0] as f32 / buf[1] as f32;
    let win_ar = win[0] as f32 / win[1] as f32;
    if (win_ar - buf_ar).abs() / buf_ar < 0.01 {
        return None;
    }
    let (bw, bh) = (buf[0] as f32, buf[1] as f32);
    let (x, y, w, h) = if win_ar < buf_ar {
        // Taller monitor (e.g. 1920x1200 16:10): letterbox top & bottom.
        let h = bh * (win_ar / buf_ar);
        (0.0, (bh - h) * 0.5, bw, h)
    } else {
        // Wider monitor (e.g. 3440x1440 21:9, 5120x1440 32:9): pillarbox left & right.
        let w = bw * (buf_ar / win_ar);
        ((bw - w) * 0.5, 0.0, w, bh)
    };
    Some(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

pub(crate) fn aspect_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    static STRETCH: OnceLock<bool> = OnceLock::new();
    if *STRETCH.get_or_init(|| std::env::var("LARP_STRETCH").is_ok_and(|v| v.trim() == "1")) {
        return None;
    }
    let win = crate::host::shown_client_size()?;
    aspect_viewport_for(buf, win)
}

pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    last: bool,
) -> bool {
    let target = host.rtv(0, Some(back), None);
    record_to(host, list, target, size, format, plane, viewed, blend, last)
}

/// Verify the exact nonblended PSO before allocating a smaller overlay.
/// A failed compile must leave the original copy path available.
pub(crate) fn supports_overlay_copy(host: &crate::host::Host, format: DXGI_FORMAT) -> bool {
    byte_unorm(format) && pass(&host.device)
        .and_then(|p| p.pipeline(&host.device, format, false, Texel::Original)).is_some()
}

/// As [`record`], for native presentation including the native FSR pair.
/// Wrapper callbacks continue to use record/record_to.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_native(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    last: bool,
) -> bool {
    static SWITCHES: OnceLock<(bool, bool)> = OnceLock::new();
    let switches = *SWITCHES.get_or_init(|| {
        let on = |key| std::env::var_os(key).as_deref() == Some(std::ffi::OsStr::new("1"));
        (on("LARP_PRESENT_NEUTRAL"), on("LARP_PRESENT_CLEAR_BLEND"))
    });
    let switches = if last && (switches.0 || switches.1) && byte_unorm(format) && byte_unorm(viewed) {
        // SAFETY: the back buffer is live. Do not specialize if a swap-chain
        // wrapper actually returns a different resource format.
        if unsafe { back.GetDesc() }.Format == format { switches } else { (false, false) }
    } else {
        (false, false)
    };
    let target = host.rtv(0, Some(back), None);
    record_impl(host, list, target, size, format, plane, viewed, blend, last, switches, None)
}

/// As [`record`], into a render target view the caller made of the back
/// buffer: for a list of another thread's (AMD's swap chain's present
/// callback, `crate::fsrfg`), which must not share the host's views.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_to(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    target: D3D12_CPU_DESCRIPTOR_HANDLE,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    last: bool,
) -> bool {
    record_impl(host, list, target, size, format, plane, viewed, blend, last, (false, false), None)
}

/// Only surfaces retained by Presenting through the GPU fence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_pair(
    host: &crate::host::Host, list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource, format: DXGI_FORMAT, scene: &ID3D12Resource,
    ui: &ID3D12Resource, ui_format: DXGI_FORMAT, mate: Option<&ID3D12Resource>,
) -> bool {
    if !byte_unorm(format) || !byte_unorm(ui_format) || crate::hdr::hdr_active()
        || exposure_active() || aspect_viewport([1920,1080]).is_some() { return false; }
    // Both scene inputs must be readable, including the optional reference.
    if mate == Some(back) || scene == back || ui == back { return false; }
    for (resource, expected) in [(back,format),(scene,format),(ui,ui_format)].into_iter()
        .chain(mate.map(|r| (r,format))) {
        let d = unsafe { resource.GetDesc() };
        if d.Format != expected || (d.Width,d.Height) != (1920,1080)
            || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.DepthOrArraySize != 1
            || d.MipLevels != 1 || d.SampleDesc.Count != 1
            || (resource != back && d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE))
        { return false; }
    }
    record_impl(host, list, host.rtv(0,Some(back),None), [1920,1080], format, scene,
        format, false, false, (false,false), Some((ui,ui_format,mate)))
}

#[allow(clippy::too_many_arguments)]
fn record_impl(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    target: D3D12_CPU_DESCRIPTOR_HANDLE,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    last: bool,
    switches: (bool, bool),
    pair: Option<(&ID3D12Resource, DXGI_FORMAT, Option<&ID3D12Resource>)>,
) -> bool {
    let Some(pass) = pass(&host.device) else { return false };
    let hdr = crate::hdr::hdr_active();
    let exposure_mul = if blend || !last { 1.0f32 } else { exposure_ev().exp2() };
    let mut shader = if pair.is_some() { pair_shader() } else if switches.0 || switches.1 {
        select_texel(!hdr, exposure_mul, byte_unorm(format) && byte_unorm(viewed), blend, switches.0, switches.1)
    } else {
        Texel::Original
    };
    let pipeline = pass.pipeline(&host.device, format, blend, shader).or_else(|| {
        if matches!(shader, Texel::Original | Texel::Pair) {
            return None;
        }
        shader = if pair.is_some() { Texel::Pair } else { Texel::Original };
        pass.pipeline(&host.device, format, blend, shader)
    });
    let Some(pipeline) = pipeline else { return false };
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS;
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    // SAFETY: an open list; a slot of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        // Preserve all 64 in-flight slots per view. A single picture is
        // its own reference so that dy is identically zero on a reset.
        let third = if let Some((_, _, Some(other))) = pair {
            let at = 2 * VIEWS * pass.step;
            let target = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + at as usize };
            host.device.CreateShaderResourceView(other, Some(&view), target);
            crate::shows::wrote(target, Some(other), "as a stable FSR pair reference");
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + u64::from(at) }
        } else { gpu };
        list.SetGraphicsRootDescriptorTable(3, third);
        let second = if let Some((ui, ui_format, _)) = pair {
            let at = VIEWS * pass.step;
            let target = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + at as usize };
            let ui_view = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: ui_format, ..view };
            host.device.CreateShaderResourceView(ui, Some(&ui_view), target);
            crate::shows::wrote(target, Some(ui), "as compact pair interface");
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + u64::from(at) }
        } else { gpu };
        list.SetGraphicsRootDescriptorTable(2, second);
        let paper_white = crate::hdr::paper_white();
        let flags: u32 = if hdr && blend {
            2
        } else if hdr {
            1
        } else {
            0
        };
        let constants = [exposure_mul.to_bits(), paper_white.to_bits(), flags];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        let fitted = if last { aspect_viewport(size) } else { None };
        let vp = fitted.unwrap_or(D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        });
        if !blend && fitted.is_some() {
            list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
        }
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    match shader {
        Texel::Original => {}
        Texel::Pair | Texel::PairFast | Texel::PairRaw => {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::info!(?shader, "round3.4 native FSR: fused 1080p SDR scene and HUD recorded"));
        }
        Texel::Neutral => {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::info!("present planes: first neutral draw recorded"));
        }
        Texel::ClearBlend => {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::info!("present planes: first clear-blend draw recorded"));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_variants_are_explicit_and_keep_the_original_default() {
        for value in ["", "0", "1", "broken"] {
            assert_eq!(pair_variant(value), Texel::Pair);
        }
        assert_eq!(pair_variant("raw"), Texel::PairRaw);
        assert_eq!(pair_variant("fast"), Texel::PairFast);
    }

    #[test]
    fn sdr_texel_paths_require_exact_neutral_constants_and_byte_formats() {
        for sdr in [false, true] {
            for mul in [f32::NAN, -0.0, 0.0, f32::from_bits(1.0f32.to_bits() - 1), 1.0, 1.0001, 2.0] {
                for byte in [false, true] {
                    for blend in [false, true] {
                        for neutral in [false, true] {
                            for clear in [false, true] {
                                let got = select_texel(sdr, mul, byte, blend, neutral, clear);
                                assert_eq!(got != Texel::Original, sdr && mul == 1.0 && byte && (neutral || blend && clear));
                                assert_eq!(got == Texel::ClearBlend, sdr && mul == 1.0 && byte && blend && clear);
                            }
                        }
                    }
                }
            }
        }
        for i in -1..=192 {
            let f = DXGI_FORMAT(i);
            assert_eq!(byte_unorm(f), f == DXGI_FORMAT_R8G8B8A8_UNORM || f == DXGI_FORMAT_B8G8R8A8_UNORM);
        }
    }

    #[cfg(windows)]
    #[test]
    fn native_sdr_shader_entries_compile() {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).expect("FXC present triangle");
        assert!(vs.starts_with(b"DXBC"));
        for entry in [s!("texel"), s!("texel_neutral"), s!("texel_clear_blend"), s!("texel_pair"), s!("texel_pair_fast"), s!("texel_pair_raw")] {
            let ps = crate::host::compile(SOURCE, entry, s!("ps_5_1")).expect("FXC present pixel shader without fallback");
            assert!(ps.starts_with(b"DXBC"));
        }
    }

    #[test]
    fn aspect_viewport_matches_16_9_and_letterboxes_16_10_and_21_9() {
        assert!(aspect_viewport_for([3840, 2160], [1920, 1080]).is_none());
        assert!(aspect_viewport_for([3840, 2160], [2560, 1440]).is_none());
        // 1920x1200 (16:10): letterboxed vertically so displayed image is 1920x1080
        let vp = aspect_viewport_for([3840, 2160], [1920, 1200]).unwrap();
        assert_eq!(vp.TopLeftX, 0.0);
        assert!((vp.Height - 1944.0).abs() < 0.5);
        assert!((vp.TopLeftY - 108.0).abs() < 0.5);
        // 3440x1440 (21:9): pillarboxed horizontally so displayed image is 2560x1440
        let uw = aspect_viewport_for([3840, 2160], [3440, 1440]).unwrap();
        assert_eq!(uw.TopLeftY, 0.0);
        assert!((uw.Width - 2857.67).abs() < 1.0);
    }
}
