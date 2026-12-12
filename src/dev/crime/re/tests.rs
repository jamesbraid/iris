//! The engine's tests that need iris: GBE scan-out, the annotated trace and the snapshot.
//! The rest are in `sgi-crime-re`.

use super::*;
use crate::dev::crime::gbe::gbe_reg::*;
use crate::dev::crime::gbe::*;
use sgi_crime_re::re_reg::*;

/// An engine on its own thread, for tests: `write32`/`write64` retry
/// while the interface buffer is full and then wait for the engine, so
/// a test sees each write carried out; `put32`/`put64` only retry.
struct TestRe(Arc<CrimeRe>);

impl TestRe {
    /// RE_THREADS and RE_BIN set the threads and bin size (`set_threads`).
    fn new(ram: Arc<O2Memory>) -> Self {
        // Unit tests stay on the interpreter unless asked.
        if std::env::var_os("IRIS_CRM_JIT").is_none() {
            sgi_crime_re::jit_set_mode(sgi_crime_re::MODE_OFF);
        }
        let re = Arc::new(CrimeRe::new(ram, Arc::default()));
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u32>().ok());
        re.set_threads(env("RE_THREADS").unwrap_or(3) as usize, env("RE_BIN").unwrap_or(32));
        re.start();
        TestRe(re)
    }
    fn put32(&self, addr: u32, val: u32) {
        while self.0.write32(addr as u64, val) == BUS_BUSY {
            std::hint::spin_loop();
        }
    }
    fn put64(&self, addr: u32, val: u64) {
        while self.0.write64(addr as u64, val) == BUS_BUSY {
            std::hint::spin_loop();
        }
    }
    fn write32(&self, addr: u32, val: u32) {
        self.put32(addr, val);
        self.0.wait_idle();
    }
    fn write64(&self, addr: u32, val: u64) {
        self.put64(addr, val);
        self.0.wait_idle();
    }
    fn reg32(&self, addr: u32) -> u32 {
        loop {
            let r = self.0.read32(addr as u64);
            if r.is_ok() {
                return r.data;
            }
            std::hint::spin_loop();
        }
    }
}

/// The engine's thread holds the engine: stop it, and the workers.
impl Drop for TestRe {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl std::ops::Deref for TestRe {
    type Target = CrimeRe;
    fn deref(&self) -> &CrimeRe {
        &self.0
    }
}

fn gbe() -> Gbe {
    let t = Arc::new(std::sync::atomic::AtomicU64::new(0));
    Gbe::new(Arc::new(move || t.load(std::sync::atomic::Ordering::Relaxed)))
}

#[test]
fn re_save_load_round_trip() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let src = TestRe::new(ram.clone());
    src.write32(0x1500_0000 + FG, 0x1234_5678);
    src.write32(0x1500_0000 + BG, 0x9abc_def0);
    src.write64(0x1500_0000 + TLB_A, 0x0123_4567_89ab_cdef);
    let v1 = src.save_state();

    let dst = CrimeRe::new(ram, Arc::default());
    dst.load_state(&v1).expect("load_state");
    assert_eq!(v1, dst.save_state(), "CrimeRe save_state mismatch after load_state round-trip");
}

