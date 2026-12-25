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
        (REG_FUNC, ROP_COPY),
        (REG_PIXMASK, 0x00ff_ffff),
        (REG_XMIN, (0)),
        (REG_XMAX, (FB_W as u32 - 1)),
        (REG_YMIN, 0),
        (REG_YMAX, FB_H as u32 - 1),
    ] {
        r.write_reg(reg, v);
    }
}

fn flat(r: &mut Re3, x: u32, y: u32, n: u32, ci: u32) {
    r.write_reg(REG_R, ci << 11);
    r.write_reg(REG_X, x);
    r.write_reg(REG_Y, y);
    r.write_reg(REG_NUMPIX, n);
    r.write_reg(REG_IR, IR_FLAT);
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
    r.write_reg(REG_XMIN, 10);
    r.write_reg(REG_XMAX, 12);
    flat(&mut r, 5, 0, 20, 1);
    let drawn: Vec<usize> = (0..30).filter(|&x| px(&r, x, 0) != 0).collect();
    assert_eq!(drawn, vec![10, 11, 12]);
}

#[test]
fn pattern_masks_span_msb_first() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(REG_ENABPAT, 1);
    r.write_reg(REG_PATH, 0b1010_0000_0000_0001);
    r.write_reg(REG_PATL, 0);
    flat(&mut r, 0, 0, 16, 9);
    let drawn: Vec<usize> = (0..16).filter(|&x| px(&r, x, 0) != 0).collect();
    assert_eq!(drawn, vec![0, 2, 15]);
}

#[test]
fn pixmask_limits_written_bits() {
    let mut r = bare_re3();
    setup(&mut r);
    r.vram[0] = 0x00ab_cdef;
    r.write_reg(REG_PIXMASK, 0x0000_00ff);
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
    r.write_reg(REG_FUNC, 6);
    flat(&mut r, 0, 0, 1, 0xff);
    assert_eq!(px(&r, 0, 0), 0xf0);
}

#[test]
fn wid_test_rejects_other_windows() {
    let mut r = bare_re3();
    setup(&mut r);
    r.vram[0] = 0x3000_0000; // cid 3
    r.vram[1] = 0x5000_0000; // cid 5
    r.write_reg(REG_ENABWID, 1);
    r.write_reg(REG_FBOPTION, 1); // 4 WID planes
    r.write_reg(REG_CURWID, 3);
    flat(&mut r, 0, 0, 2, 0x7);
    assert_eq!(px(&r, 0, 0), 0x3000_0007);
    assert_eq!(px(&r, 1, 0), 0x5000_0000);
}

#[test]
fn shaded_span_steps_colour() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(REG_X, 0);
    r.write_reg(REG_Y, 0);
    r.write_reg(REG_DX, 1 << 14);
    r.write_reg(REG_R, 10 << 11);
    r.write_reg(REG_DR, 1 << 11);
    r.write_reg(REG_NUMPIX, 4);
    r.write_reg(REG_IR, IR_SHADED);
    let got: Vec<u32> = (0..4).map(|x| px(&r, x, 0)).collect();
    assert_eq!(got, vec![10, 11, 12, 13]);
}

/// One shaded pixel of 0xf0 over 0xff with ZERO/ZERO blending (alone it gives 0) and a logic op.
#[test]
fn logic_op_replaces_blending() {
    let pixel = |op: u32| {
        let mut r = bare_re3();
        setup(&mut r);
        r.set_blend(1);
        r.vram[0] = 0xff;
        for (reg, v) in [(REG_FUNC, op), (REG_R, 0xf0 << 11), (REG_DX, 1 << 14), (REG_NUMPIX, 1), (REG_IR, IR_SHADED)] {
            r.write_reg(reg, v);
        }
        px(&r, 0, 0)
    };
    assert_eq!(pixel(6), 0x0f, "XOR, not XOR of the blend");
    assert_eq!(pixel(ROP_COPY), 0);
}

/// 8 FLAT pixels (colour 0xf0, Z 0x80) over 0x10; returns colours and Z/stencil words.
fn flat_row(zword: impl Fn(usize) -> u32, set: impl FnOnce(&mut Re3)) -> (Vec<u32>, Vec<u32>) {
    let mut r = bare_re3();
    setup(&mut r);
    for x in 0..8 {
        r.vram[x] = 0x10;
        r.zbuf[x] = zword(x);
    }
    set(&mut r);
    for (reg, v) in [(REG_R, 0xf0 << 11), (REG_Z, 0x80), (REG_NUMPIX, 8), (REG_IR, IR_FLAT)] {
        r.write_reg(reg, v);
    }
    (r.vram[..8].to_vec(), r.zbuf[..8].to_vec())
}

const Z_ON: u32 = 1 | 0x00ff_ffff << 8;

