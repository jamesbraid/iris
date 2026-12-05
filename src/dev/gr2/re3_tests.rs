//! RE3 unit tests: drawing semantics on a bare `Re3` (no threads), plus the
//! CPU -> FIFO -> RE3 thread path through the bus.

use super::re3::*;
use super::*;

fn bare_re3() -> Box<Re3> {
    // SAFETY: Re3 is plain data and valid when zeroed.
    unsafe { Box::<Re3>::new_zeroed().assume_init() }
}

/// Draw state a textport-style client sets up: full scissor, all planes, COPY.
fn setup(r: &mut Re3) {
    for (reg, v) in [
        (RE3_LOGIC_OP, ROP_COPY),
        (RE3_COLOR_PLANE_MASK, 0x00ff_ffff),
        (RE3_CLIP_X_LO, (0)),
        (RE3_CLIP_X_HI, (FB_W as u32 - 1)),
        (RE3_CLIP_Y_LO, 0),
        (RE3_CLIP_Y_HI, FB_H as u32 - 1),
    ] {
        r.write_reg(reg, v);
    }
}

fn flat(r: &mut Re3, x: u32, y: u32, n: u32, ci: u32) {
    r.write_reg(RE3_RED_START, ci << 11);
    r.write_reg(RE3_CUR_X, x);
    r.write_reg(RE3_CUR_Y, y);
    r.write_reg(RE3_SPAN_LEN, n);
    r.write_reg(RE3_DRAW_TRIGGER, DRAW_FLAT_5);
}

fn px(r: &Re3, x: usize, y: usize) -> u32 {
    r.vram[y * FB_W + x]
}

#[test]
fn flat_span_draws_numpix_pixels() {
    let mut r = bare_re3();
    setup(&mut r);
    flat(&mut r, 100, 10, 7, 0x42);
    assert_eq!(px(&r, 99, 10), 0);
    for x in 100..107 {
        assert_eq!(px(&r, x, 10), 0x42, "x={x}");
    }
    assert_eq!(px(&r, 107, 10), 0);
}

#[test]
fn scissor_clips_span() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(RE3_CLIP_X_LO, 10);
    r.write_reg(RE3_CLIP_X_HI, 12);
    flat(&mut r, 5, 0, 20, 1);
    let drawn: Vec<usize> = (0..30).filter(|&x| px(&r, x, 0) != 0).collect();
    assert_eq!(drawn, vec![10, 11, 12]);
}

#[test]
fn pattern_masks_span_msb_first() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(RE3_PATTERN_ON, 1);
    r.write_reg(RE3_PATTERN_HI, 0b1010_0000_0000_0001);
    r.write_reg(RE3_PATTERN_LO, 0);
    flat(&mut r, 0, 0, 16, 9);
    let drawn: Vec<usize> = (0..16).filter(|&x| px(&r, x, 0) != 0).collect();
    assert_eq!(drawn, vec![0, 2, 15]);
}

#[test]
fn pixmask_limits_written_bits() {
    let mut r = bare_re3();
    setup(&mut r);
    r.vram[0] = 0x00ab_cdef;
    r.write_reg(RE3_COLOR_PLANE_MASK, 0x0000_00ff);
    flat(&mut r, 0, 0, 1, 0x12);
    assert_eq!(px(&r, 0, 0), 0x00ab_cd12);
}

#[test]
fn aux_planes_untouched_when_auxmask_zero() {
    let mut r = bare_re3();
    setup(&mut r);
    r.vram[0] = 0x5a00_0000;
    flat(&mut r, 0, 0, 1, 0x33);
    assert_eq!(px(&r, 0, 0), 0x5a00_0033);
}

#[test]
fn rop_xor() {
    let mut r = bare_re3();
    setup(&mut r);
    r.vram[0] = 0x0f;
    r.write_reg(RE3_LOGIC_OP, 6);
    flat(&mut r, 0, 0, 1, 0xff);
    assert_eq!(px(&r, 0, 0), 0xf0);
}

