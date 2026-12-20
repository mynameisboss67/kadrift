use super::{compact_desc, compact_overlay, texture, transition, OVER_REST};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
use windows::core::Interface;

fn desc(format: DXGI_FORMAT) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width:3840, Height:2160, DepthOrArraySize:1,
        MipLevels:1, Format:format, SampleDesc: DXGI_SAMPLE_DESC{Count:1, Quality:0},
        Flags:D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
    }
}

#[test]
fn compact_sdr_rejects_mismatched_formats_arrays_and_msaa() {
    let f=DXGI_FORMAT_R8G8B8A8_UNORM;
    let d=desc(f);
    let out=compact_desc(d,f).unwrap();
    assert_eq!((out.Width,out.Height), (1920,1080));
    assert!(compact_desc(desc(DXGI_FORMAT_R8G8B8A8_TYPELESS), f).is_some());
    for x in [desc(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),desc(DXGI_FORMAT_R16G16B16A16_FLOAT),
        desc(DXGI_FORMAT_B8G8R8A8_UNORM), D3D12_RESOURCE_DESC{DepthOrArraySize:2,..d},
        D3D12_RESOURCE_DESC{MipLevels:2,..d},D3D12_RESOURCE_DESC{Height:1080,..d},
        D3D12_RESOURCE_DESC{SampleDesc:DXGI_SAMPLE_DESC{Count:2,Quality:0},..d},
        D3D12_RESOURCE_DESC{Flags:D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,..d}] {
        assert!(compact_desc(x,f).is_none());
    }
}

fn resource(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let mut out = None;
    // SAFETY: heap and resource descriptions are valid and out holds the returned COM pointer.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            desc,
            state,
            None,
            &mut out,
        )
    }
    .expect("resource");
    out.expect("created resource")
}

pub(crate) fn buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    size: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    resource(device, heap_type, &desc, state)
}

pub(crate) fn copy_location(
    resource: &ID3D12Resource,
    footprint: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
) -> D3D12_TEXTURE_COPY_LOCATION {
    let (kind, location) = match footprint {
        Some(footprint) => (
            D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        ),
        None => (
            D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        ),
    };
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the union borrows this live COM resource through command recording.
        pResource: unsafe { std::mem::transmute_copy(resource) },
        Type: kind,
        Anonymous: location,
    }
}