#[test]
fn flat_span_is_depth_tested() {
    let (vram, zbuf) = flat_row(|x| if x < 4 { 0x100 } else { 0x10 }, |r| r.set_zctl(Z_ON | 1 << 1));
    assert_eq!(vram, [0xf0, 0xf0, 0xf0, 0xf0, 0x10, 0x10, 0x10, 0x10]);
    assert_eq!(zbuf, [0x80, 0x80, 0x80, 0x80, 0x10, 0x10, 0x10, 0x10]);
}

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
fn writebuf_then_readbuf_stream() {
    let mut r = bare_re3();
    setup(&mut r);
    r.write_reg(REG_X, 4);
    r.write_reg(REG_Y, 3);
    r.write_reg(REG_DX, 1 << 14);
    r.write_reg(REG_NUMPIX, 3);
    r.write_reg(REG_IR, IR_WRITEBUF);
    for v in [0x11, 0x22, 0x33] {
        r.write_reg(REG_RWDATA, v);
    }
    assert_eq!((px(&r, 4, 3), px(&r, 5, 3), px(&r, 6, 3)), (0x11, 0x22, 0x33));
    assert_eq!(r.ctx.stream, STREAM_IDLE);

    r.write_reg(REG_X, 4);
    r.write_reg(REG_NUMPIX, 3);
    r.write_reg(REG_IR, IR_READBUF);
    let mut got = vec![];
    for _ in 0..3 {
        got.push(r.ctx.reg[REG_RWDATA]);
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

/// A FIFO store of a colour, as GL sends them.
const HQ_STORE: u32 = 0x40000 + 4 * hq2::PUC_COLOR;

/// Sleep as the HQ2 thread would, with `event` arriving after its last look at the FIFO.
fn sleep_through(g: &Gr2, flag: &AtomicBool, event: impl FnOnce()) -> Duration {
    *g.hq_thread.lock() = Some(thread::current());
    let t = Instant::now();
    Gr2::sleep(flag, Duration::from_secs(20), || {
        event();
        false
    });
    t.elapsed()
}

#[test]
fn a_store_as_the_hq2_falls_asleep_wakes_it() {
    let g = &Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    assert!(sleep_through(g, &g.hq_asleep, || w32(g, HQ_STORE, 1)) < Duration::from_secs(10));
}

/// Whoever may be waiting for the HQ2 ends its doze.
#[test]
fn a_waiter_ends_the_hq2_doze() {
    let g = &Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    let soon = Duration::from_secs(10);
    for off in [0, 0x6a040, 0x6a068, 0x6b000, re3_reg(REG_RWDATA)] {
        let t = sleep_through(g, &g.hq_dozing, || _ = g.read32(GR2_BASE + off as u64));
        assert!(t < soon, "read of {off:#x}");
    }
    // Stop and snapshots.
    thread::scope(|s| {
        let t = sleep_through(g, &g.hq_dozing, || {
            g.hq_busy.store(true, Ordering::Release);
            s.spawn(|| g.wait_idle());
        });
        g.hq_busy.store(false, Ordering::Release);
        assert!(t < soon, "wait_idle");
    });
}

/// Stores at every stage of the thread's way to sleep, with nobody asking for them.
#[test]
fn stores_do_not_wait_for_the_backstop() {
    let g = &live_gr2(Gr2Variant::Xz);
    let late = (0..200u64).filter(|i| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_micros(i * 5) {}
        w32(g, HQ_STORE, 1);
        let t = Instant::now();
        while !g.idle() {
            std::hint::spin_loop();
        }
        t.elapsed() > ENGINE_SLEEP / 2
    }).count();
    // A few, since a busy host may hold the thread up.
    assert!(late < 20, "{late} of 200 stores waited");
}

#[test]
fn dropping_a_started_board_ends_its_engine_threads() {
    let g = Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    let alive = g.engines_alive.clone();
    g.start();
    while Arc::strong_count(&alive) < 4 {
        std::thread::yield_now();
    }
    // Or the refresh thread may be holding the board mid-step.
    g.head.stop();
    drop(g);
    assert_eq!(Arc::strong_count(&alive), 1);
}

#[test]
fn cpu_register_window_draws_and_reads_back() {
    let g = &live_gr2(Gr2Variant::Xz);
    w32(g, re3_reg(REG_FUNC), ROP_COPY);
    w32(g, re3_reg(REG_PIXMASK), 0xffffff);
    w32(g, re3_reg(REG_XMAX), 1279);
    w32(g, re3_reg(REG_YMAX), 1023);
    w32(g, re3_reg(REG_R), 0x5 << 11);
    w32(g, re3_reg(REG_YX), (20 << 12) | (30));
    w32(g, re3_reg(REG_NUMPIX), 2);
    w32(g, re3_reg(REG_IR), IR_FLAT);
    g.wait_idle();
    assert_eq!(g.vram()[20 * FB_W + 30], 5);
    assert_eq!(g.vram()[20 * FB_W + 31], 5);

    // READBUF streamed through CPU RWDATA reads.
    w32(g, re3_reg(REG_RWMODE), RWMODE_FB);
    w32(g, re3_reg(REG_DX), 1 << 14);
    w32(g, re3_reg(REG_YX), (20 << 12) | (29));
    w32(g, re3_reg(REG_NUMPIX), 3);
    w32(g, re3_reg(REG_IR), IR_READBUF);
    let got: Vec<u32> = (0..3).map(|_| r32(g, re3_reg(REG_RWDATA))).collect();
    assert_eq!(got, vec![0, 5, 5]);
}