#[test]
fn wid_test_rejects_other_windows() {
    let mut r = bare_re3();
    setup(&mut r);
    r.vram[0] = 0x3000_0000; // cid 3
    r.vram[1] = 0x5000_0000; // cid 5
    r.write_reg(RE3_WID_TEST_ON, 1);
    r.write_reg(RE3_FB_OPTIONS, 1); // 4 WID planes
    r.write_reg(RE3_WINDOW_ID, 3);
    flat(&mut r, 0, 0, 2, 0x7);
    assert_eq!(px(&r, 0, 0), 0x3000_0007);
    assert_eq!(px(&r, 1, 0), 0x5000_0000);
}

#[test]
fn shaded_span_steps_colour() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(RE3_CUR_X, 0);
    r.write_reg(RE3_CUR_Y, 0);
    r.write_reg(RE3_X_STEP, 1 << 14);
    r.write_reg(RE3_RED_START, 10 << 11);
    r.write_reg(RE3_RED_STEP, 1 << 11);
    r.write_reg(RE3_SPAN_LEN, 4);
    r.write_reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
    let got: Vec<u32> = (0..4).map(|x| px(&r, x, 0)).collect();
    assert_eq!(got, vec![10, 11, 12, 13]);
}

/// One RGB12 pixel at (1, 0), Bayer threshold 8, over old nibbles 8, 3, 0 (first buffer)
/// and 1, 0xa, 5 (second), colour 0xc3, 0x28, 0x7f, after `set` has written the mode.
fn rgb12_pixel(draw_op: u32, set: impl FnOnce(&mut Re3)) -> u32 {
    let mut r = bare_re3();
    setup(&mut r);
    r.set_pixfmt(PIXFMT_RGB12);
    r.vram[1] = 0x038 | 0x5a1 << 12;
    set(&mut r);
    for (reg, v) in [
        (RE3_RED_START, 0xc3 << 11),
        (RE3_GREEN_START, 0x28 << 11),
        (RE3_BLUE_START, 0x7f << 11),
        (RE3_CUR_X, 1),
        (RE3_CUR_Y, 0),
        (RE3_X_STEP, 1 << 14),
        (RE3_SPAN_LEN, 1),
        (RE3_DRAW_TRIGGER, draw_op),
    ] {
        r.write_reg(reg, v);
    }
    px(&r, 1, 0)
}

/// `rgb12_pixel` with XOR; blend 1 is ZERO/ZERO blending, which gives 0.
fn xor_rgb12_pixel(draw_op: u32, dither: u32, blend: u32) -> u32 {
    rgb12_pixel(draw_op, |r| {
        r.set_blend(blend);
        r.write_reg(RE3_LOGIC_OP, 6);
        r.write_reg(RE3_DITHER_ON, dither);
    })
}

/// XOR runs on the colour and each buffer's old value, then dithers: 0xc3 ^ 0x88 -> 4,
/// 0x28 ^ 0x33 -> 2 (up), 0x7f -> 7; dithering first gives 3, 1, 7. FLAT agrees.
#[test]
fn rop_runs_before_dither_in_rgb12() {
    let want = 0x724 | 0x28c << 12;
    assert_eq!(xor_rgb12_pixel(DRAW_SMOOTH, 1, 0), want);
    assert_eq!(xor_rgb12_pixel(DRAW_FLAT_5, 1, 0), want);
    assert_eq!(xor_rgb12_pixel(DRAW_SMOOTH, 1, 1), want, "XOR wins over the blend");
    let flat_tested = rgb12_pixel(DRAW_FLAT_5, |r| {
        r.set_zctl(1 | 7 << 1);
        r.write_reg(RE3_LOGIC_OP, 6);
        r.write_reg(RE3_DITHER_ON, 1);
    });
    assert_eq!(flat_tested, want, "FLAT with a depth test on agrees");
    assert_eq!(xor_rgb12_pixel(DRAW_SMOOTH, 0, 0), 0x714 | 0x28d << 12);
}

