//! The car's mark each frame and the distortion field made of it (`mask.hlsl`),
//! from our copies of the frame's depth, stencil and motion vectors.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

const SOURCE: &str = include_str!("mask.hlsl");

/// The shader's PASS numbers.
const NEAREST: usize = 0;
const MARK: usize = 1;
const ROWS: usize = 2;
const COLUMNS: usize = 3;
const FIELD: usize = 4;
const BOX: usize = 5;
const UNDER: usize = 6;
const PASSES: usize = 7;
// 4 pixels/thread. Multiples of 64 leave no partial AMD wave.
const SHORT_ROWS: usize = PASSES;
const SHORT_COLUMNS: usize = PASSES + 1;
const ROW_THREADS: u32 = 320;
const COL_THREADS: u32 = 192;

/// Rounds of spreading the mark along rows, then columns.
const SPREADS: usize = 4;
/// The longest line a spread takes (1024 threads of 4 pixels).
const LONGEST: u32 = 4096;

/// t0-t3: stencil, motion, depth, previous mark; u0-u3: mark, field, nearest seed, box.
const TABLE: u32 = 8;
const SRVS: u32 = 4;
/// A ring of tables, each in use until its list has run.
const TABLES: u32 = 32;

/// Stencil: any vehicle part, and a vehicle's body (`stencil & BODY_MASK == BODY`).
const VEHICLE_STENCIL: u32 = 0x40;
const BODY_MASK: u32 = 0x43;
const BODY: u32 = 0x42;

const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

#[repr(C)]
#[derive(Clone, Copy)]
struct Settings {
    render: [u32; 2],
    vectors_size: [u32; 2],
    motion_scale: [f32; 2],
    stencil_bits: u32,
    seed_mask: u32,
    seed_value: u32,
    depth_inverted: u32,
    before_valid: u32,
    unit: f32,
    zone_unit: f32,
    shadow_zone: u32,
    zoom: f32,
}
const SETTINGS: u32 = (size_of::<Settings>() / 4) as u32;
const _: () = assert!(size_of::<Settings>() == 60);

struct Shared {
    root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        Self::compile(device, SOURCE)
    }

    fn compile(device: &ID3D12Device, program: &str) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - SRVS, SRVS),
        ];
        let params = [
            crate::host::root_param_constants(0, SETTINGS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let root = crate::host::root_signature_from_params(device, &params)
            .map_err(|e| format!("its root signature ({e})"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain creation.
        let views: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: TABLE * TABLES,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .map_err(|e| format!("its heap ({e})"))?;
        let mut pipelines = Vec::with_capacity(PASSES+2);
        for index in 0..PASSES+2 {
            let (pass, threads) = match index {
                SHORT_ROWS => (ROWS,ROW_THREADS),
                SHORT_COLUMNS => (COLUMNS,COL_THREADS),
                _ => (index,1024),
            };
            let source = format!("#define PASS {pass}\n#define MASK_THREADS {threads}\n{program}");
            let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .map_err(|e| format!("its pass {pass} did not compile ({e})"))?;
            // SAFETY: the description points at the live code and root signature through the call.
            let pso = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))?;
            pipelines.push(pso);
        }
        // SAFETY: plain queries of a live heap and device.
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                next: AtomicU32::new(0),
            })
        }
    }
}

/// The depth and stencil plane formats of a depth texture with a stencil.
fn plane_views(format: DXGI_FORMAT) -> Option<(DXGI_FORMAT, DXGI_FORMAT)> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            Some((DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, DXGI_FORMAT_X32_TYPELESS_G8X24_UINT))
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            Some((DXGI_FORMAT_R24_UNORM_X8_TYPELESS, DXGI_FORMAT_X24_TYPELESS_G8_UINT))
        }
        _ => None,
    }
}

fn motion_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        _ => None,
    }
}