#[test]
#[ignore="requires a D3D12 device"]
fn compact_overlay_matches_direct_1080_composite_on_hardware() {
    use windows::Win32::Foundation::{RECT,CloseHandle,WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    let host=crate::host::host().expect("D3D12 host");
    let device=&host.device;
    // Every object stays alive until the direct queue has reached its fence.
    unsafe {
        let q:ID3D12CommandQueue=device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC{
            Type:D3D12_COMMAND_LIST_TYPE_DIRECT,..Default::default()}).unwrap();
        for f in [DXGI_FORMAT_R8G8B8A8_UNORM,DXGI_FORMAT_B8G8R8A8_UNORM] {
            crate::host::invalidate_target_views();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,&alloc,None).unwrap();
            let orig=desc(f);
            let half=compact_desc(orig,f).unwrap();
            let rt=D3D12_RESOURCE_STATE_RENDER_TARGET;
            let source=texture(&orig,rt).unwrap();
            let packed=texture(&half,OVER_REST).unwrap();
            let outputs=[texture(&half,rt).unwrap(),texture(&half,rt).unwrap()];
            let rtv=host.rtv(0,Some(&source),None);
            list.ClearRenderTargetView(rtv,&[0.,0.,0.,0.],None);
            // Fractional alpha, transparent additive colour, odd-pixel edges.
            for (i,color) in [[0.35,0.07,0.12,0.5],[1.,0.3,0.,1.],[0.2,0.0,0.1,0.]].iter().enumerate() {
                let x = 56 + 851*i as i32;
                list.ClearRenderTargetView(rtv,color,Some(&[RECT{left:x,top:17,right:x+737,bottom:1753}]));
            }
            list.ResourceBarrier(&[transition(&source,rt,OVER_REST)]);
            assert!(crate::planes::supports_overlay_copy(host,f));
            assert!(compact_overlay(host,&list,&packed,&source,f));
            let mut fp=D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes=0;
            device.GetCopyableFootprints(&half,0,1,0,Some(&mut fp),None,None,Some(&mut bytes));
            let back=buffer(device,D3D12_HEAP_TYPE_READBACK,2*bytes,D3D12_RESOURCE_FLAG_NONE,D3D12_RESOURCE_STATE_COPY_DEST);
            let mut snapshots=Vec::new();
            for (i,output) in outputs.iter().enumerate() {
                list.ClearRenderTargetView(host.rtv(0,Some(output),None),&[0.1,0.15,0.2,1.],None);
                let plane=if i==0 { &source } else { &packed };
                assert!(crate::planes::record_native(host,&list,output,[1920,1080],f,plane,f,true,true));
                list.OMSetRenderTargets(0,None,false,None);
                snapshots.push(crate::visual::record(device,&list,output,rt,"check").expect("readback"));
                list.ResourceBarrier(&[transition(output,rt,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                fp.Offset=i as u64*bytes;
                list.CopyTextureRegion(&copy_location(&back,Some(fp)),0,0,0,&copy_location(output,None),None);
            }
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
            let (a,b)=std::slice::from_raw_parts(ptr.cast::<u8>(),2*bytes as usize).split_at(bytes as usize);
            snapshots[0].check(a);
            snapshots[1].check(b);
            assert!(a.chunks_exact(4).any(|p| p[0]>230 || p[2]>230));
            let diff=a.iter().zip(b).map(|(x,y)|x.abs_diff(*y)).max().unwrap();
            let changed=a.iter().zip(b).filter(|(x,y)|x!=y).count();
            back.Unmap(0,None);
            println!("overlay DXGI {}: max_delta={} changed_channels={}/{}",f.0,diff,changed,bytes);
            assert!(diff <= 2);
        }
    }
}

#[test]
#[ignore="requires a D3D12 device"]
fn scene_and_ui_on_hardware() {
    use windows::Win32::Foundation::{RECT,CloseHandle,WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    let host=crate::host::host().expect("D3D12 host");
    let device=&host.device;
    // Every object stays alive until the direct queue has reached its fence.
    unsafe {
        let q:ID3D12CommandQueue=device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC{
            Type:D3D12_COMMAND_LIST_TYPE_DIRECT,..Default::default()}).unwrap();
        for f in [DXGI_FORMAT_R8G8B8A8_UNORM,DXGI_FORMAT_B8G8R8A8_UNORM] {
            crate::host::invalidate_target_views();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,&alloc,None).unwrap();
            let orig=desc(f);
            let half=compact_desc(orig,f).unwrap();
            let rt=D3D12_RESOURCE_STATE_RENDER_TARGET;
            let scene=texture(&half,rt).unwrap();
            let mate=texture(&half,rt).unwrap();
            let mr=host.rtv(0,Some(&mate),None);
            let hud=texture(&half,rt).unwrap();
            let result=texture(&half,rt).unwrap();
            let sr=host.rtv(0,Some(&scene),None);
            let hr=host.rtv(0,Some(&hud),None);
            let color=|k:u8| [k as f32/255.,k as f32/255.,k as f32/255.,1.];
            list.ClearRenderTargetView(mr,&color(95),None);
            list.ClearRenderTargetView(mr,&color(225),Some(&[RECT{left:242,top:234,right:243,bottom:235}]));
            list.ClearRenderTargetView(sr,&color(95),None);
            // One isolated pulse in a textured cross; static spatial-only
            // reference, a matched mate and an occlusion with no agreement.
            for x in [220,231,242] {
                list.ClearRenderTargetView(sr,&color(131),Some(&[RECT{left:x,top:234,right:x+1,bottom:235}]));
                list.ClearRenderTargetView(sr,&color(115),Some(&[RECT{left:x-1,top:234,right:x,bottom:235},RECT{left:x+1,top:234,right:x+2,bottom:235}]));
            }
            list.ClearRenderTargetView(mr,&color(131),Some(&[RECT{left:220,top:234,right:221,bottom:235}]));
            list.ResourceBarrier(&[transition(&mate,rt,super::PICTURE_REST)]);
            list.ClearRenderTargetView(sr,&color(195),Some(&[RECT{left:960,top:0,right:1920,bottom:1080}]));
            list.ClearRenderTargetView(sr,&color(60),Some(&[RECT{left:412,top:0,right:413,bottom:1080}]));
            let cells:Vec<_>=(0..32).flat_map(|y|(0..32).filter(move |x|(x+y)%2==0)
                .map(move |x|RECT{left:x+64,right:x+65,top:y+64,bottom:y+65})).collect();
            for batch in cells.chunks(16) {
                list.ClearRenderTargetView(sr,&color(121),Some(batch));
            }
            list.ClearRenderTargetView(hr,&[0.;4],None);
            list.ClearRenderTargetView(hr,&color(224),Some(&[RECT{left:80,top:80,right:81,bottom:81}]));
            list.ClearRenderTargetView(hr,&[0.25,0.25,0.25,0.],Some(&[RECT{left:128,top:80,right:129,bottom:81}]));
            list.ResourceBarrier(&[transition(&scene,rt,super::PICTURE_REST),transition(&hud,rt,OVER_REST)]);
            let mut fp=D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes=0;
            device.GetCopyableFootprints(&half,0,1,0,Some(&mut fp),None,None,Some(&mut bytes));
            const COUNT:u32=40;
            let mut heap=None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC{Type:D3D12_QUERY_HEAP_TYPE_TIMESTAMP,Count:COUNT*2,NodeMask:0},&mut heap).unwrap();
            let heap:ID3D12QueryHeap=heap.unwrap();
            let back=buffer(device,D3D12_HEAP_TYPE_READBACK,bytes+u64::from(COUNT)*16,D3D12_RESOURCE_FLAG_NONE,D3D12_RESOURCE_STATE_COPY_DEST);
            assert!(!crate::planes::record_pair(host,&list,&result,f,&scene,&hud,DXGI_FORMAT_R16G16_FLOAT,None));
            for i in 0..COUNT {
                list.EndQuery(&heap,D3D12_QUERY_TYPE_TIMESTAMP,i*2);
                if i%2==0 {
                    list.ResourceBarrier(&[transition(&result,rt,D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(&result,&scene);
                    list.ResourceBarrier(&[transition(&result,D3D12_RESOURCE_STATE_COPY_DEST,rt)]);
                    assert!(crate::planes::record_native(host,&list,&result,[1920,1080],f,&hud,f,true,true));
                }else{
                    assert!(crate::planes::record_pair(host,&list,&result,f,&scene,&hud,f,Some(&mate)));
                }
                list.OMSetRenderTargets(0,None,false,None);
                list.EndQuery(&heap,D3D12_QUERY_TYPE_TIMESTAMP,i*2+1);
            }
            list.ResolveQueryData(&heap,D3D12_QUERY_TYPE_TIMESTAMP,0,COUNT*2,&back,bytes);
            list.ResourceBarrier(&[transition(&result,rt,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyTextureRegion(&copy_location(&back,Some(fp)),0,0,0,&copy_location(&result,None),None);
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
            let data=std::slice::from_raw_parts(ptr.cast::<u8>(),bytes as usize);
            let at=|x:usize,y:usize| data[(y*fp.Footprint.RowPitch as usize)+4*x];
            assert_eq!(at(80,80),224);
            assert!((158..=159).contains(&at(128,80)));
            assert_eq!([at(959,12),at(960,12),at(412,12),at(32,32)],[95,195,60,95]);
            let delta=at(68,68).abs_diff(at(68,69));
            assert!(delta<=5, "grain contrast {delta}");
            assert!(at(231,234) + 5 <= at(220,234));
            assert_eq!(at(220,234),at(242,234));
            println!("pulse (static / valid pair / occluded) = {} / {} / {}",at(220,234),at(231,234),at(242,234));
            let ts=std::slice::from_raw_parts(ptr.cast::<u8>().add(bytes as usize).cast::<u64>(),2*COUNT as usize);
            let hz=q.GetTimestampFrequency().unwrap();
            let mut ms:[Vec<f64>;2]=Default::default();
            for i in 8..COUNT as usize {
                ms[i%2].push((ts[2*i+1]-ts[2*i]) as f64*1e6/hz as f64);
            }
            let med=ms.map(|mut t|{t.sort_by(f64::total_cmp);(t[7]+t[8])*0.5});
            back.Unmap(0,None);
            println!("DXGI {}: grain 26 -> {delta}, borders, line and HUD exact. GPU median us old/new={med:.1?}",f.0);
        }
    }
}