/// One pixel of colour 0xf0 over 0xff with ZERO/ZERO blending on
/// (the blend alone gives 0) and the given logic op.
fn blend_and_rop_pixel(draw_op: u32, op: u32) -> u32 {
    let mut r = bare_re3();
    setup(&mut r);
    r.set_blend(1);
    r.vram[0] = 0xff;
    for (reg, v) in [
        (RE3_LOGIC_OP, op),
        (RE3_RED_START, 0xf0 << 11),
        (RE3_X_STEP, 1 << 14),
        (RE3_SPAN_LEN, 1),
        (RE3_DRAW_TRIGGER, draw_op),
    ] {
        r.write_reg(reg, v);
    }
    px(&r, 0, 0)
}

/// Blend or logic op, not both: XOR alone gives 0x0f, `s | !d` (op 11) 0xfffff0, blend alone 0.
#[test]
fn logic_op_wins_over_blend() {
    for draw_op in [DRAW_SMOOTH, DRAW_FLAT_5] {
        assert_eq!(blend_and_rop_pixel(draw_op, 6), 0x0f);
        assert_eq!(blend_and_rop_pixel(draw_op, 11), 0xff_fff0);
        assert_eq!(blend_and_rop_pixel(draw_op, ROP_COPY), 0);
    }
}

/// A FLAT_5 span of 8 pixels at y = 0 in colour 0xf0, Z 0x80, over old pixels 0x10 and
/// Z/stencil words from `zword`; `set` configures the tests first. Returns both rows.
fn flat_row(zword: impl Fn(usize) -> u32, set: impl FnOnce(&mut Re3)) -> (Vec<u32>, Vec<u32>) {
    let mut r = bare_re3();
    setup(&mut r);
    for x in 0..8 {
        r.vram[x] = 0x10;
        r.zbuf[x] = zword(x);
    }
    set(&mut r);
    for (reg, v) in [(RE3_RED_START, 0xf0 << 11), (RE3_Z_START, 0x80), (RE3_SPAN_LEN, 8), (RE3_DRAW_TRIGGER, DRAW_FLAT_5)] {
        r.write_reg(reg, v);
    }
    (r.vram[..8].to_vec(), r.zbuf[..8].to_vec())
}

const Z_ON: u32 = 1 | 0x00ff_ffff << 8;

/// Old Z 0x100 on the left four pixels, 0x10 on the right four: GL_LESS at Z 0x80
/// passes the left, and writes its Z there only.
#[test]
fn flat_span_is_depth_tested() {
    let (vram, zbuf) = flat_row(|x| if x < 4 { 0x100 } else { 0x10 }, |r| r.set_zctl(Z_ON | 1 << 1));
    assert_eq!(vram, [0xf0, 0xf0, 0xf0, 0xf0, 0x10, 0x10, 0x10, 0x10]);
    assert_eq!(zbuf, [0x80, 0x80, 0x80, 0x80, 0x10, 0x10, 0x10, 0x10]);
    let (vram, zbuf) = flat_row(|_| 0x100, |r| r.set_zctl(1 | 1 << 1));
    assert_eq!((vram[0], zbuf[0]), (0xf0, 0x100), "a zero Z write mask draws and keeps the old Z");
    let (vram, zbuf) = flat_row(|x| x as u32 * 8, |r| r.set_zctl(Z_ON | 7 << 1));
    assert_eq!((vram[7], zbuf[7]), (0xf0, 0x80), "ALWAYS");
}

/// A pixel the window ID test rejects keeps its Z, though the depth test would pass it.
#[test]
fn flat_span_wid_reject_keeps_z() {
    let (vram, zbuf) = flat_row(|_| 0x100, |r| {
        for x in 0..8 {
            r.vram[x] |= if x < 4 { 0x3000_0000 } else { 0x5000_0000 };
        }
        r.set_zctl(Z_ON | 1 << 1);
        for (reg, v) in [(RE3_WID_TEST_ON, 1), (RE3_FB_OPTIONS, 1), (RE3_WINDOW_ID, 3)] {
            r.write_reg(reg, v);
        }
    });
    assert_eq!(vram, [0x3000_00f0, 0x3000_00f0, 0x3000_00f0, 0x3000_00f0, 0x5000_0010, 0x5000_0010, 0x5000_0010, 0x5000_0010]);
    assert_eq!(zbuf, [0x80, 0x80, 0x80, 0x80, 0x100, 0x100, 0x100, 0x100]);
}