#[test]
fn the_polls_the_prom_and_the_bsds_run_terminate() {
    let g = gbe();
    assert_eq!(g.read32(GBE_CTRLSTAT_ADDR as u64).data & 0xf, 1, "chip id 1");
    assert_ne!(g.read32(GBE_CTRLSTAT_ADDR as u64).data & (1 << 12), 0, "board revision strap");
    assert_eq!(g.read32((0x1600_0000 + CM_FIFO) as u64).data, 0);
    g.write32((0x1600_0000 + FRM_CONTROL_SHADOW) as u64, 0x00d6_0001);
    assert_eq!(g.read32((0x1600_0000 + FRM_CONTROL) as u64).data, 0x00d6_0001, "live follows shadow exactly");
    g.write32((0x1600_0000 + DOTCLOCK) as u64, 0x0010_020f);
    assert_ne!(g.read32((0x1600_0000 + DOTCLOCK) as u64).data & DOTCLOCK_RUN, 0);
    assert_eq!(g.read32((0x1600_0000 + VT_XY) as u64).data, VT_FREEZE, "frozen at reset");
    g.write32((0x1600_0000 + VT_XYMAX) as u64, 0x0042_9690);
    g.write32((0x1600_0000 + VT_XY) as u64, 0);
    // The PROM's wait for blanking: x in 1280..=1480 or y in 1024..=1044.
    let mut seen = false;
    for _ in 0..100_000 {
        let xy = g.read32((0x1600_0000 + VT_XY) as u64).data;
        let (x, y) = (xy & 0xfff, (xy >> 12) & 0xfff);
        if (1280..=1480).contains(&x) || (1024..=1044).contains(&y) {
            seen = true;
            break;
        }
    }
    assert!(seen, "the beam reaches blanking with guest time standing still");
}

const GBE_CTRLSTAT_ADDR: u32 = 0x1600_0000;