/// One frame's inputs, in [`REST`].
pub(crate) struct Inputs<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
    /// Also mark the zone where the car's shadow can fall.
    pub shadow: bool,
    /// Vertical field of view, in radians.
    pub fov: f32,
}

fn sane_fov(fov: f32) -> bool {
    fov > 0.01 && fov < 3.1
}

/// The screen-space scale of things still against the camera when the field
/// of view goes from `before` (sane) to `now`, within 10%.
fn zoom(before: f32, now: f32) -> f32 {
    if !sane_fov(now) {
        return 1.0;
    }
    ((before / 2.0).tan() / (now / 2.0).tan()).clamp(0.9, 1.1)
}

pub(crate) struct Mask {
    size: [u32; 2],
    /// This frame's and the previous frame's, by turns; `next` is written next.
    marks: [ID3D12Resource; 2],
    next: usize,
    before_valid: bool,
    fov_before: Option<f32>,
    /// Nearest seed plus 4096 dirty flags per axis, and the 4x1 mark box.
    nearest: ID3D12Resource,
    bounds: ID3D12Resource,
    field: ID3D12Resource,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Mask {}

fn texture(size: [u32; 2], format: DXGI_FORMAT, state: D3D12_RESOURCE_STATES, what: &str) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    // Committed, so zeroed.
    crate::dlssfg::texture(&desc, state).ok_or_else(|| format!("{what} could not be made"))
}

impl Mask {
    pub(crate) fn new(size: [u32; 2]) -> Result<Mask, String> {
        let host = crate::host::host().ok_or("no host device")?;
        shared(&host.device)?;
        if size[0] > LONGEST || size[1] > LONGEST {
            return Err(format!("render size {}x{} is past the spread's {LONGEST}", size[0], size[1]));
        }
        Ok(Mask {
            size,
            marks: [
                texture(size, DXGI_FORMAT_R32_UINT, REST, "a mark")?,
                texture(size, DXGI_FORMAT_R32_UINT, REST, "a mark")?,
            ],
            next: 0,
            before_valid: false,
            fov_before: None,
            nearest: texture([65, 128], DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "the nearest seed")?,
            bounds: texture([4, 1], DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "the mark's box")?,
            field: texture(size, DXGI_FORMAT_R16G16_FLOAT, REST, "the distortion field")?,
        })
    }

    pub(crate) fn size(&self) -> [u32; 2] {
        self.size
    }

    /// Records this frame's mark into `list`; returns the field, left in [`REST`].
    pub(crate) fn record(&mut self, list: &ID3D12GraphicsCommandList, f: &Inputs) -> Result<&ID3D12Resource, String> {
        let host = crate::host::host().ok_or("no host device")?;
        let device = &host.device;
        self.record_on(list, f, device, shared(device)?)
    }

