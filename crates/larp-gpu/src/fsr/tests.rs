use super::*;

// No device or SDK. The fake dispatch only observes the host description.
fn upscaler() -> Upscaler {
    Upscaler {
        handle: std::ptr::null_mut(),
        reset_pending: false,
        render_epoch: Some(0),
    }
}

fn frame(reset: bool) -> DispatchUpscale {
    DispatchUpscale {
        header: Header::new(ffx::DISPATCH_UPSCALE),
        command_list: std::ptr::null_mut(),
        resources: [ffx::Resource::NONE; 7],
        jitter: [-0.25, 1.0 / 6.0],
        vectors_scale: [1200.0, -672.0],
        render: [1200, 672],
        upscale: [1920, 1080],
        sharpen: 1,
        sharpness: 0.6,
        frame_ms: 44.0,
        pre_exposure: 1.0,
        reset: u8::from(reset),
        planes: [10000.0, 0.1],
        fov: 1.0,
        meters: 1.0,
        flags: 0,
    }
}

fn attempt(ctx: &mut Upscaler, cut: bool, result: u32) -> bool {
    attempt_at(ctx, cut, result, 0)
}

fn attempt_at(ctx: &mut Upscaler, cut: bool, result: u32, render_epoch: u64) -> bool {
    let mut d = frame(cut);
    let mut received = None;
    let code = ctx.record(&mut d, render_epoch, |_, desc| {
        received = Some(desc.reset);
        result
    });
    assert_eq!(code, result);
    assert_eq!(received, Some(d.reset));
    d.reset != 0
}

#[test]
fn graphics_rollback_restarts_history_once_even_when_the_sdk_retries() {
    let mut ctx = upscaler();
    assert!(attempt_at(&mut ctx, false, ffx::ERROR, 1));
    assert!(attempt_at(&mut ctx, false, ffx::OK, 1));
    assert!(!attempt_at(&mut ctx, false, ffx::OK, 1));
    assert!(attempt_at(&mut ctx, false, ffx::OK, 2));
    assert!(!attempt_at(&mut ctx, false, ffx::OK, 2));
}

#[test]
fn skipped_renders_break_only_their_own_history_until_success() {
    let mut a = upscaler();
    let mut b = upscaler();
    assert!(!attempt(&mut a, false, ffx::OK));
    a.skip();
    a.skip();
    assert!(!attempt(&mut b, false, ffx::OK));
    assert!(attempt(&mut a, false, ffx::ERROR));
    assert!(attempt(&mut a, false, ffx::OK));
    assert!(!attempt(&mut a, false, ffx::OK));
}

#[test]
fn failed_dispatch_while_moving_or_cutting_does_not_consume_the_reset() {
    for cut in [false, true] {
        let mut ctx = upscaler();
        assert_eq!(attempt(&mut ctx, cut, ffx::PARAMETER), cut);
        assert!(attempt(&mut ctx, false, ffx::OK));
        assert!(!attempt(&mut ctx, false, ffx::OK));
        assert!(attempt(&mut ctx, true, ffx::OK));
        assert!(!attempt(&mut ctx, false, ffx::OK));
    }
}

#[test]
fn recovered_frame_keeps_current_jitter_and_signed_motion_for_fsr_and_fg() {
    let mut ctx = upscaler();
    ctx.skip();
    let named: [This; 7] = std::array::from_fn(|i| std::ptr::without_provenance(i + 1));
    let mut d = frame(false);
    ctx.record(&mut d, 0, |_, desc| {
        assert_eq!(desc.reset, 1);
        assert_eq!(desc.jitter, [-0.25, 1.0 / 6.0]);
        assert_eq!(desc.vectors_scale, [1200.0, -672.0]);
        ffx::OK
    });
    let fg = d.fg_inputs(&named, 0x29);
    assert_eq!((fg.depth, fg.vectors), (named[1], named[2]));
    assert_eq!(fg.render, [1200, 672]);
    assert_eq!(fg.upscale, [1920, 1080]);
    assert_eq!(fg.jitter, d.jitter);
    assert_eq!(fg.vectors_scale, d.vectors_scale);
    assert!(fg.reset && fg.depth_inverted);
    assert!(!fg.vectors_jittered && !fg.vectors_at_output);
}

fn binding(id: usize, state: u32) -> ffx::Resource {
    ffx::Resource {
        resource: std::ptr::without_provenance_mut(id),
        state,
        ..ffx::Resource::NONE
    }
}

#[test]
fn shared_mask_has_one_barrier_pair_and_two_readable_bindings() {
    let mut slots = [ffx::Resource::NONE; 7];
    slots[4] = binding(1, ffx::STATE_UNORDERED_ACCESS);
    slots[5] = slots[4];
    slots[OUTPUT] = binding(2, ffx::STATE_UNORDERED_ACCESS);
    let (states, moved) = dispatch_states(&slots);
    assert_eq!(moved.as_slice(), &[(4, 0x08, 0x40)]);
    assert_eq!(states[4..6], [ffx::STATE_COMPUTE_READ; 2]);
    assert_eq!(states[OUTPUT], ffx::STATE_UNORDERED_ACCESS);
    slots[5] = binding(3, ffx::STATE_UNORDERED_ACCESS);
    let (_, moved) = dispatch_states(&slots);
    assert_eq!(moved.as_slice(), &[(4, 0x08, 0x40), (5, 0x08, 0x40)]);
}

#[test]
fn depth_and_motion_move_to_read_while_absent_masks_and_combined_reads_stay_put() {
    let mut slots = [ffx::Resource::NONE; 7];
    slots[0] = binding(1, ffx::STATE_PIXEL_COMPUTE_READ);
    slots[1] = binding(2, 1 << 9); // depth attachment
    slots[2] = binding(3, ffx::STATE_UNORDERED_ACCESS);
    slots[OUTPUT] = binding(4, ffx::STATE_COMPUTE_READ);
    let (states, moved) = dispatch_states(&slots);
    assert_eq!(
        moved.as_slice(),
        &[(1, 0x10, 0x40), (2, 0x08, 0x40), (6, 0x40, 0x08)]
    );
    assert_eq!(states[0], ffx::STATE_PIXEL_COMPUTE_READ);
    assert_eq!(states[1..3], [ffx::STATE_COMPUTE_READ; 2]);
    assert_eq!(states[3..6], [0; 3]);
    assert_eq!(states[OUTPUT], ffx::STATE_UNORDERED_ACCESS);
}