/// Z steps once per five pixels of a FLAT_5 span, after the fifth: 0x10 x5, 0x14 x5, 0x18 x2.
#[test]
fn flat_span_z_steps_every_n_pixels() {
    let mut r = bare_re3();
    setup(&mut r);
    r.set_zctl(Z_ON | 7 << 1);
    for (reg, v) in [(RE3_Z_START, 0x10), (RE3_Z_STEP_INT, 4), (RE3_SPAN_LEN, 12), (RE3_DRAW_TRIGGER, DRAW_FLAT_5)] {
        r.write_reg(reg, v);
    }
    assert_eq!(r.zbuf[..12], [0x10, 0x10, 0x10, 0x10, 0x10, 0x14, 0x14, 0x14, 0x14, 0x14, 0x18, 0x18]);
}

/// Stencil alone: EQUAL to 1 passes the odd pixels, which INCR to 2 (zpass); the rest keep 0.
#[test]
fn flat_span_is_stencil_tested() {
    let st = 1 | 2 << 1 | 1 << 4 | 0xf << 12 | 0xf << 20 | 4 << 36;
    let (vram, zbuf) = flat_row(|x| (x as u32 & 1) << 24, |r| r.set_stencil(st));
    assert_eq!(vram, [0x10, 0xf0, 0x10, 0xf0, 0x10, 0xf0, 0x10, 0xf0]);
    assert_eq!(zbuf.iter().map(|z| z >> 24).collect::<Vec<_>>(), [0, 2, 0, 2, 0, 2, 0, 2]);
}

/// SRC_ALPHA / ONE_MINUS_SRC_ALPHA at alpha 0x80: (0xf0 * 128 + 0x10 * 127 + 127) / 255 = 0x80.
#[test]
fn flat_span_blends_with_the_frame_buffer() {
    let (vram, _) = flat_row(|_| 0, |r| {
        r.set_blend(1 | 4 << 1 | 5 << 4);
        r.ctx.a = 0x80 << 11;
    });
    assert!(vram.iter().all(|&p| p == 0x80), "{vram:x?}");
    let (vram, _) = flat_row(|_| 0, |r| r.ctx.a = 0x80 << 11);
    assert!(vram.iter().all(|&p| p == 0xf0), "blend off: the colour as it is");
}

/// RE3_MODE, RE3_Z_FUNC and RE3_STENCIL_MODE once aliased WID_VALUE,
/// HOST_PLANE and 0x26 (reg & 63).
#[test]
fn mode_registers_do_not_alias_the_low_file() {
    let mut r = bare_re3();
    for (reg, v) in [(RE3_WID_VALUE, 3), (RE3_HOST_PLANE, 7), (0x26, 1)] {
        r.write_reg(reg, v);
    }
    r.write_reg(RE3_MODE, 0x20_0000);
    r.write_reg(RE3_Z_FUNC, 0);
    r.write_reg(RE3_STENCIL_MODE, 0);
    assert_eq!((r.ctx.reg[RE3_WID_VALUE], r.ctx.reg[RE3_HOST_PLANE], r.ctx.reg[0x26]), (3, 7, 1));
    r.write_reg(0x62, 0);
    r.write_reg(0x7f, 0);
    assert_eq!((r.ctx.reg[0x22], r.ctx.reg[0x3f]), (0, 0));
}

/// A SMOOTH span of 16 pixels at y = 0, Z 0x80, over a prefilled frame
/// buffer and Z/stencil row. Returns both rows.
fn smooth_row(r: &mut Re3) -> (Vec<u32>, Vec<u32>) {
    for x in 0..16 {
        r.vram[x] = 0x0030_6090 + x as u32 * 0x0001_0101;
        r.zbuf[x] = (x as u32 & 15) << 24 | (0x40 + x as u32 * 8);
    }
    for (reg, v) in [
        (RE3_RED_START, 0xe0 << 11),
        (RE3_GREEN_START, 0x20 << 11),
        (RE3_BLUE_START, 0x90 << 11),
        (RE3_RED_STEP, 0x1f << 11 & 0x00ff_ffff),
        (RE3_Z_START, 0x80),
        (RE3_X_STEP, 1 << 14),
        (RE3_SPAN_LEN, 16),
        (RE3_DRAW_TRIGGER, DRAW_SMOOTH),
    ] {
        r.write_reg(reg, v);
    }
    (r.vram[..16].to_vec(), r.zbuf[..16].to_vec())
}