#[test]
fn trace_decodes_a_primitive_with_the_registers_it_runs_with() {
    let mut r = vec![0u32; 0x6000 / 4];
    let set = |r: &mut Vec<u32>, off: u32, v: u32| r[(off / 4) as usize] = v;
    set(&mut r, DRAWMODE, 0x0041_0578);
    set(&mut r, BUFMODE_DST, 0x226);
    set(&mut r, PRIMITIVE, 0x0203_0000);
    set(&mut r, SHADE_R, 0x0005_1ffa);
    set(&mut r, TRI_V0, 0x4804_1620);
    let t = crate::dev::o2gfx_trace::decode_prim(&r);
    assert!(t.starts_with("TRI edge 3 (4184.500, "), "{t}");
    assert!(t.contains("[GL SHADE BLEND DITHER LANES=f]"), "{t}");
    assert!(t.contains("dst [tlbA 4B RGBA 16 doublepix lo]"), "{t}");
    assert!(t.contains("shade 81.999"), "{t}");
}
/// IRIX's mode set writes the overlay shadow with DMA on and then waits
/// for the live register to read the old state; it must see it until
/// vertical blanking, and the new value after.
#[test]
fn a_running_beam_latches_shadow_controls_at_the_next_frame() {
    let t = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let tc = t.clone();
    let g = Gbe::new(Arc::new(move || tc.load(std::sync::atomic::Ordering::Relaxed)));
    let base = 0x1600_0000;
    g.write32((base + DOTCLOCK) as u64, 0x0010_020f);
    g.write32((base + VT_XYMAX) as u64, 0x0042_9690);
    g.write32((base + VT_XY) as u64, 0);
    g.write32((base + OVR_CONTROL_SHADOW) as u64, 0x0035_b9c1);
    assert_eq!(g.read32((base + OVR_CONTROL) as u64).data & 1, 0, "the old state until blanking");
    // A frame at 108 MHz is about 15 ms of guest time.
    t.store(40_000, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(g.read32((base + OVR_CONTROL) as u64).data, 0x0035_b9c1, "the new value after it");
}

/// With a display running the frame, its retrace is GBE's: the shadows
/// go live there, the beam the guest reads starts from the first blank
/// line, and the timing interrupts are where IRIX puts them (line 1028,
/// in the blank; line 992, 32 lines before the picture ends).
#[test]
fn the_display_s_retrace_is_the_frame_s() {
    let t = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let tc = t.clone();
    let g = Gbe::new(Arc::new(move || tc.load(std::sync::atomic::Ordering::Relaxed)));
    let base = 0x1600_0000;
    assert_eq!(g.retrace(), [None; 4], "no interrupts while the timing generator is stopped");
    g.write32((base + DOTCLOCK) as u64, 0x0010_020f);
    g.write32((base + VT_XYMAX) as u64, 0x0042_9690);
    g.write32((base + VT_VCMAP) as u64, 0x0040_0429);
    g.write32((base + VT_INTR01) as u64, 0x0040_43e0);
    g.write32((base + VT_INTR23) as u64, 0x00ff_ffff);
    g.write32((base + VT_XY) as u64, 0);
    assert_eq!(g.retrace(), [Some(4), Some(1033), None, None]);
    assert_eq!(g.vt_crossings(), 0, "the service thread raises none of them");
    let line = |g: &Gbe| (g.read32((base + VT_XY) as u64).data >> 12) & 0xfff;
    assert_eq!(line(&g), 1024, "the first line of the blank");
    g.write32((base + OVR_CONTROL_SHADOW) as u64, 0x0035_b9c1);
    // However long the frame takes, the shadow waits for the retrace.
    t.store(40_000, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(g.read32((base + OVR_CONTROL) as u64).data & 1, 0, "the old state until blanking");
    g.retrace();
    assert_eq!(g.read32((base + OVR_CONTROL) as u64).data, 0x0035_b9c1, "the new value after it");
    // 1680 dots at 106.67 MHz: a line is 15.75 us.
    t.store(40_000 + 1000, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(line(&g), (1024 + 63) % 1065);
}

/// `render_direct` makes the frame `render` makes, pixel for pixel, over
/// random memory and random display state: every pixel size and type,
/// both halves, colour maps and gamma on and off, window-ID tables,
/// the overlay, a cursor off the corner, a missing tile, and a stream
/// whose lines are longer than the screen's.
#[test]
fn the_direct_scanout_is_the_renderer_s() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move || {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    };
    let ram = Arc::new(O2Memory::single(32 << 20));
    let mut win = ram.window();
    let mut bytes = vec![0u8; 0x10000];
    // Pages 0x10 to 0x2f: random tiles (the overlay's mostly zero).
    for page in 0x10..0x30usize {
        for b in bytes.iter_mut() {
            *b = if page >= 0x28 && rnd() % 7 != 0 { 0 } else { rnd() as u8 };
        }
        ram.write(page << 16, &bytes);
    }
    let mut want = vec![0u8; 2048 * 2048 * 4];
    let mut got = vec![0u32; 1024 * 512];
    for trial in 0..18 {
        let g = gbe();
        let bpp = [1usize, 2, 4][trial % 3];
        let (w, h) = (96 + 32 * (rnd() as usize % 12), 140 + rnd() as usize % 60);
        // The stream's line: the screen's, or (every sixth) a tile more.
        let line_bytes = w * bpp + if trial % 6 == 5 { 512 } else { 0 };
        let (wt, rhs) = (line_bytes / 512, (line_bytes % 512) / 32);
        let per_row = wt + (rhs != 0) as usize;
        let (list, ovr_list, did_table) = (0x0030_0000u32, 0x0031_0000u32, 0x0032_0000u32);
        for i in 0..per_row * 2 {
            // One tile missing now and then.
            let e: u16 = if rnd() % 23 == 0 { 0 } else { 0x10 + (rnd() % 0x18) as u16 };
            ram.write(list as usize + 2 * i, &e.to_be_bytes());
        }
        let ovr_per_row = w.div_ceil(512);
        for i in 0..ovr_per_row * 2 {
            ram.write(ovr_list as usize + 2 * i, &(0x28 + (rnd() % 8) as u16).to_be_bytes());
        }
        // Window IDs: four line tables in block 1, a frame entry a band.
        for t in 0..4u32 {
            let mut x = 0;
            for k in 0..6u32 {
                x += 1 + rnd() % (w as u32 / 3);
                let le = ((rnd() % 32) << 11 | if k == 5 { 0x7ff } else { x.min(0x7fe) }) as u16;
                ram.write((did_table + 512 + 2 * (16 * t + k)) as usize, &le.to_be_bytes());
            }
        }
        let mut yend = 0;
        for i in 0..16u32 {
            yend += 1 + rnd() % 40;
            let fe = 1 << 19 | (16 * (rnd() % 4)) << 11 | yend.min(0x7ff);
            ram.write((did_table + 4 * i) as usize, &fe.to_be_bytes());
        }
        for (off, v) in [
            (CTRLSTAT, 0x300a_a000u32),
            (DOTCLOCK, 0x0010_020f),
            (VT_XYMAX, 0x0042_9690),
            (FRM_CONTROL_SHADOW, list | 1),
            (OVR_CONTROL_SHADOW, ovr_list | (trial % 4 != 3) as u32),
            (DID_CONTROL_SHADOW, did_table >> 16 | ((trial % 5 != 4) as u32) << 16),
            (VT_XY, 0),
            (VT_HCMAP, (w as u32) << 12),
            (VT_VCMAP, (h as u32) << 12),
            (FRM_SIZE_TILE, (bpp.trailing_zeros() << 13) | (wt as u32) << 5 | rhs as u32),
            (FRM_SIZE_PIXEL, (h as u32 - trial as u32 % 3) << 16),
            (OVR_WIDTH_TILE, (w as u32 / 512) << 5 | (w as u32 % 512).div_ceil(32)),
            (CRS_CTL, (trial % 2) as u32),
            (CRS_POS, [0x0ffa_0ffa, (h as u32 - 10) << 16 | (w as u32 - 10), 0x0020_0030][trial % 3]),
        ] {
            g.write32((0x1600_0000 + off) as u64, v);
        }
        for i in 0..32 {
            // Type, colour map, gamma bypass and buffer, at random.
            g.write32((0x1600_0000 + MODE + 4 * i) as u64, (rnd() & 0x7ff) | if i == 0 { 0 } else { 0 });
        }
        for i in 0..6144 {
            g.write32((0x1600_0000 + CMAP + 4 * i) as u64, rnd() & 0xffff_ff00);
        }
        for i in 0..256 {
            g.write32((0x1600_0000 + GMAP + 4 * i) as u64, rnd() & 0xffff_ff00);
        }
        for i in 0..67 {
            g.write32((0x1600_0000 + if i < 3 { CRS_CMAP1 + 4 * i } else { CRS_GLYPH + 4 * (i - 3) }) as u64, rnd());
        }
        let size = g.render_from(&ram, &mut want).expect("display on");
        assert_eq!(size, (w as u32, h as u32), "trial {trial}");
        got.fill(0x5555_5555);
        assert_eq!(g.render_direct(&mut win, &mut got, 1024, &mut ScanMemo::default()), Some((size.0, size.1, true)), "trial {trial}");
        let colours: std::collections::HashSet<u32> = got[..1024 * h].iter().copied().collect();
        assert!(colours.len() > 64, "trial {trial}: a picture, not a blank ({} colours)", colours.len());
        for y in 0..h {
            for x in 0..w {
                let b = &want[(y * w + x) * 4..(y * w + x) * 4 + 4];
                assert_eq!(got[y * 1024 + x], u32::from_le_bytes([b[0], b[1], b[2], 0xff]), "trial {trial} ({bpp} bytes a pixel, {w} x {h}): ({x}, {y})");
            }
            assert_eq!(got[y * 1024 + w], 0x5555_5555, "trial {trial}: row {y} past the width");
        }
    }
}

/// A scan that remembers the last frame leaves what a scan of the whole
/// frame leaves, whatever changed in between: pixels, a tile of the
/// list, the overlay, the window-ID tables, the cursor's place and
/// image, a colour map entry, a mode-table entry; and says "nothing
/// written" exactly when nothing did.
#[test]
fn a_remembered_scan_is_a_whole_one() {
    let (ram, g) = desktop(true, true, 1024);
    let mut win = ram.window();
    let mut seed = 0x0bad_5eed_1234_5678u64;
    let mut rnd = move || {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    };
    let (mut kept, mut whole) = (vec![0u32; 2048 * 1024], vec![0u32; 2048 * 1024]);
    let mut memo = ScanMemo::default();
    assert_eq!(g.render_direct(&mut win, &mut kept, 2048, &mut memo), Some((1280, 1024, true)));
    assert_eq!(g.render_direct(&mut win, &mut kept, 2048, &mut memo), Some((1280, 1024, false)), "nothing changed");
    let reg = |off: u32, v: u32| g.write32((0x1600_0000 + off) as u64, v);
    for trial in 0..60 {
        let what = trial % 10;
        match what {
            // One pixel of the frame, anywhere.
            0 | 1 => { ram.write(0x0100_0000 + (rnd() as usize % (10 * 8 << 16)), &[rnd() as u8 | 1]); }
            // A byte of the overlay.
            2 => { ram.write(0x0180_0000 + (rnd() as usize % (3 * 8 << 16)), &[1 + rnd() as u8 % 200]); }
            // A tile of the list points at another.
            3 => { ram.write(0x0030_0000 + 2 * (rnd() as usize % 80), &(0x100 + (rnd() % 80) as u16).to_be_bytes()); }
            // A window's edge moves.
            4 => { ram.write(0x0032_0200, &((300 + rnd() % 200) as u16).to_be_bytes()); }
            5 => { reg(CRS_POS, (rnd() % 1100) << 16 | rnd() % 1300); }
            6 => { reg(CRS_GLYPH + 4 * (rnd() % 64), rnd()); }
            7 => { reg(CMAP + 4 * (0x1000 + rnd() % 256), rnd() & 0xffff_ff00); }
            8 => { reg(MODE + 4, [5 << 2, 4 << 2, 3 << 2 | 2, 0x203][rnd() as usize % 4]); }
            // Nothing at all.
            _ => {}
        }
        let got = g.render_direct(&mut win, &mut kept, 2048, &mut memo).expect("on");
        assert_eq!(g.render_direct(&mut win, &mut whole, 2048, &mut ScanMemo::default()), Some((1280, 1024, true)));
        assert!(kept == whole, "trial {trial}: change {what} left a different frame");
        if what == 9 {
            assert!(!got.2, "trial {trial}: nothing changed, something was written");
        }
    }
}

/// A screen as IRIX's desktop sets it up, for timing the scan-out:
/// 1280x1024 in 32-bit words, window IDs on (an 8-bit indexed root, a
/// 32-bit RGB window, a 15-bit one), the overlay on and mostly clear,
/// the cursor on. `did`, `overlay`: those parts on.
#[cfg(test)]
fn desktop(did: bool, overlay: bool, h: usize) -> (Arc<O2Memory>, Gbe) {
    let ram = Arc::new(O2Memory::single(64 << 20));
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut rnd = move || {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    };
    let g = gbe();
    let (w, bpp) = (1280usize, 4usize);
    let (wt, rhs) = (w * bpp / 512, 0);
    let (list, ovr_list, did_table) = (0x0030_0000u32, 0x0031_0000u32, 0x0032_0000u32);
    // Frame tiles from 0x0100_0000, overlay tiles (clear) from 0x0180_0000.
    let mut bytes = vec![0u8; 0x10000];
    for i in 0..wt * 8 {
        for b in bytes.iter_mut() {
            *b = rnd() as u8;
        }
        ram.write(0x0100_0000 + (i << 16), &bytes);
        ram.write(list as usize + 2 * i, &(0x100 + i as u16).to_be_bytes());
    }
    for i in 0..3 * 8 {
        ram.write(ovr_list as usize + 2 * i, &(0x180 + i as u16).to_be_bytes());
    }
    // Three windows side by side on every line.
    for (k, (d, xend)) in [(0u32, 399u32), (1, 899), (2, 0x7ff)].into_iter().enumerate() {
        ram.write((did_table + 512 + 2 * k as u32) as usize, &((d << 11 | xend) as u16).to_be_bytes());
    }
    ram.write(did_table as usize, &(1u32 << 19 | 0x7ff).to_be_bytes());
    for (off, v) in [
        (CTRLSTAT, 0x300a_a000u32),
        (DOTCLOCK, 0x0010_020f),
        (VT_XYMAX, 0x0042_9690),
        (FRM_CONTROL_SHADOW, list | 1),
        (OVR_CONTROL_SHADOW, ovr_list | overlay as u32),
        (DID_CONTROL_SHADOW, did_table >> 16 | (did as u32) << 16),
        (VT_XY, 0),
        (VT_HCMAP, (w as u32) << 12),
        (VT_VCMAP, (h as u32) << 12),
        (FRM_SIZE_TILE, (bpp.trailing_zeros() << 13) | (wt as u32) << 5 | rhs as u32),
        (FRM_SIZE_PIXEL, (h as u32) << 16),
        (OVR_WIDTH_TILE, (w as u32 / 512) << 5 | (w as u32 % 512).div_ceil(32)),
        (CRS_CTL, 1),
        (CRS_POS, 0x0200_0300),
        (MODE, 0x203),
        (MODE + 4, 5 << 2),
        (MODE + 8, 4 << 2),
    ] {
        g.write32((0x1600_0000 + off) as u64, v);
    }
    for i in 0..6144 {
        g.write32((0x1600_0000 + CMAP + 4 * i) as u64, rnd() & 0xffff_ff00);
    }
    for i in 0..256u32 {
        g.write32((0x1600_0000 + GMAP + 4 * i) as u64, i * 0x0101_0100);
    }
    (ram, g)
}

/// How long a frame of the desktop takes to scan out, and what each
/// part of it costs. `cargo test --release o2gfx::tests::scanout_speed
/// -- --ignored --nocapture`.
#[test]
#[ignore]
fn scanout_speed() {
    let mut out = vec![0u32; 2048 * 1024];
    for (name, did, overlay, h) in [
        ("whole frame", true, true, 1024),
        ("no overlay", true, false, 1024),
        ("no window IDs", false, true, 1024),
        ("neither", false, false, 1024),
        ("one line (the fixed cost)", true, true, 1),
    ] {
        let (ram, g) = desktop(did, overlay, h);
        let mut win = ram.window();
        let mut memo = ScanMemo::default();
        assert!(g.render_direct(&mut win, &mut out, 2048, &mut memo).is_some());
        let n = 200;
        let t = std::time::Instant::now();
        for _ in 0..n {
            memo.forget();
            g.render_direct(&mut win, &mut out, 2048, &mut memo);
        }
        let all = t.elapsed().as_secs_f64() * 1e3 / n as f64;
        let t = std::time::Instant::now();
        for _ in 0..n {
            assert_eq!(g.render_direct(&mut win, &mut out, 2048, &mut memo).map(|r| r.2), Some(false));
        }
        println!("{name:28} {all:.3} ms scanned, {:.3} ms unchanged", t.elapsed().as_secs_f64() * 1e3 / n as f64);
    }
}

/// Fill a rectangle through TLB A, then scan it out through a tile list.
#[test]
fn a_filled_rectangle_comes_out_of_scanout_in_its_cmap_colour() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let g = gbe();
    // One 64 KB tile at 0x0010_0000, so a 512 x 128 screen at 8 bpp.
    let tile = 0x0010_0000u32;
    let list = 0x0020_0000u32;
    ram.write(list as usize, &((tile >> 16) as u16).to_be_bytes());
    // TLB A entry 0: valid, tile address >> 16.
    re.write64(0x1500_0000 + TLB_A, (0x8000u64 | (tile >> 16) as u64) << 48);
    re.write32(0x1500_0000 + BUFMODE_DST, 0);
    re.write32(0x1500_0000 + DRAWMODE, 0xf << 3);
    re.write32(0x1500_0000 + PRIMITIVE, 3 << 24);
    re.write32(0x1500_0000 + FG, 0x0505_0505);
    re.write32(0x1500_0000 + VERTEX_0, (10 << 16) | 20);
    re.write32(0x1500_0000 + (VERTEX_1 | 0x800), (19 << 16) | 29);
    {
        let m = &*ram;
        assert_eq!(m[(tile + 20 * 512 + 10) as usize], 5);
        assert_eq!(m[(tile + 29 * 512 + 19) as usize], 5, "inclusive corner");
        assert_eq!(m[(tile + 29 * 512 + 20) as usize], 0);
    }
    // GBE: 512 x 128, one whole tile per row, 8 bpp, WID 0 = I8, gamma bypass.
    for (off, v) in [
        (CTRLSTAT, 0x300a_a000u32),
        (DOTCLOCK, 0x0010_020f),
        (VT_XYMAX, 0x0042_9690),
        // Before the beam runs, so the copy to live is immediate: guest
        // time stands still here and no blanking would come.
        (FRM_CONTROL_SHADOW, list | 1),
        (VT_XY, 0),
        (VT_HCMAP, 512 << 12),
        (VT_VCMAP, 128 << 12),
        (FRM_SIZE_TILE, 1 << 5),
        (FRM_SIZE_PIXEL, 128 << 16),
        (MODE, 0x403),
        (CMAP + 4 * 5, 0x11223300),
    ] {
        g.write32((0x1600_0000 + off) as u64, v);
    }
    let mut out = vec![0u8; 2048 * 2048 * 4];
    let (w, h) = g.render_from(&ram, &mut out).expect("display on");
    assert_eq!((w, h), (512, 128));
    let px = |x: usize, y: usize| &out[(y * 512 + x) * 4..(y * 512 + x) * 4 + 3];
    assert_eq!(px(10, 20), [0x11, 0x22, 0x33]);
    assert_eq!(px(9, 20), [0, 0, 0]);
}
#[test]
fn overlay_pixels_cover_the_normal_planes_and_zero_is_clear() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let g = gbe();
    // Normal planes: one tile of 5s. Overlay: its own tile, one pixel 7.
    let (tile, list, otile, olist) = (0x0010_0000u32, 0x0020_0000u32, 0x0030_0000u32, 0x0020_0100u32);
    {
        let m = &*ram;
        m.write(list as usize, &((tile >> 16) as u16).to_be_bytes());
        m.write(olist as usize, &((otile >> 16) as u16).to_be_bytes());
        m.write(tile as usize, &[5u8; 0x10000]);
        m.write((otile + 4 * 512 + 3) as usize, &[7]);
    }
    for (off, v) in [
        (CTRLSTAT, 0x300a_a000u32),
        (DOTCLOCK, 0x0010_020f),
        (VT_XYMAX, 0x0042_9690),
        (FRM_CONTROL_SHADOW, list | 1),
        (OVR_CONTROL_SHADOW, olist | 1),
        (VT_XY, 0),
        (VT_HCMAP, 512 << 12),
        (VT_VCMAP, 128 << 12),
        (FRM_SIZE_TILE, 1 << 5),
        (OVR_WIDTH_TILE, 1 << 5),
        (FRM_SIZE_PIXEL, 128 << 16),
        (MODE, 0x403),
        (CMAP + 4 * 5, 0x11223300),
        (CMAP + 4 * 0x1107, 0xaabbcc00),
        // Identity gamma for the overlay colour's three bytes.
        (GMAP + 4 * 0xaa, 0xaaaaaa00),
        (GMAP + 4 * 0xbb, 0xbbbbbb00),
        (GMAP + 4 * 0xcc, 0xcccccc00),
    ] {
        g.write32((0x1600_0000 + off) as u64, v);
    }
    let mut out = vec![0u8; 2048 * 2048 * 4];
    g.render_from(&ram, &mut out).expect("display on");
    let px = |x: usize, y: usize| &out[(y * 512 + x) * 4..(y * 512 + x) * 4 + 3];
    assert_eq!(px(3, 4), [0xaa, 0xbb, 0xcc], "overlay colour from entry 0x1100 + 7");
    assert_eq!(px(4, 4), [0x11, 0x22, 0x33], "overlay 0 shows the normal planes");
}
/// A composed-frame pin for the O2, with no guest. Rectangles of
/// three cmap colours are drawn through the engine's register path into
/// one screen tile list, the GBE is set to a 512 x 128 8-bit mode, and the
/// frame `render_from` makes is hashed with its size.
#[test]
fn o2_composed_frame_is_pinned() {
    let run = || {
        let ram = Arc::new(O2Memory::single(32 << 20));
        let re = TestRe::new(ram.clone());
        let g = gbe();
        let tile = 0x0010_0000u32;
        let list = 0x0020_0000u32;
        ram.write(list as usize, &((tile >> 16) as u16).to_be_bytes());
        re.write64(0x1500_0000 + TLB_A, (0x8000u64 | (tile >> 16) as u64) << 48);
        re.write32(0x1500_0000 + BUFMODE_DST, 0);
        re.write32(0x1500_0000 + DRAWMODE, 0xf << 3);
        re.write32(0x1500_0000 + PRIMITIVE, 3 << 24);
        for (i, (x0, y0, x1, y1)) in [(10u32, 20u32, 99u32, 59u32), (60, 40, 200, 100), (300, 5, 340, 120)].into_iter().enumerate() {
            re.write32(0x1500_0000 + FG, 0x0101_0101 * (i as u32 + 5));
            re.write32(0x1500_0000 + VERTEX_0, (x0 << 16) | y0);
            re.write32(0x1500_0000 + (VERTEX_1 | 0x800), (x1 << 16) | y1);
        }
        for (off, v) in [
            (CTRLSTAT, 0x300a_a000u32),
            (DOTCLOCK, 0x0010_020f),
            (VT_XYMAX, 0x0042_9690),
            (FRM_CONTROL_SHADOW, list | 1),
            (VT_XY, 0),
            (VT_HCMAP, 512 << 12),
            (VT_VCMAP, 128 << 12),
            (FRM_SIZE_TILE, 1 << 5),
            (FRM_SIZE_PIXEL, 128 << 16),
            (MODE, 0x403),
            (CMAP + 4 * 5, 0x11223300),
            (CMAP + 4 * 6, 0xc0402000),
            (CMAP + 4 * 7, 0x30d06000),
        ] {
            g.write32((0x1600_0000 + off) as u64, v);
        }
        let mut bytes = vec![0u8; 2048 * 2048 * 4];
        let (w, h) = g.render_from(&ram, &mut bytes).expect("display on");
        assert_eq!((w, h), (512, 128));
        let (w, h) = (w as usize, h as usize);
        // R, G, B, A bytes: 0xAABBGGRR as a little-endian word.
        let px: Vec<u32> = bytes[..w * h * 4].chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]])).collect();
        let colours = crate::test_frame_pin::colour_count(w, h, w, &px);
        assert!(colours >= 4, "{colours} colours");
        crate::test_frame_pin::frame_hash(w, h, w, &px)
    };
    let a = run();
    eprintln!("o2 frame hash {a}");
    assert_eq!(a, run(), "two runs");
    assert_eq!(a, "157f9d6d7ec6fdb63e840b5b5568bb081ef850edc0d5d868684e0a455122fd38");
}