    fn record_on(&mut self, list: &ID3D12GraphicsCommandList, f: &Inputs, device: &ID3D12Device, shared: &Shared) -> Result<&ID3D12Resource, String> {
        if f.render != self.size {
            return Err(format!("the frame's render size {:?} is not the mark's {:?}", f.render, self.size));
        }
        // SAFETY: live resources.
        let (depth_desc, vectors_desc) = unsafe { (f.depth.GetDesc(), f.vectors.GetDesc()) };
        let (depth_format, stencil_format) = plane_views(depth_desc.Format)
            .ok_or_else(|| format!("the depth (format {}) has no stencil", depth_desc.Format.0))?;
        let motion_format =
            motion_view(vectors_desc.Format).ok_or_else(|| format!("motion vectors of format {}", vectors_desc.Format.0))?;
        if depth_desc.Width < u64::from(f.render[0]) || depth_desc.Height < f.render[1] {
            return Err("the depth is smaller than the render size".to_owned());
        }
        if vectors_desc.Width < u64::from(f.vectors_size[0]) || vectors_desc.Height < f.vectors_size[1] {
            return Err("the motion vectors are smaller than their size in use".to_owned());
        }
        if f.reset {
            self.before_valid = false;
            self.fov_before = None;
        }
        let zoom = self.fov_before.map_or(1.0, |before| zoom(before, f.fov));
        self.fov_before = sane_fov(f.fov).then_some(f.fov);
        let write = self.next;
        let before = 1 - write;
        let settings = Settings {
            render: f.render,
            vectors_size: [f.vectors_size[0].max(1), f.vectors_size[1].max(1)],
            motion_scale: f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
            stencil_bits: VEHICLE_STENCIL,
            seed_mask: BODY_MASK,
            seed_value: BODY,
            depth_inverted: u32::from(f.depth_inverted),
            before_valid: u32::from(self.before_valid),
            unit: super::field_unit(f.render),
            zone_unit: super::zone_unit(f.render),
            shadow_zone: u32::from(f.shadow),
            zoom,
        };

        let slot = shared.next.fetch_add(1, Relaxed) % TABLES * TABLE;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
        let table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) };
        let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, plane: u32, at: u32| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: plane, ..Default::default() },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), cpu(at)) };
        };
        let uav = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: u32| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), cpu(at)) };
        };
        srv(f.depth, stencil_format, 1, 0);
        srv(f.vectors, motion_format, 0, 1);
        srv(f.depth, depth_format, 0, 2);
        srv(&self.marks[before], DXGI_FORMAT_R32_UINT, 0, 3);
        uav(&self.marks[write], DXGI_FORMAT_R32_UINT, 4);
        uav(&self.field, DXGI_FORMAT_R16G16_FLOAT, 5);
        uav(&self.nearest, DXGI_FORMAT_R32_UINT, 6);
        uav(&self.bounds, DXGI_FORMAT_R32_UINT, 7);

        let all_uav = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
        let groups = [self.size[0].div_ceil(8), self.size[1].div_ceil(8)];
        // SAFETY: an open list; every resource is in its resting state, left
        // there, and kept by the caller until the list has run.
        unsafe {
            list.ResourceBarrier(&[
                transition(&self.marks[write], REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.field, REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            list.SetComputeRoot32BitConstants(0, SETTINGS, (&raw const settings).cast(), 0);
            list.SetComputeRootDescriptorTable(1, table);
            let dispatch = |pass: usize, x: u32, y: u32| {
                list.SetPipelineState(&shared.pipelines[pass]);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(std::slice::from_ref(&all_uav));
            };
            dispatch(NEAREST, groups[0], groups[1]);
            dispatch(MARK, groups[0], groups[1]);
            let rows = if self.size[0] <= ROW_THREADS*4 { SHORT_ROWS } else { ROWS };
            let columns = if self.size[1] <= COL_THREADS*4 { SHORT_COLUMNS } else { COLUMNS };
            for _ in 0..SPREADS {
                dispatch(rows, self.size[1], 1);
                dispatch(columns, self.size[0], 1);
            }
            dispatch(BOX, groups[0], groups[1]);
            dispatch(UNDER, groups[0], groups[1]);
            dispatch(FIELD, groups[0], groups[1]);
            list.ResourceBarrier(&[
                transition(&self.marks[write], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST),
                transition(&self.field, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST),
            ]);
        }
        self.next = before;
        self.before_valid = true;
        Ok(&self.field)
    }
}



#[cfg(test)]
#[test]
#[ignore="offscreen D3D12, needs previous shader"]
fn compare_masks_on_device() {
    use crate::dlssfg::overlay_checks::{buffer,copy_location};
    use windows::Win32::Foundation::{RECT,CloseHandle,WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;
    let host=crate::host::host().expect("D3D12 host");
    let device=&host.device;
    let old=std::fs::read_to_string(std::env::var_os("LARP_MASK_REFERENCE").unwrap()).unwrap();
    let reference=Shared::compile(device,&old).unwrap();
    let candidate=shared(device).unwrap();
    // SAFETY: descriptors, resources and PSOs are retained through the fence.
    unsafe {
        let q:ID3D12CommandQueue=device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC{
            Type:D3D12_COMMAND_LIST_TYPE_DIRECT,..Default::default()}).unwrap();
        let hz=q.GetTimestampFrequency().unwrap();
        for size in [[1200u32,672u32],[1280,720],[1277,713],[1301,781],[1120,624]] {
            let [w,h]=size;
            let mut masks=[Mask::new(size).unwrap(),Mask::new(size).unwrap()];
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,&alloc,None).unwrap();
            let mut d=masks[0].field.GetDesc();
            let mut fp=D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes=0;
            device.GetCopyableFootprints(&d,0,1,0,Some(&mut fp),None,None,Some(&mut bytes));
            let stride=bytes.next_multiple_of(512);
            d.Format=DXGI_FORMAT_R24G8_TYPELESS;
            d.Flags=D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            let dw=D3D12_RESOURCE_STATE_DEPTH_WRITE;
            let depth=crate::dlssfg::texture(&d,dw).unwrap();
            let heap:ID3D12DescriptorHeap=device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type:D3D12_DESCRIPTOR_HEAP_TYPE_DSV,NumDescriptors:1,..Default::default()}).unwrap();
            let view=heap.GetCPUDescriptorHandleForHeapStart();
            let desc=D3D12_DEPTH_STENCIL_VIEW_DESC{ Format:DXGI_FORMAT_D24_UNORM_S8_UINT,
                ViewDimension:D3D12_DSV_DIMENSION_TEXTURE2D,..Default::default() };
            device.CreateDepthStencilView(&depth,Some(&desc),view);
            let rt=D3D12_RESOURCE_STATE_RENDER_TARGET;
            let motion=crate::dlssfg::texture(&D3D12_RESOURCE_DESC {
                Format:DXGI_FORMAT_R16G16_FLOAT, Flags:D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..d
            },rt).unwrap();
            crate::host::invalidate_target_views();
            let mv=host.rtv(0,Some(&motion),None);
            const N:u32=16;
            let mut stamp=None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC{Type:D3D12_QUERY_HEAP_TYPE_TIMESTAMP,Count:N*4,NodeMask:0},&mut stamp).unwrap();
            let stamp:ID3D12QueryHeap=stamp.unwrap();
            let base=2*stride*u64::from(N);
            let back=buffer(device,D3D12_HEAP_TYPE_READBACK,base+u64::from(N)*32,D3D12_RESOURCE_FLAG_NONE,D3D12_RESOURCE_STATE_COPY_DEST);
            let clear=D3D12_CLEAR_FLAG_DEPTH|D3D12_CLEAR_FLAG_STENCIL;
            for k in 0..N {
                list.ClearDepthStencilView(view,clear,0.5,0,None);
                if k%4>=2 {
                    // Disconnected runs, late turns between rows and columns,
                    // outer tiles and incompatible depths. Keep the known
                    // foreground probe below unobstructed.
                    if k>=8 {
                        for i in 0..28i32 {
                            let left=(i*173+k as i32*13)%(w as i32-82);
                            let top=(i*97+k as i32*37)%(h as i32-88);
                            let depth_value=if i%3==0 {0.6} else {0.8};
                            list.ClearDepthStencilView(view,clear,depth_value,0x40,Some(&[
                                RECT{left,top,right:left+81,bottom:top+4},
                                RECT{left,top,right:left+5,bottom:top+87},
                            ]));
                        }
                    }
                    let shift=(k as i32*19)%120;
                    list.ClearDepthStencilView(view,clear,0.8,0x42,Some(&[RECT{left:489+shift,top:460,right:780+shift,bottom:597}]));
                    list.ClearDepthStencilView(view,clear,0.8,0x40,Some(&[RECT{left:0,top:526,right:w as i32,bottom:541}]));
                    list.ClearDepthStencilView(view,clear,0.8,0x40,Some(&[RECT{left:12,top:2,right:31,bottom:h as i32}]));
                    list.ClearDepthStencilView(view,clear,0.34,0x40,Some(&[RECT{left:962,top:499,right:976,bottom:551}]));
                }
                list.ClearRenderTargetView(mv,&[0.;4],None);
                if k>=8 {
                    list.ClearRenderTargetView(mv,&[160.,0.,0.,0.],
                        Some(&[RECT{left:0,top:598,right:w as i32,bottom:h as i32}]));
                }
                list.ResourceBarrier(&[transition(&depth,dw,REST),transition(&motion,rt,REST)]);
                let input=Inputs{depth:&depth,vectors:&motion,render:size,vectors_size:size,vectors_scale:[1.,1.],
                    depth_inverted:true,reset:k==0||k==9,shadow:k%8<4,fov:1.+(k%4) as f32*0.005};
                for j in 0..2 {
                    let index=(k+j)%2;
                    let sample=k*2+index;
                    list.EndQuery(&stamp,D3D12_QUERY_TYPE_TIMESTAMP,sample*2);
                    let field=masks[index as usize].record_on(&list,&input,device,
                        if index==0 { &reference } else { candidate }).unwrap();
                    list.EndQuery(&stamp,D3D12_QUERY_TYPE_TIMESTAMP,sample*2+1);
                    list.ResourceBarrier(&[transition(field,REST,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    fp.Offset=u64::from(sample)*stride;
                    list.CopyTextureRegion(&copy_location(&back,Some(fp)),0,0,0,&copy_location(field,None),None);
                    list.ResourceBarrier(&[transition(field,D3D12_RESOURCE_STATE_COPY_SOURCE,REST)]);
                }
                list.ResourceBarrier(&[transition(&depth,REST,dw),transition(&motion,REST,rt)]);
            }
            list.ResolveQueryData(&stamp,D3D12_QUERY_TYPE_TIMESTAMP,0,N*4,&back,base);
            list.Close().unwrap();
            q.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence:ID3D12Fence=device.CreateFence(0,D3D12_FENCE_FLAG_NONE).unwrap();
            let event=CreateEventW(None,false,false,None).unwrap();
            q.Signal(&fence,1).unwrap();
            fence.SetEventOnCompletion(1,event).unwrap();
            assert_eq!(WaitForSingleObject(event,15000),WAIT_OBJECT_0);
            let _=CloseHandle(event);
            device.GetDeviceRemovedReason().unwrap();
            let mut ptr=std::ptr::null_mut();
            back.Map(0,None,Some(&mut ptr)).unwrap();
            let all=std::slice::from_raw_parts(ptr.cast::<u8>(),base as usize);
            let ts=std::slice::from_raw_parts(ptr.cast::<u8>().add(base as usize).cast::<u64>(),4*N as usize);
            let mut times:[Vec<f64>;4]=Default::default();
            for k in 0..N as usize {
                let frame=|i:usize,y:usize| {
                    let start=(2*k+i)*stride as usize+y*fp.Footprint.RowPitch as usize;
                    &all[start..start+4*w as usize]
                };
                for y in 0..h as usize {
                    assert!(frame(0,y)==frame(1,y),"difference at {size:?} frame {k} row {y}");
                }
                if k%4>=2 { assert_ne!(&frame(0,534)[640*4..640*4+2], &[0,0]); }
                for j in 0..2 {
                    let at=k*4+2*j;
                    if k>=4 { times[(k%4)/2*2+j].push((ts[at+1]-ts[at]) as f64*1e6/hz as f64); }
                }
            }
            back.Unmap(0,None);
            let med=times.map(|mut t|{t.sort_by(f64::total_cmp);(t[2]+t[3])*0.5});
            println!("mask {size:?}: {N} frames byte exact. GPU median us old/new (no vehicle, vehicle): {med:.1?}");
        }
    }
}