fn row_with(f: impl Fn(&mut Re3)) -> (Vec<u32>, Vec<u32>) {
    let mut r = bare_re3();
    setup(&mut r);
    f(&mut r);
    smooth_row(&mut r)
}

fn alpha_ramp(r: &mut Re3) {
    r.ctx.a = 0x50 << 11;
    r.ctx.da = 3 << 11;
}

/// A write at the inferred bits draws what the private operation does.
#[test]
fn blend_register_matches_private_op() {
    let private = row_with(|r| {
        alpha_ramp(r);
        r.set_blend(1 | 4 << 1 | 5 << 4);
    });
    let register = row_with(|r| {
        alpha_ramp(r);
        r.write_reg(RE3_MODE, 4 << 4 | 5 << 7 | ROP_COPY);
    });
    assert_eq!(register, private);
    assert_ne!(register, row_with(alpha_ramp), "the blend changes the row");
}

/// The factor codes alone enable blending: bit 21 neither enables it nor is needed.
#[test]
fn mode_register_blends_from_the_factors_not_bit_21() {
    let drawn = |mode: u32| row_with(|r| {
        alpha_ramp(r);
        r.write_reg(RE3_MODE, mode);
    });
    let enabled = |mode: u32| {
        let mut r = bare_re3();
        r.write_reg(RE3_MODE, mode);
        r.ctx.blend & 1
    };
    let mode = |src: u32, dst: u32| src << 4 | dst << 7 | ROP_COPY;
    let plain = row_with(alpha_ramp);
    // (source, destination): the driver's pairs, each with bit 21 clear, then the rest of the codes.
    for (src, dst) in [(4, 5), (4, 1), (2, 0), (5, 0), (0, 1), (1, 1)] {
        assert_ne!(drawn(mode(src, dst)), plain, "({src}, {dst}) blends");
        assert_eq!(enabled(mode(src, dst)), 1, "({src}, {dst}) enables");
        assert_eq!(drawn(mode(src, dst) | 1 << 21), drawn(mode(src, dst)), "({src}, {dst}): bit 21 changes nothing");
    }
    // ONE over ZERO draws the same pixels either way, so read the decoded enable. Codes 6 and 7
    // draw as ONE, so they are the identity too.
    for m in [0x40_2413, mode(1, 0) | 1 << 21, mode(6, 0), mode(7, 0)] {
        assert_eq!(enabled(m), 0, "{m:#x}: identity factors do not blend");
    }
}

#[test]
fn depth_func_register_matches_private_op() {
    let on = 1 | 0x00ff_ffff << 8;
    let private = row_with(|r| r.set_zctl(on | 4 << 1));
    let register = row_with(|r| {
        r.set_zctl(on);
        r.write_reg(RE3_Z_FUNC, 4);
    });
    assert_eq!(register, private);
    assert_ne!(register, row_with(|r| r.set_zctl(on | 7 << 1)), "ALWAYS draws differently");
}

/// Function 5, ops 1, 3 and 4, and a reference, mask and write mask that all differ.
#[test]
fn stencil_registers_match_private_op() {
    let private = 1 | 5 << 1 | 5 << 4 | 0xd << 12 | 0xb << 20 | 1 << 28 | 3 << 32 | 4 << 36;
    let mode = 1 << 23 | 5 << 4 | 5 | 0xd << 7 | 1 << 11 | 3 << 14 | 4 << 17;
    let on = |r: &mut Re3| r.set_zctl(1 | 1 << 1 | 0x00ff_ffff << 8);
    let want = row_with(|r| {
        on(r);
        r.set_stencil(private);
    });
    let got = row_with(|r| {
        on(r);
        r.write_reg(RE3_STENCIL_WMASK, 0xb);
        r.write_reg(RE3_STENCIL_MODE, mode);
    });
    assert_eq!(got, want);
    assert_ne!(got, row_with(on), "the stencil changes the rows");
}

/// The write mask is 4 bits whatever bits 22:20 of the mode word hold.
#[test]
fn stencil_write_mask_is_four_bits() {
    let mut r = bare_re3();
    for field in [0u32, 1, 7] {
        r.write_reg(RE3_STENCIL_MODE, 1 << 23 | field << 20);
        r.write_reg(RE3_STENCIL_WMASK, 0x1f5);
        assert_eq!((r.ctx.stencil >> 20) & 0xff, 0x5, "field {field}");
    }
}

/// RE3_MODE's logic op and dither bits land in the registers the pipeline
/// reads: the cases of `rop_runs_before_dither_in_rgb12` through one write.
#[test]
fn mode_register_sets_logic_op_and_dither() {
    for (dither, want) in [(1, 0x724 | 0x28c << 12), (0, 0x714 | 0x28d << 12)] {
        let got = rgb12_pixel(DRAW_SMOOTH, |r| {
            r.write_reg(RE3_MODE, dither << 19 | 6);
        });
        assert_eq!(got, want, "dither {dither}");
    }
}

/// Blend factor codes above 5 draw as ONE and are logged once.
#[test]
fn blend_factor_codes_above_five_are_logged_once() {
    let mut r = bare_re3();
    r.write_reg(RE3_MODE, 5 << 4 | 5 << 7);
    assert!(!r.blend_code_logged);
    for mode in [6 << 4, 7 << 7] {
        let mut r = bare_re3();
        r.write_reg(RE3_MODE, mode);
        assert!(r.blend_code_logged, "{mode:#x}");
    }
}

#[test]
fn copy_rect_handles_overlap_both_ways() {
    let mut r = bare_re3();
    setup(&mut r);
    for y in 0..8 {
        r.vram[y * FB_W] = y as u32 + 1;
    }
    // Move rows 0..6 up by 2 (overlapping), like a textport scroll.
    r.copy_rect(0, 0, 1, 6, 0, 2);
    let col: Vec<u32> = (0..8).map(|y| px(&r, 0, y)).collect();
    assert_eq!(col, vec![1, 2, 1, 2, 3, 4, 5, 6]);
    // And back down.
    r.copy_rect(0, 2, 1, 6, 0, 0);
    let col: Vec<u32> = (0..8).map(|y| px(&r, 0, y)).collect();
    assert_eq!(col, vec![1, 2, 3, 4, 5, 6, 5, 6]);
}

#[test]
fn zfill_starting_past_the_right_edge_fills_nothing() {
    let mut r = bare_re3();
    // On the last row the empty Z slice used to start past the end of the buffer and panic.
    let y = FB_H as u64 - 1;
    r.zfill(1300 | y << 16 | 1310 << 32 | (y + 1) << 48, 0xffff_ffff_0000_0001);
    assert!(r.zbuf.iter().all(|&z| z == 0));
}

#[test]
fn writebuf_then_readbuf_stream() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(RE3_CUR_X, 4);
    r.write_reg(RE3_CUR_Y, 3);
    r.write_reg(RE3_X_STEP, 1 << 14);
    r.write_reg(RE3_SPAN_LEN, 3);
    r.write_reg(RE3_DRAW_TRIGGER, DRAW_HOST_WRITE);
    for v in [0x11, 0x22, 0x33] {
        r.write_reg(RE3_HOST_DATA, v);
    }
    assert_eq!((px(&r, 4, 3), px(&r, 5, 3), px(&r, 6, 3)), (0x11, 0x22, 0x33));
    assert_eq!(r.ctx.stream, STREAM_IDLE);

    r.write_reg(RE3_CUR_X, 4);
    r.write_reg(RE3_SPAN_LEN, 3);
    r.write_reg(RE3_DRAW_TRIGGER, DRAW_HOST_READ);
    let mut got = vec![];
    for _ in 0..3 {
        got.push(r.ctx.reg[RE3_HOST_DATA]);
        r.read_buffer();
    }
    assert_eq!(got, vec![0x11, 0x22, 0x33]);
    assert_eq!(r.ctx.stream, STREAM_IDLE);
}

// ── Through the bus: CPU register window -> RE3 FIFO -> RE3 thread ─────────

/// A started board, stopped and freed when the test ends. Bind it with
/// `let g = &live_gr2(..);` so helpers taking `&Gr2` coerce.
pub(super) fn live_gr2(variant: Gr2Variant) -> crate::test_board::TestBoard<Gr2> {
    let g = Gr2::new(variant, crate::status::MachineStatus::detached());
    let g = crate::test_board::TestBoard::new(g);
    g.start();
    g
}

/// Store, retrying on bus back-pressure like the CPU does.
pub(super) fn w32(g: &Gr2, off: u32, val: u32) {
    while g.write32(GR2_BASE + off as u64, val) == BUS_BUSY {
        std::hint::spin_loop();
    }
}

pub(super) fn r32(g: &Gr2, off: u32) -> u32 {
    loop {
        let r = g.read32(GR2_BASE + off as u64);
        if r.status != BUS_BUSY {
            return r.data;
        }
    }
}

fn re3_reg(reg: usize) -> u32 {
    if reg < 0x20 { 0x6c200 + reg as u32 * 4 } else { 0x6c280 + (reg as u32 - 0x20) * 4 }
}

#[test]
fn cpu_register_window_draws_and_reads_back() {
    let g = &live_gr2(Gr2Variant::Xz);
    w32(g, re3_reg(RE3_LOGIC_OP), ROP_COPY);
    w32(g, re3_reg(RE3_COLOR_PLANE_MASK), 0xffffff);
    w32(g, re3_reg(RE3_CLIP_X_HI), 1279);
    w32(g, re3_reg(RE3_CLIP_Y_HI), 1023);
    w32(g, re3_reg(RE3_RED_START), 0x5 << 11);
    w32(g, re3_reg(RE3_XY_PACKED), (20 << 12) | (30));
    w32(g, re3_reg(RE3_SPAN_LEN), 2);
    w32(g, re3_reg(RE3_DRAW_TRIGGER), DRAW_FLAT_5);
    g.wait_idle();
    assert_eq!(g.vram()[20 * FB_W + 30], 5);
    assert_eq!(g.vram()[20 * FB_W + 31], 5);

    // HOST_READ streamed through CPU HOST_DATA reads.
    w32(g, re3_reg(RE3_HOST_PLANE), HPLANE_COLOR);
    w32(g, re3_reg(RE3_X_STEP), 1 << 14);
    w32(g, re3_reg(RE3_XY_PACKED), (20 << 12) | (29));
    w32(g, re3_reg(RE3_SPAN_LEN), 3);
    w32(g, re3_reg(RE3_DRAW_TRIGGER), DRAW_HOST_READ);
    let got: Vec<u32> = (0..3).map(|_| r32(g, re3_reg(RE3_HOST_DATA))).collect();
    assert_eq!(got, vec![0, 5, 5]);
}

/// Registers above the CPU window arrive from HQ2 through the FIFO tagged RE3_SRC_HQ.
#[test]
fn queued_mode_registers_reach_the_decoder() {
    let g = &live_gr2(Gr2Variant::Xz);
    let mode = 1 << 23 | 5 << 4 | 5 | 0xd << 7 | 1 << 11 | 3 << 14 | 4 << 17;
    for (reg, val) in [(RE3_STENCIL_WMASK, 0xb), (RE3_STENCIL_MODE, mode), (RE3_Z_FUNC, 4), (RE3_MODE, 4 << 4 | 5 << 7 | 11)] {
        while !g.re3_fifo.try_push(reg as u32 | RE3_SRC_HQ, val as u64) {
            std::hint::spin_loop();
        }
    }
    g.wake_re3();
    g.wait_idle();
    // SAFETY: the board is idle, so the RE3 thread is not writing.
    let ctx = unsafe { &(*g.re3.get()).ctx };
    let stencil = 1 | 5 << 1 | 5 << 4 | 0xd << 12 | 0xb << 20 | 1 << 28 | 3 << 32 | 4 << 36;
    assert_eq!((ctx.stencil, (ctx.zctl >> 1) & 7, ctx.blend), (stencil, 4, 1 | 4 << 1 | 5 << 4));
    assert_eq!(ctx.reg[RE3_LOGIC_OP], 11);
}
