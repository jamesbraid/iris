//! Whole-board tests: microcode upload paths, the PROM textport command
//! stream through the HQ2 FIFO, and composition to RGB.

use super::re3::FB_W;
use super::re3_tests::{live_gr2, r32, w32};
use super::*;

const FIFO_BASE: u32 = 0x40000;
fn cmd(g: &Gr2, index: u32, val: u32) {
    w32(g, FIFO_BASE + index * 4, val);
}
fn data(g: &Gr2, val: u32) {
    cmd(g, hq2::PUC_DATA, val);
}

fn pixel(g: &Gr2, x: usize, y_gl: usize) -> u32 {
    g.vram()[y_gl * FB_W + x] & 0x00ff_ffff
}

/// The PROM's textport setup prologue plus the kernel's initial clear.
fn tp_init(g: &Gr2) {
    w32(g, 0x6a070, 0); // gepc = 0
    w32(g, 0x6a078, 0); // unstall
    cmd(g, hq2::PUC_INIT, 1);
    cmd(g, hq2::PUC_COLOR, 0);
    cmd(g, hq2::PUC_RECTI2D, 0);
    data(g, 0);
    data(g, 1279);
    data(g, 1023);
}

#[test]
fn hq_ucode_and_ge_staging_verify_like_the_prom() {
    let g = &live_gr2(Gr2Variant::Extreme);
    // HQ microcode RAM reads back all 32 bits.
    w32(g, 0x60000 + 0x191 * 4, 0x0000_6201);
    assert_eq!(r32(g, 0x60000 + 0x191 * 4), 0x0000_6201);

    // GE7: stage, commit via ge7loaducode, then gepc reloads for verify.
    let word = [0x1111_1111u32, 0x2222_2222, 0x3333_3333, 0x0000_0044];
    w32(g, 0x6a070, 0x123); // gepc
    for (i, &v) in word.iter().enumerate() {
        w32(g, 0x68000 + (0xf8 + i as u32) * 4, v);
    }
    w32(g, 0x6a064, 0x02b6_0000); // commit
    w32(g, 0x6a070, 0x124); // somewhere else
    w32(g, 0x68000 + 0xf8 * 4, 0);
    w32(g, 0x6a070, 0x123); // reload
    for (i, &v) in word.iter().enumerate() {
        assert_eq!(r32(g, 0x68000 + (0xf8 + i as u32) * 4), v, "stage {i}");
    }
    assert_eq!(r32(g, 0x6a064) & 0x03df_ffff, 0x02b6_0000 & 0x03df_ffff);

    // Chip revisions as the kernel's chip-revision probe reads them.
    assert_ne!(r32(g, 0x6a040) >> 23, 0, "HQ2 rev");
    w32(g, 0x68000 + 0xfd * 4, 0);
    assert_ne!((r32(g, 0x68000 + 0xfd * 4) & 0xff) >> 5, 0, "GE7 rev");
}

#[test]
fn textport_clear_and_rect() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    cmd(g, hq2::PUC_COLOR, 7);
    cmd(g, hq2::PUC_RECTI2D, 10);
    data(g, 20);
    data(g, 12);
    data(g, 21);
    g.wait_idle();
    for y in 20..=21 {
        for x in 10..=12 {
            assert_eq!(pixel(g, x, y), 7, "({x},{y})");
        }
    }
    assert_eq!(pixel(g, 13, 20), 0);
    assert_eq!(pixel(g, 10, 22), 0);
}

/// OpenBSD passes rasops' 8-bit colour, the index repeated in all four bytes.
#[test]
fn textport_color_uses_the_low_byte_as_the_pixel() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    cmd(g, hq2::PUC_COLOR, 0x0707_0707);
    cmd(g, hq2::PUC_RECTI2D, 10);
    data(g, 20);
    data(g, 12);
    data(g, 21);
    g.wait_idle();
    assert_eq!(pixel(g, 10, 20), 7);
}

#[test]
fn textport_drawchar_places_glyph_bottom_row_first() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    cmd(g, hq2::PUC_COLOR, 3);
    cmd(g, hq2::PUC_CMOV2I, 100);
    data(g, 200);
    // 8x3 glyph: bottom row 0x80.. (leftmost pixel), middle 0x18, top 0xff.
    cmd(g, hq2::PUC_DRAWCHAR, 8);
    data(g, 3); // ysize
    data(g, 1); // mode 1: 16-bit rows, MSB leftmost
    data(g, 0); // xorig
    data(g, 0); // yorig
    data(g, 9); // xmove
    data(g, 0); // ymove
    let rows = [0x8000u32, 0x1800, 0xff00];
    for k in 0..18 {
        data(g, *rows.get(k).unwrap_or(&0));
    }
    g.wait_idle();
    let row = |y: usize| -> Vec<usize> { (100..108).filter(|&x| pixel(g, x, y) == 3).map(|x| x - 100).collect() };
    assert_eq!(row(200), vec![0]);
    assert_eq!(row(201), vec![3, 4]);
    assert_eq!(row(202), (0..8).collect::<Vec<_>>());
    assert_eq!(pixel(g, 100, 203), 0);

    // xmove advanced the raster position: the next glyph lands at x = 109.
    cmd(g, hq2::PUC_DRAWCHAR, 1);
    for v in [1, 1, 0, 0, 1, 0] {
        data(g, v);
    }
    data(g, 0x8000);
    for _ in 1..18 {
        data(g, 0);
    }
    g.wait_idle();
    assert_eq!(pixel(g, 109, 200), 3);
}

/// NetBSD and OpenBSD send mode 2 for every glyph width, with 16-bit rows
/// (the byte repeated in both halves of the low halfword) and 18 row words.
#[test]
fn textport_drawchar_mode_2_narrow_glyph_uses_16_bit_rows() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    cmd(g, hq2::PUC_COLOR, 5);
    cmd(g, hq2::PUC_CMOV2I, 40);
    data(g, 60);
    cmd(g, hq2::PUC_DRAWCHAR, 8);
    data(g, 2); // ysize
    data(g, 2); // mode 2
    for _ in 0..4 {
        data(g, 0); // xorig, yorig, xmove, ymove
    }
    let rows = [0xc6c6u32, 0x1818];
    for k in 0..18 {
        data(g, *rows.get(k).unwrap_or(&0));
    }
    g.wait_idle();
    let row = |y: usize| -> Vec<usize> { (40..56).filter(|&x| pixel(g, x, y) == 5).map(|x| x - 40).collect() };
    assert_eq!(row(60), vec![0, 1, 5, 6]);
    assert_eq!(row(61), vec![3, 4]);
}

#[test]
fn textport_rectcopy_scrolls_in_x_coordinates() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    // One marked pixel at GL (5, 1000) = X-style top-down row 23.
    cmd(g, hq2::PUC_COLOR, 9);
    cmd(g, hq2::PUC_PNT2I, 5);
    data(g, 1000);
    // Copy a 10x10 block whose X-style top edge is y=20 (GL rows 994..1003)
    // up by 16 pixels on screen (X-style dsty = 4).
    let (w, h) = (10u32, 10u32);
    cmd(g, hq2::PUC_RECTCOPY, (w + 3) >> 2);
    for v in [4864 / ((w + 3) >> 2), 0, 20, w, h, 0, 4] {
        data(g, v);
    }
    g.wait_idle();
    assert_eq!(pixel(g, 5, 1016), 9);
    assert_eq!(pixel(g, 5, 1000), 9, "source left in place");
}

#[test]
fn compose_textport_pixel_through_clut_and_dac() {
    use super::gr2comp;
    let g = &live_gr2(Gr2Variant::Extreme);
    tp_init(g);
    // XMAP: DID 0 = 8-bit CI, CLUT page 16 (kernel XMAP init).
    w32(g, 0x6c1a0 + 0x10, 0);
    w32(g, 0x6c1a0 + 0x14, 0);
    w32(g, 0x6c1a0 + 0x04, 0x8200_0000);
    // CLUT[0x1000 + 7] = (0x10, 0x80, 0xf0) via xmapall, byte stores as
    // the kernel/PROM do (sb), one component each.
    w32(g, 0x6c1a0 + 0x14, 0x10);
    w32(g, 0x6c1a0 + 0x10, 7);
    for c in [0x10u8, 0x80, 0xf0] {
        assert_eq!(g.write8(GR2_BASE + 0x6c1a0 + 0x08, c), BUS_OK);
    }
    // DACs: identity ramp and read mask 0xff (unblank).
    for dac in [0x6c0a0u32, 0x6c0c0, 0x6c0e0] {
        w32(g, dac, 0);
        for i in 0..256 {
            w32(g, dac + 4, i);
        }
        w32(g, dac, 4);
        w32(g, dac + 8, 0xff);
    }
    cmd(g, hq2::PUC_COLOR, 7);
    cmd(g, hq2::PUC_PNT2I, 0);
    data(g, 1023); // top-left pixel
    g.wait_idle();

    let r = g.regs();
    let mut out = vec![0u32; gr2comp::OUT_STRIDE * 1024];
    gr2comp::compose(g.vram(), &r.vc1, &r.xmap, &r.dac, &mut out);
    // Screen format is 0xAABBGGRR: R=0x10, G=0x80, B=0xf0.
    assert_eq!(out[0], 0xfff0_8010);
    // A blanked DAC (read mask 0) shows black.
    r.dac[0].readmask = 0;
    gr2comp::compose(g.vram(), &r.vc1, &r.xmap, &r.dac, &mut out);
    assert_eq!(out[0], 0xfff0_8000);
}

#[test]
fn fifo_backpressure_never_duplicates_64bit_stores() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    g.wait_idle();
    // A 64-bit store into the FIFO is two command words: COLOR then its data.
    while g.write64(GR2_BASE + (FIFO_BASE + hq2::PUC_COLOR * 4) as u64, (5u64 << 32) | 5) == BUS_BUSY {}
    cmd(g, hq2::PUC_PNT2I, 1);
    data(g, 1);
    g.wait_idle();
    assert_eq!(pixel(g, 1, 1), 5);
}

/// A trace that cannot start is an error, so `--startup "gr2 trace PATH"` fails the build.
#[test]
#[cfg(not(feature = "engine-crate"))]
fn a_trace_that_cannot_start_is_an_error() {
    let g = &live_gr2(Gr2Variant::Xz);
    let err = g.cmd_gr2(&["trace", "/nonexistent-dir/gr2.log"], &mut Vec::new()).unwrap_err();
    assert!(err.to_string().starts_with("gr2 trace /nonexistent-dir/gr2.log:"), "{err}");
}

#[test]
#[cfg(feature = "gputrace")]
fn trace_captures_annotated_hq_and_re3_traffic() {
    let g = &live_gr2(Gr2Variant::Xz);
    let path = std::env::temp_dir().join(format!("gr2_trace_test_{}.log", std::process::id()));
    let path_s = path.to_str().unwrap().to_string();
    let mut sink = Vec::new();
    g.cmd_gr2(&["trace", &path_s, "all"], &mut sink).unwrap();
    tp_init(g);
    cmd(g, hq2::PUC_COLOR, 7);
    cmd(g, hq2::PUC_RECTI2D, 10);
    data(g, 20);
    data(g, 12);
    data(g, 21);
    g.wait_idle();
    g.cmd_gr2(&["trace", "off"], &mut sink).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(text.contains("fifo[0x195 PUC_RECTI2D] = 0x0000000a"), "{text}");
    assert!(text.contains("exec PUC_RECTI2D (10, 20)-(12, 21)"), "{text}");
    assert!(text.contains("hq  DRAW_TRIGGER = 0x2  -> FLAT_5 x=10 y=20 n=3 rgb=(7,0,0)"), "{text}");
    // CPU register traffic outside the FIFOs, by name.
    assert!(text.contains("wr hq.gepc = 0x00000000"), "{text}");
    assert!(text.contains("wr hq.unstall"), "{text}");

    // The monitor views render without panicking.
    for args in [&["status"][..], &["hq"], &["vc1"], &["xmap"], &["dac"], &["pix", "10", "1003"], &["help"]] {
        g.cmd_gr2(args, &mut sink).unwrap();
    }
    g.cmd_re3(&["regs"], &mut sink).unwrap();
    g.cmd_re3(&["pix", "10", "20", "4", "2"], &mut sink).unwrap();
    let out = String::from_utf8(sink).unwrap();
    assert!(out.contains("SPAN_LEN"), "{out}");
}

/// The kernel's microcode-ready check polls hq.version bit 1 (FIN2) after clearing fin2
/// and issuing a request. These are the exact sequences of the kernel's start and
/// Gr2PcxSwap as captured in an Xsgi start-up trace.
#[test]
fn fin2_handshakes_for_gr2start_and_context_switch() {
    let g = &live_gr2(Gr2Variant::Xz);
    let fin2 = |g: &Gr2| r32(g, 0x6a040) & 2 != 0;
    let wait_fin2 = |g: &Gr2| {
        let t = std::time::Instant::now();
        while !fin2(g) {
            assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN2 never set");
        }
    };

    // Start: gepc=0, unstall, fin2=0, fifo[479]=start arg (1 for rev 4).
    w32(g, 0x6a070, 0);
    w32(g, 0x6a078, 0);
    w32(g, 0x6a04c, 0);
    assert!(!fin2(g));
    data(g, 1);
    wait_fin2(g);

    // Gr2PcxSwap: fin2=0, fifo[0x1f0]=ctx, DATA state, DATA mode.
    w32(g, 0x6a04c, 0);
    assert!(!fin2(g), "clearing fin2 must be visible");
    cmd(g, hq2::GE_CTX_SWITCH, 0x74);
    data(g, 0);
    assert!(!fin2(g), "FIN2 before the request is complete");
    data(g, 2);
    wait_fin2(g);

    // A stray DATA word without a restart is not a start argument.
    w32(g, 0x6a04c, 0);
    data(g, 5);
    g.wait_idle();
    assert!(!fin2(g));

    // The PROM path (unstall then PUC_INIT) must not leave a restart pending.
    w32(g, 0x6a078, 0);
    cmd(g, hq2::PUC_INIT, 1);
    data(g, 7);
    g.wait_idle();
    assert!(!fin2(g));
}

/// The R3000 Indigo PROM's test writes a 256-word ramp to rows 0 and 1023, reads them back and polls FIN1
/// (status bit 2) after clearing it. FIN1 must rise with the fifth word, not before.
#[test]
fn prom_pixel_transfer_round_trips_a_row_and_raises_fin1() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    let fin1 = |g: &Gr2| r32(g, 0x6a040) & 4 != 0;
    let xfer = |g: &Gr2, flag: u32, y: u32| {
        w32(g, 0x6a048, 0);
        cmd(g, hq2::CMD_PROM_PIXEL_XFER, flag);
        for w in [0, y, 255] {
            cmd(g, 0, w);
        }
        g.wait_idle();
        assert!(!fin1(g), "flag {flag}: FIN1 before the fifth word");
        cmd(g, 0, y);
        g.wait_idle();
        assert!(fin1(g), "flag {flag}: FIN1 after the fifth word");
    };
    for y in [0, 1023] {
        xfer(g, 1, y);
        for i in 0..256 {
            w32(g, 0x6a068, i);
        }
    }
    g.wait_idle();
    assert_eq!((pixel(g, 7, 0), pixel(g, 200, 1023), pixel(g, 7, 1)), (7, 200, 0));
    for y in [0, 1023] {
        xfer(g, 0, y);
        let row: Vec<u32> = (0..256).map(|_| r32(g, 0x6a068)).collect();
        assert!(row.iter().zip(0..).all(|(&w, i)| w == i), "row {y} reads back as written: {row:?}");
    }
}

/// A transfer lands at x0, y0, keeps the low byte, takes at most w x h words, ends at the next command and
/// ignores the 2D mode on a read. It leaves the textport colour at its last pixel (an approximation).
#[test]
fn prom_pixel_transfer_rectangle_edges() {
    let g = &live_gr2(Gr2Variant::Xz);
    tp_init(g);
    let xfer = |g: &Gr2, flag: u32, [x0, y0, x1, y1]: [u32; 4]| {
        cmd(g, hq2::CMD_PROM_PIXEL_XFER, flag);
        [x0, y0, x1, y1].iter().for_each(|&w| cmd(g, 0, w));
    };
    let sent: Vec<u32> = (0..8).map(|i| 0x10 + i).collect();
    let read = |g: &Gr2| (0..8).map(|_| r32(g, 0x6a068)).collect::<Vec<u32>>();

    // A 4 x 2 rectangle at (3, 10), the first word 9 bits wide, one word too many.
    xfer(g, 1, [3, 10, 6, 11]);
    for (i, &w) in sent.iter().enumerate() {
        w32(g, 0x6a068, if i == 0 { w | 0x100 } else { w });
    }
    w32(g, 0x6a068, 0x55);
    g.wait_idle();
    let at = |g: &Gr2| [(3, 10), (6, 10), (3, 11), (6, 11), (2, 10), (7, 10), (3, 9), (3, 12)].map(|(x, y)| pixel(g, x, y));
    assert_eq!(at(g), [0x10, 0x13, 0x14, 0x17, 0, 0, 0, 0], "the rectangle and nothing around it");
    xfer(g, 0, [3, 10, 6, 11]);
    assert_eq!(read(g), sent);

    // The colour a transfer leaves is its last pixel's.
    cmd(g, hq2::PUC_RECTI2D, 40);
    [30, 41, 31].iter().for_each(|&w| data(g, w));
    g.wait_idle();
    assert_eq!(pixel(g, 40, 30), 0x17);

    // A read follows the planes the transfer wrote, not the 2D mode a client set.
    cmd(g, hq2::X2D_PLANE_SELECT, 8);
    xfer(g, 0, [3, 10, 6, 11]);
    assert_eq!(read(g), sent);

    // A short stream ends at the next command, and later words are strays.
    xfer(g, 1, [0, 20, 3, 21]);
    [1, 2, 3].iter().for_each(|&w| w32(g, 0x6a068, w));
    cmd(g, hq2::PUC_COLOR, 9);
    w32(g, 0x6a068, 0x77);
    g.wait_idle();
    assert_eq!((pixel(g, 2, 20), pixel(g, 3, 20)), (3, 0));

    // An empty rectangle takes no words but still finishes.
    w32(g, 0x6a048, 0);
    xfer(g, 1, [5, 5, 4, 4]);
    w32(g, 0x6a068, 0x99);
    g.wait_idle();
    assert_eq!((r32(g, 0x6a040) & 4, pixel(g, 5, 5)), (4, 0));
}

/// IRIX 4.0.5's start writes the microcode start argument to FIFO word 0
/// instead of PUC_DATA, then waits for FIN2 the same way.
#[test]
fn irix_405_start_argument_on_fifo_word_zero_raises_fin2() {
    let g = &live_gr2(Gr2Variant::Xz);
    start_405(g);
}

/// Start the microcode the IRIX 4.0.5 way, which also selects its token
/// numbering, and wait for the FIN2 that answers it.
fn start_405(g: &Gr2) {
    w32(g, 0x6a070, 0);
    w32(g, 0x6a078, 0);
    w32(g, 0x6a04c, 0);
    cmd(g, 0, 1);
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 2 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN2 never set");
    }
    w32(g, 0x6a04c, 0);
}

/// XMAP5 mode table is byte-addressed (addrlo = DID * 4), as the kernel's
/// retrace buffer swap writes it.
#[test]
fn xmap_mode_table_is_addressed_by_did_times_four() {
    let g = &live_gr2(Gr2Variant::Xz);
    for (did, mode) in [(0u32, 0x8200_0000u32), (2, 0x0701_0000), (8, 0x04f1_0800)] {
        w32(g, 0x6c1a0 + 0x14, 0);
        w32(g, 0x6c1a0 + 0x10, did * 4);
        w32(g, 0x6c1a0 + 0x04, mode);
    }
    let x = &g.regs().xmap[0];
    assert_eq!(x.mode[0], 0x8200_0000);
    assert_eq!(x.mode[2], 0x0701_0000);
    assert_eq!(x.mode[8], 0x04f1_0800);
    assert_eq!(g.regs().xmap[4].mode[2], 0x0701_0000, "xmapall reaches every channel");
}

/// Xsgi start-up (trace): unknown GL commands collect their DATA words; 0x155
/// completes with FIN3 (version bit 0), which Xsgi then clears via 0x6b000.
#[test]
fn xsgi_fin3_handshake_and_open_commands() {
    let g = &live_gr2(Gr2Variant::Xz);
    let path = std::env::temp_dir().join(format!("gr2_open_test_{}.log", std::process::id()));
    let mut sink: Vec<u8> = Vec::new();
    #[cfg(all(feature = "gputrace", not(feature = "engine-crate")))]
    g.cmd_gr2(&["trace", path.to_str().unwrap(), "hq"], &mut sink).unwrap();

    cmd(g, 0x14c, 0);
    data(g, 0x00ff_ffff);
    data(g, 3);
    data(g, 0);
    cmd(g, 0x162, 0);
    for v in [0xffff, 0, 0, 0, 0] {
        data(g, v);
    }
    cmd(g, 0x1ea, 0);
    assert_eq!(r32(g, 0x6a040) & 1, 0);
    cmd(g, hq2::HQ_GL_FIN3, 0);
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    w32(g, 0x6b000, 0);
    assert_eq!(r32(g, 0x6a040) & 1, 0, "0x6b000 clears FIN3");
    w32(g, 0x6b000, 1);
    assert_eq!(r32(g, 0x6a040) & 1, 1, "0x6b000 restores FIN3 (kernel context switch)");

    g.wait_idle();
    #[cfg(not(feature = "engine-crate"))]
    g.cmd_gr2(&["trace", "off"], &mut sink).unwrap();
    // The decoded commands are checked through the trace, which needs it.
    #[cfg(all(feature = "gputrace", not(feature = "engine-crate")))]
    {
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("exec 2D_FG_ALU fg=0x0 planemask=0xffffff alu=3 flag=0x0"), "{text}");
        assert!(text.contains("exec X_FAST_LINE segment 1 pattern=0xffff (0, 0)-(0, 0) not drawn"), "{text}");
        assert!(text.contains("exec 2D_PRIM_TERMINATOR 0x0"), "{text}");
        assert!(text.contains("exec 2D_SYNC 0 -> FIN3"), "{text}");
    }
}

/// Xsgi's hardware init verbatim, then colour and overlay boxes
/// the way its solid rectangle draws send them.
#[test]
fn ddx_init_hw_and_solid_rects() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    // Pre-dirty a few pixels in every plane group.
    {
        let re = unsafe { &mut *g.re3.get() };
        for p in re.vram[..8].iter_mut() {
            *p = 0x5a12_3456;
        }
    }
    let box_ = |g: &Gr2, b: [u32; 4]| {
        cmd(g, X2D_FILL_BOXES, 0);
        for v in b {
            data(g, v);
        }
    };
    // Xsgi's init: overlay clear, colour clear, CID clear.
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 8);
    cmd(g, X2D_AUX_PLANE_MASK, 0xf);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0, 3, 1] { data(g, v); }
    box_(g, [0, 0, 1280, 1024]);
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_PLANE_SELECT, 4);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xffffff, 3, 0] { data(g, v); }
    box_(g, [0, 0, 1280, 1024]);
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_CID_FIELD, 0xf000);
    box_(g, [0, 0, 1280, 1024]);
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_CID_FIELD, 0);
    g.wait_idle();
    assert!(g.vram()[..8].iter().all(|&p| p == 0), "{:08x?}", &g.vram()[..8]);

    // Colour box (10,20)-(13,22): X rows 20..21, columns 10..12.
    cmd(g, X2D_PLANE_SELECT, 0x1004);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0x00aa_bbcc);
    for v in [0xffffff, 3, 0] { data(g, v); }
    box_(g, [10, 20, 13, 22]);
    // Overlay box in the same stream? No: new MODE first, as the DDX does.
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1008);
    cmd(g, X2D_AUX_PLANE_MASK, 0xf);
    cmd(g, X2D_FG_ALU, 5);
    for v in [0, 3, 1] { data(g, v); }
    box_(g, [11, 21, 12, 22]);
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();

    let px = |x: usize, y_x11: usize| g.vram()[(1023 - y_x11) * FB_W + x];
    assert_eq!(px(10, 20), 0x00aa_bbcc);
    assert_eq!(px(12, 21), 0x00aa_bbcc);
    assert_eq!(px(13, 20), 0, "x2 exclusive");
    assert_eq!(px(10, 22), 0, "y2 exclusive");
    assert_eq!(px(11, 21), 0x05aa_bbcc, "overlay value in aux bits, colour untouched");
    assert_eq!(px(10, 21), 0x00aa_bbcc);
}

/// XMAP5 CLUT port is width-sensitive: byte stores deliver R, G, B one at a
/// time (kernel, PROM); a 32-bit store is a whole packed entry R:G:B:x (the
/// Xsgi DDX loading its default colour map at page 17).
#[test]
fn xmap_clut_word_and_byte_stores() {
    let g = &live_gr2(Gr2Variant::Xz);
    // DDX: addrhi 0x11, addrlo n, one word per entry.
    for (n, w) in [(0u32, 0x0000_00ffu32), (1, 0xff00_0000), (7, 0xffff_ff55), (8, 0x5555_55c6)] {
        w32(g, 0x6c1a0 + 0x10, n);
        w32(g, 0x6c1a0 + 0x14, 0x11);
        w32(g, 0x6c1a0 + 0x08, w);
    }
    let clut = |i: usize| g.regs().xmap[3].clut[i];
    assert_eq!(clut(0x1100), 0x000000, "black");
    assert_eq!(clut(0x1101), 0xff0000, "red");
    assert_eq!(clut(0x1107), 0xffffff, "white");
    assert_eq!(clut(0x1108), 0x555555, "grey");
    // Kernel style: three byte stores, auto-advance.
    w32(g, 0x6c1a0 + 0x14, 0x10);
    w32(g, 0x6c1a0 + 0x10, 0x20);
    for b in [1u8, 2, 3, 4, 5, 6] {
        g.write8(GR2_BASE + 0x6c1a0 + 0x08, b);
    }
    assert_eq!(clut(0x1020), 0x010203);
    assert_eq!(clut(0x1021), 0x040506);
}

#[cfg(not(feature = "engine-crate"))]
#[test]
fn fbdump_writes_planes_and_screen() {
    let g = &live_gr2(Gr2Variant::Xz);
    let dir = std::env::temp_dir().join(format!("gr2_fbdump_test_{}", std::process::id()));
    let mut out = Vec::new();
    g.cmd_gr2(&["fbdump", dir.to_str().unwrap()], &mut out).unwrap();
    for f in ["screen.png", "rgb.png", "ci.png", "aux.png", "cid.png", "vram.bin", "z.bin"] {
        assert!(dir.join(f).exists(), "{f} missing: {}", String::from_utf8_lossy(&out));
    }
    assert_eq!(std::fs::metadata(dir.join("vram.bin")).unwrap().len(), (FB_W * 1024 * 4) as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 4Dwm minimized-window icon (IRIX 6.5.22 trace): an 85x67 8-bit tile,
/// 22 words per row, 1474 words (+ padding), drawn with TILE_FILL_RAGGED. A
/// 1024-word tile store lost every row past 46.
#[test]
fn ddx_tile_large_icon() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_TILE_BEGIN, 0x40);
    for v in [85, 67, 2, 0xd022] { data(g, v); }
    // Pixel (x, y) = y + 1 for x < 84; x = 84 (last pixel of the row) = 0xEE.
    let mut words = Vec::new();
    for y in 0..67u32 {
        for w in 0..22u32 {
            let mut v = 0;
            for k in 0..4 {
                let x = w * 4 + k;
                let p = if x == 84 { 0xee } else if x < 84 { y + 1 } else { 0 };
                v |= p << (24 - 8 * k);
            }
            words.push(v);
        }
    }
    words.resize(1480, 0);
    cmd(g, X2D_TILE_CHUNK_FIRST, words[0]);
    for &v in &words[1..] { data(g, v); }
    cmd(g, X2D_TILE_FILL_RAGGED, 0);
    for v in [40, 210, 16, 16, 295, 83] { data(g, v); }
    g.wait_idle();
    let px = |x: usize, y_x11: usize| g.vram()[(1023 - y_x11) * FB_W + x] & 0xff;
    assert_eq!(px(210, 16), 1, "first row");
    assert_eq!(px(250, 16 + 46), 47, "row 46");
    assert_eq!(px(250, 16 + 66), 67, "last row");
    assert_eq!(px(294, 16 + 66), 0xee, "last pixel of the last row");
}

/// Root window tile fill and xdm glyphs, replayed from an Xsgi trace.
#[test]
fn ddx_tile_root_and_mono_glyphs() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    // Tile: setup, one 8-word data chunk (4x4 of CI 0x10), fill the screen.
    cmd(g, X2D_TILE_BEGIN, 0x40);
    for v in [4, 4, 2, 0xd022] { data(g, v); }
    cmd(g, 318, 0x1010_1010);
    for v in [0x1010_1010, 0x1010_1010, 0x1010_1010, 0, 0, 0, 0] { data(g, v); }
    cmd(g, X2D_TILE_FILL, 0);
    for v in [0, 0, 0, 0, 1280, 1024] { data(g, v); }
    cmd(g, HQ_GL_FIN3, 0);
    g.wait_idle();
    let px = |x: usize, y_x11: usize| g.vram()[(1023 - y_x11) * FB_W + x] & 0xff_ffff;
    assert_eq!(px(0, 0), 0x10);
    assert_eq!(px(1279, 1023), 0x10);
    assert_eq!(px(640, 512), 0x10);

    // Glyph: BITMAP_12W at (0x217, 0x114), 16x16, fg 0x12 (from the trace;
    // Xsgi's mono image draw writes ROP fg and 0x138 with the same pixel).
    cmd(g, X2D_FG_ALU, 0x12);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_BIT_ONE_COLOR, 0x12);
    cmd(g, X2D_BITMAP_BLOCK_B, 0x217);
    for v in [0x114, 0x10, 0x10, 0x03fc079e, 0x1f0f3e0f, 0x3e1f7c1f, 0x7c3efcfc,
              0xffe0fc00, 0xf800f800, 0xfc0c7c38, 0x3ff00fc0] {
        data(g, v);
    }
    g.wait_idle();
    // Row 0 = 0x03fc: pixels 6..13 set.
    let row0: Vec<usize> = (0..16).filter(|&x| px(0x217 + x, 0x114) == 0x12).collect();
    assert_eq!(row0, (6..14).collect::<Vec<_>>());
    // Row 1 = 0x079e: 0000 0111 1001 1110.
    let row1: Vec<usize> = (0..16).filter(|&x| px(0x217 + x, 0x115) == 0x12).collect();
    assert_eq!(row1, vec![5, 6, 7, 8, 11, 12, 13, 14]);
    // Zero bits leave the background (transparent).
    assert_eq!(px(0x217, 0x114), 0x10);
}

/// PUT_IMAGE as Xsgi's image draw sends it (8-bit pixels, padding words), and
/// SCREEN_COPY in X coordinates.
#[test]
fn ddx_draw_image_and_copy_rect() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    // 6x2 image at (100, 50), skip 1: rows are 2 words (pixels 1..6 used).
    cmd(g, X2D_PUT_IMAGE, 100);
    for v in [50, 6, 2, 2, 2, 1] { data(g, v); }
    for v in [0x00010203u32, 0x04050600, 0x00111213, 0x14151600, 0xdeadbeef, 0xdeadbeef] {
        data(g, v);
    }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    let px = |x: usize, y_x11: usize| g.vram()[(1023 - y_x11) * FB_W + x] & 0xff_ffff;
    let row0: Vec<u32> = (100..106).map(|x| px(x, 50)).collect();
    let row1: Vec<u32> = (100..106).map(|x| px(x, 51)).collect();
    assert_eq!(row0, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(row1, vec![0x11, 0x12, 0x13, 0x14, 0x15, 0x16]);
    assert_eq!(px(106, 50), 0, "padding words are not drawn");

    // Copy that image 10 px right, 20 px down.
    cmd(g, X2D_SCREEN_COPY, 0);
    for v in [0, 100, 50, 6, 2, 110, 70] { data(g, v); }
    g.wait_idle();
    let copied: Vec<u32> = (110..116).map(|x| px(x, 71)).collect();
    assert_eq!(copied, vec![0x11, 0x12, 0x13, 0x14, 0x15, 0x16]);
}

/// Slot 303 as the X driver sends it: token 0, an (x, y) pair per point in X's top-down y,
/// closed by 490. Each pair is one foreground pixel; the line clip box is not applied, and a
/// pair off the screen is dropped as it is (not clamped, not masked to 11 bits).
#[test]
fn ddx_point_list_draws_one_pixel_per_pair() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 7);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_LINE_BOUNDS, 0);
    for v in [0x1ff, 0, 0x3ff] { data(g, v); }
    cmd(g, X2D_POINT_LIST, 0);
    let on = [(0x30, 0x40), (0x31, 0x41), (0x300, 0x50)];
    let off = [(0x500, 0x10), (0x20, 0x400), (-5, 0x60), (0x70, -5), (0x805, 0x61), (0x62, 0x805)];
    for (x, y) in on.into_iter().chain(off) { data(g, x as u32); data(g, y as u32); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    let px = |x: usize, y: usize| g.vram()[(1023 - y) * FB_W + x] & 0xff_ffff;
    for (x, y) in on { assert_eq!(px(x as usize, y as usize), 7, "({x:#x}, {y:#x})"); }
    let lit = (0..FB_W).flat_map(|x| (0..1024).map(move |y| (x, y))).filter(|&(x, y)| px(x, y) != 0).count();
    assert_eq!(lit, on.len(), "one pixel per on-screen pair, none for the others");
}

/// Terminal glyphs, spans, lines and stipples as Xsgi sends them (trace
/// replays), plus overlay composition through the aux CLUT block.
#[test]
fn ddx_glyphs_lines_spans_stipples() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 7);
    for v in [0xff, 3, 0] { data(g, v); }
    let px = |x: i32, y: i32| g.vram()[(1023 - y) as usize * FB_W + x as usize] & 0xff_ffff;

    // GLYPH_12W from an xterm trace: 16-wide cell, 15 rows, 8 data words.
    cmd(g, X2D_BIT_ONE_COLOR, 7);
    cmd(g, X2D_GLYPH_NARROW, 0x27);
    for v in [0xa7, 0x10, 0xf, 0x387c, 0x10421042, 0x10421042, 0x107c1048,
              0x10441042, 0x38420000, 0, 0] {
        data(g, v);
    }
    g.wait_idle();
    // Row 1 (low half of word 0) = 0x387c: 0011 1000 0111 1100.
    let row1: Vec<i32> = (0..16).filter(|&x| px(0x27 + x, 0xa8) == 7).collect();
    assert_eq!(row1, vec![2, 3, 4, 9, 10, 11, 12, 13]);
    assert!((0..16).all(|x| px(0x27 + x, 0xa7) == 0), "row 0 is blank");

    // SPAN_LIST: (x, y, w) triples, padded with (1280, 1024, 1).
    cmd(g, X2D_SPAN_LIST, 0);
    for v in [0x15, 0x300, 9, 0x16, 0x301, 8, 1280, 1024, 1] { data(g, v); }
    // Polyline from a trace: (0x11,0x3ee)->(0x11,0x3e0)->(0x22,0x3e0).
    cmd(g, X2D_LINE_BOUNDS, 0);
    for v in [0x7ff, 0, 0x3ff] { data(g, v); }
    cmd(g, X2D_PATH_POINTS, 0);
    for v in [0x11, 0x3ee, 0x11, 0x3e0, 0x22, 0x3e0] { data(g, v); }
    // Segments with sentinel padding.
    cmd(g, X2D_SEGMENT_LIST, 0);
    for v in [0x100, 0x80, 0x110, 0x80, 1280, 1024, 1280, 1024] { data(g, v); }
    // Points (xlock pop's 2x2 sparks), clipped to x <= 0x1ff, padded.
    cmd(g, X2D_LINE_BOUNDS, 0);
    for v in [0x1ff, 0, 0x3ff] { data(g, v); }
    cmd(g, X2D_DOT_LIST, 0);
    for v in [0x30, 0x40, 0x31, 0x40, 0x20c, 0x1a5, 1280, 1024] { data(g, v); }
    cmd(g, X2D_LINE_BOUNDS, 0);
    for v in [0x7ff, 0, 0x3ff] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    assert_eq!((px(0x30, 0x40), px(0x31, 0x40), px(0x32, 0x40)), (7, 7, 0), "points");
    assert_eq!(px(0x20c, 0x1a5), 0, "point outside the clip");
    assert_eq!((px(0x15, 0x300), px(0x1d, 0x300), px(0x1e, 0x300)), (7, 7, 0));
    assert_eq!(px(0x16, 0x301), 7);
    assert!((0x3e0..=0x3ee).all(|y| px(0x11, y) == 7), "vertical run");
    // The final point is not drawn (Xsgi's line draw adds an (x + 1) point itself
    // when the cap style wants the end pixel).
    assert!((0x11..0x22).all(|x| px(x, 0x3e0) == 7), "horizontal run");
    assert_eq!(px(0x22, 0x3e0), 0, "polyline end point not drawn");
    assert!((0x100..=0x110).all(|x| px(x, 0x80) == 7), "segment inclusive");
    assert_eq!(px(0x111, 0x80), 0);

    // Opaque 50% stipple (tile format 3, 32x2 of 0xaaaaaaaa/0x55555555).
    cmd(g, X2D_TILE_BEGIN, 8);
    for v in [32, 2, 3, 0xd022] { data(g, v); }
    cmd(g, 318, 0xaaaa_aaaa);
    data(g, 0x5555_5555);
    cmd(g, X2D_FG_ALU, 0x13);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_BIT_ONE_COLOR, 0x13);
    cmd(g, X2D_BIT_ZERO_COLOR, 0x14);
    cmd(g, X2D_STIPPLE_OPAQUE, 1);
    cmd(g, X2D_STIPPLED_BOX, 0);
    for v in [0, 200, 0, 300, 204, 302] { data(g, v); }
    g.wait_idle();
    let row: Vec<u32> = (200..204).map(|x| px(x, 300)).collect();
    assert_eq!(row, vec![0x13, 0x14, 0x13, 0x14]);
    let row2: Vec<u32> = (200..204).map(|x| px(x, 301)).collect();
    assert_eq!(row2, vec![0x14, 0x13, 0x14, 0x13]);

    // Overlay composition: aux value 5 under a mode with OLAYEN 0xF and
    // AUX_PG 4 shows CLUT[0x1C45].
    let r = g.regs();
    let mut xm: super::xmap5::Xmap5 = unsafe { std::mem::zeroed() };
    xm.clut[0x1c45] = 0x123456;
    xm.clut[0x1105] = 0x654321;
    let rgb = super::gr2comp::pixel_rgb(0x0500_0005, 0x8af0_0800, &xm);
    assert_eq!(rgb, 0x123456);
    let rgb = super::gr2comp::pixel_rgb(0x0000_0005, 0x8af0_0800, &xm);
    assert_eq!(rgb, 0x654321, "no aux: 8-bit CI on page 17");
    let _ = r;
}

/// xterm image text (captured trace): the text box is
/// filled with the ROP fg (the GC background, 0x23), then 0x138 = 0x34 (text
/// colour) and 0x137 = 0x23; glyph bits must come out in 0x34.
#[test]
fn xterm_image_text_uses_color_on() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0x23);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_FILL_BOXES, 0);
    for v in [39, 167, 119, 182] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0x23);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_BIT_ONE_COLOR, 0x34);
    cmd(g, X2D_BIT_ZERO_COLOR, 0x23);
    cmd(g, X2D_GLYPH_NARROW, 0x27);
    for v in [0xa7, 0x10, 0xf, 0x387c, 0x10421042, 0x10421042, 0x107c1048,
              0x10441042, 0x38420000, 0, 0] {
        data(g, v);
    }
    g.wait_idle();
    let px = |x: i32, y: i32| g.vram()[(1023 - y) as usize * FB_W + x as usize] & 0xff_ffff;
    assert_eq!(px(0x27 + 2, 0xa8), 0x34, "glyph bit in text colour");
    assert_eq!(px(0x27 + 5, 0xa8), 0x23, "clear bit keeps the box colour");
}

/// 4Dwm menu text (trace): tile fills in the 2-bit overlay. TILE_FILL words
/// are interleaved (origin x, x1, origin y, y1, x2, y2), and tile pixels must
/// land in the aux planes, not the colour planes.
#[test]
fn overlay_tile_rect_menu_text() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    // Menu body: overlay value 1 over (32,32)-(178,256).
    cmd(g, X2D_PLANE_SELECT, 0xb);
    cmd(g, X2D_AUX_PLANE_MASK, 3);
    cmd(g, X2D_FG_ALU, 1);
    for v in [0, 3, 1] { data(g, v); }
    cmd(g, X2D_FILL_BOXES, 0);
    for v in [32, 32, 178, 256] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    // Text: 16x16 8-bit tile of alternating 1/2 columns (row-invariant).
    cmd(g, X2D_PLANE_SELECT, 0x100b);
    cmd(g, X2D_AUX_PLANE_MASK, 3);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0, 3, 1] { data(g, v); }
    cmd(g, X2D_TILE_BEGIN, 0x40);
    for v in [16, 16, 2, 0xd022] { data(g, v); }
    cmd(g, 315, 0x0102_0102);
    for _ in 1..64 { data(g, 0x0102_0102); }
    cmd(g, X2D_TILE_FILL, 0);
    for v in [0x20, 0x2e, 0x20, 0x29, 0x34, 0x2a] { data(g, v); }
    g.wait_idle();
    let aux = |x: i32, y: i32| (g.vram()[(1023 - y) as usize * FB_W + x as usize] >> 24) & 0xf;
    let colour = |x: i32, y: i32| g.vram()[(1023 - y) as usize * FB_W + x as usize] & 0xff_ffff;
    // Box (46,41)-(52,42), tile origin x = 32: pixel 46 -> tile column 14 -> 1.
    let row: Vec<u32> = (45..53).map(|x| aux(x, 41)).collect();
    assert_eq!(row, vec![1, 1, 2, 1, 2, 1, 2, 1]);
    assert_eq!(aux(46, 42), 1, "y2 exclusive: menu body untouched");
    assert_eq!(aux(100, 41), 1, "outside the box: menu body untouched");
    assert_eq!(colour(46, 41), 0, "colour planes untouched in overlay mode");
}

/// Host-to-screen pixel DMA as the kernel drives it (xsetmon trace):
/// fin2 = 0; fifo\[0x147\] = x; fifo\[0\] = y, width, height, words/row, flag, 0;
/// pixel words through HQ2_GEDMA; then FIN2.
#[test]
fn kernel_pixel_dma_write_sets_fin2() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    w32(g, 0x6a04c, 0); // fin2 = 0
    cmd(g, PIXDMA_TO_SCREEN, 38);
    for v in [730, 8, 2, 2, 0, 0] {
        w32(g, 0x40000, v); // FIFO index 0
    }
    let gedma = |v: u32| w32(g, 0x6a068, v);
    gedma(0x0102_0304);
    gedma(0x0506_0708);
    gedma(0x1112_1314);
    g.wait_idle();
    assert_eq!(r32(g, 0x6a040) & 2, 0, "FIN2 before the last row");
    gedma(0x1516_1718);
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 2 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN2 never set");
    }
    let px = |x: usize, y: usize| g.vram()[(1023 - y) * FB_W + x] & 0xff_ffff;
    let r0: Vec<u32> = (38..46).map(|x| px(x, 730)).collect();
    let r1: Vec<u32> = (38..46).map(|x| px(x, 731)).collect();
    assert_eq!(r0, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(r1, vec![0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18]);
}

/// Screen-to-host readback as Xsgi's image read drives it (6.5.22 xdm
/// hang): 0x6b000 = 0; PIXEL_LAYOUT [format, offset]; IMAGE_TO_SHRAM words/row;
/// DATA x, y, w, rows; poll FIN3; read packed rows from shram 0x6C00.
#[test]
fn ddx_read_image_packs_shram_and_sets_fin3() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_PUT_IMAGE, 100);
    for v in [50, 6, 2, 2, 2, 0] { data(g, v); }
    for v in [0x01020304u32, 0x05060000, 0x11121314, 0x15160000, 0xdeadbeef, 0xdeadbeef] {
        data(g, v);
    }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    // 8-bit, first pixel in byte 1: rows are ceil((1 + 6) / 4) = 2 words.
    w32(g, 0x6b000, 0);
    cmd(g, X2D_PIXEL_LAYOUT, 2);
    data(g, 1);
    cmd(g, X2D_IMAGE_TO_SHRAM, 2);
    for v in [100, 50, 6, 2] { data(g, v); }
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    let sh: Vec<u32> = (0..4).map(|i| r32(g, ((READ_IMAGE_SHRAM + i) * 4) as u32)).collect();
    assert_eq!(sh, vec![0x0001_0203, 0x0405_0600, 0x0011_1213, 0x1415_1600]);
}

/// Icon halftones (6.5.22 login): STIPPLE_SPANS streams (x, y, w, pattern)
/// with the pattern MSB at pixel x; transparent unless STIPPLE_OPAQUE = 1.
#[test]
fn ddx_stippled_spans() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_BIT_ONE_COLOR, 7);
    cmd(g, X2D_STIPPLE_OPAQUE, 0);
    cmd(g, X2D_STIPPLE_SPANS_32, 0);
    for v in [0x182, 0x108, 4, 0xaaaaaaaa, 0x180, 0x109, 40, 0x55555555] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    let px = |x: usize, y: usize| g.vram()[(1023 - y) * FB_W + x] & 0xff_ffff;
    let r0: Vec<u32> = (0x182..0x187).map(|x| px(x, 0x108)).collect();
    assert_eq!(r0, vec![7, 0, 7, 0, 0], "w=4, MSB first");
    // 40 wide: the pattern repeats past 32 pixels.
    assert_eq!((px(0x180, 0x109), px(0x181, 0x109)), (0, 7));
    assert_eq!((px(0x180 + 32, 0x109), px(0x181 + 32, 0x109)), (0, 7));
    assert_eq!(px(0x180 + 40, 0x109), 0);

    // Opaque: clear bits get BIT_ZERO_COLOR.
    cmd(g, X2D_BIT_ZERO_COLOR, 3);
    cmd(g, X2D_STIPPLE_OPAQUE, 1);
    cmd(g, X2D_STIPPLE_SPANS_NARROW, 0);
    for v in [10, 20, 4, 0xa0000000] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    let r: Vec<u32> = (10..15).map(|x| px(x, 20)).collect();
    assert_eq!(r, vec![7, 3, 7, 3, 0]);
}

/// 4Dwm move frame (6.5.22 trace): one LINE_QUADS streams every side of the
/// rectangle, padded with x = 1280 quads, then PRIM_TERMINATOR.
#[test]
fn ddx_line_seg_streams_whole_frame() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x100b);
    cmd(g, X2D_AUX_PLANE_MASK, 3);
    cmd(g, X2D_FG_ALU, 1);
    for v in [0, 3, 1] { data(g, v); }
    cmd(g, X2D_LINE_STYLE, 0xa);
    cmd(g, X2D_LINE_BOUNDS, 0);
    for v in [0x4ff, 0, 0x3ff] { data(g, v); }
    cmd(g, X2D_LINE_QUADS, 0);
    for v in [150, 71, 844, 71, 844, 71, 844, 725, 844, 725, 150, 725, 150, 725, 150, 71,
              1280, 0, 1280, 0] {
        data(g, v);
    }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    let aux = |x: usize, y: usize| (g.vram()[(1023 - y) * FB_W + x] >> 24) & 3;
    assert_eq!(aux(500, 71), 1, "top");
    assert_eq!(aux(844, 400), 1, "right");
    assert_eq!(aux(500, 725), 1, "bottom");
    assert_eq!(aux(150, 400), 1, "left");
    assert_eq!(aux(500, 400), 0, "inside untouched");
    assert_eq!(aux(1279, 0), 0, "padding not drawn");
}

/// OpenGL glFinish (libglcore EXPRESS Finish): the readback trigger (FIFO 0xa3)
/// = 0, spin on version bit 0, ack at the FIN3 port. The 6.5.22 screen saver
/// hung here.
#[test]
fn readback_kick_sets_fin3() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    w32(g, 0x6b000, 0);
    cmd(g, CMD_SWAP_WAIT, 0);
    cmd(g, CMD_READBACK_KICK, 0);
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    w32(g, 0x6b000, 0);
    assert_eq!(r32(g, 0x6a040) & 1, 0);
}

/// IRIX 4.0.5 IRIS GL finish (pandora, the xdm login): FIFO 0xa4 = 0, spin
/// on version bit 0, ack at the FIN3 port.
#[test]
fn irisgl_405_finish_sets_fin3() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    start_405(g);
    w32(g, 0x6b000, 0);
    cmd(g, IRISGL_405_FINISH, 0);
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    w32(g, 0x6b000, 0);
    assert_eq!(r32(g, 0x6a040) & 1, 0);
}

/// OpenGL: glprim's default run (6.5.22 trace): window at (64, 660) GL,
/// 400x300; glOrtho(0, 400, 0, 300); flat shading; clear to pink; one
/// GL_TRIANGLES triangle (80,60) (320,60) (200,240) coloured R, G, B.
fn glprim_triangle(g: &Gr2, smooth: bool) {
    let fl = |v: f32| v.to_bits();
    // Kernel context restore: window rectangle.
    cmd(g, 0x1e5, 64);
    for v in [660, 400, 300, 0x10, 0, 1, (463 << 11) | 64, (959 << 10) | 660, 0, 0, 0, 0, 0, 0] { data(g, v); }
    cmd(g, 0x03b, fl(1.0));
    for v in [0.0f32, 399.0, 0.0, 299.0, 1073741823.0, 1073741823.0] { data(g, fl(v)); }
    cmd(g, 0x03c, 0);
    for v in [0, 0x7ff, 0x7ff] { data(g, v); }
    let ortho = [2.0 / 400.0, 0., 0., 0., 0., 2.0 / 300.0, 0., 0., 0., 0., -1., 0., -1., -1., 0., 1.];
    for v in ortho { cmd(g, 0x038, fl(v)); }
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x013, smooth as u32);
    cmd(g, 0x104, fl(1.0));
    for v in [0.5f32, 0.75, 1.0] { data(g, fl(v)); }
    cmd(g, 0x0a3, 0);
    cmd(g, 0x0f0, 0);
    cmd(g, 0x4f2, 0);
    for (c, v) in [([1.0f32, 0., 0.], [80.0f32, 60., 0.]), ([0., 1., 0.], [320., 60., 0.]), ([0., 0., 1.], [200., 240., 0.])] {
        for x in c { cmd(g, 0x1982, fl(x)); }
        for x in v { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0f1, 0);
    cmd(g, 0x465, 0);
    cmd(g, 0x006, 0);
    cmd(g, 0x0a3, 0);
    g.wait_idle();
}

#[test]
fn gl_clear_and_flat_triangle() {
    let g = &live_gr2(Gr2Variant::Xz);
    glprim_triangle(g, false);
    let px = |x: i32, y: i32| g.vram()[((660 + y) as usize) * FB_W + (64 + x) as usize] & 0xff_ffff;
    // 0.75 is 192: the GE takes min(255, floor(v * 256)) (real Indy XZ).
    let pink = 0xff | (0x80 << 8) | (0xc0 << 16);
    assert_eq!(px(0, 0), pink, "clear fills the window");
    assert_eq!(px(399, 299), pink);
    assert_eq!(g.vram()[659 * FB_W + 64] & 0xff_ffff, 0, "below the window untouched");
    assert_eq!(g.vram()[660 * FB_W + 63] & 0xff_ffff, 0, "left of the window untouched");
    // Flat: provoking vertex = last (blue).
    assert_eq!(px(200, 120), 0xff << 16, "triangle interior is blue");
    assert_eq!(px(80, 60), 0xff << 16, "bottom-left corner pixel is in");
    assert_eq!(px(79, 60), pink, "left of the corner is out");
    assert_eq!(px(200, 241), pink, "above the apex is out");
    assert_eq!(px(200, 59), pink, "below the base is out");
}

#[test]
fn gl_smooth_triangle_interpolates() {
    let g = &live_gr2(Gr2Variant::Xz);
    glprim_triangle(g, true);
    let px = |x: i32, y: i32| g.vram()[((660 + y) as usize) * FB_W + (64 + x) as usize] & 0xff_ffff;
    // Near the red vertex mostly red, near green mostly green, centroid grey-ish.
    let c = |p: u32| (p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff);
    let (r, g_, b) = c(px(82, 61));
    assert!(r > 230 && g_ < 25 && b < 25, "near red vertex: {:?}", (r, g_, b));
    let (r, g_, b) = c(px(317, 61));
    assert!(g_ > 230 && r < 25 && b < 25, "near green vertex: {:?}", (r, g_, b));
    let (r, g_, b) = c(px(200, 120));
    assert!((70..100).contains(&r) && (70..100).contains(&g_) && (70..100).contains(&b), "centroid: {:?}", (r, g_, b));
    // Colour iterators are left at zero for later FLAT_5 spans.
    assert_eq!(g.re3_reg(super::re3::RE3_RED_STEP), 0);
}

/// Window + ortho setup shared by the GL state tests (400x300 at 64, 660).
fn gl_setup_window(g: &Gr2) {
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x1e5, 64);
    for v in [660, 400, 300, 0x10, 0, 1, (463 << 11) | 64, (959 << 10) | 660, 0, 0, 0, 0, 0, 0] { data(g, v); }
    cmd(g, 0x03b, fl(1.0));
    for v in [0.0f32, 399.0, 0.0, 299.0, 1073741823.0, 1073741823.0] { data(g, fl(v)); }
    for v in [2.0 / 400.0, 0., 0., 0., 0., 2.0 / 300.0, 0., 0., 0., 0., -1., 0., -1., -1., 0., 1.0f32] { cmd(g, 0x038, fl(v)); }
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x013, 0);
}

fn gl_px(g: &Gr2, x: i32, y: i32) -> u32 {
    g.vram()[((660 + y) as usize) * FB_W + (64 + x) as usize] & 0xff_ffff
}

/// Triangle (80,60) (320,60) (200,240), CCW in window space; colours from
/// the IDX_INT_SOURCE (integer, 0..255) colour port as glColor3ub sends them.
fn gl_ccw_triangle_ub(g: &Gr2) {
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x0f0, 0);
    cmd(g, 0x4f2, 0);
    for (c, v) in [([255u32, 0, 0], [80.0f32, 60.]), ([0, 255, 0], [320., 60.]), ([0, 0, 255], [200., 240.])] {
        for x in c { cmd(g, 0x5982, x); }
        for x in v { cmd(g, 0x1263, fl(x)); } // V2|IDX_VERTEX_CONSUME vertex
    }
    cmd(g, 0x0f1, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
}

#[test]
fn gl_integer_colours_and_culling() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    gl_ccw_triangle_ub(g);
    assert_eq!(gl_px(g, 200, 120), 0xff << 16, "IDX_INT_SOURCE 255 = full intensity (flat: blue)");
    // Cull back faces: a CCW triangle is front-facing, still drawn.
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x104, fl(0.0));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    cmd(g, 0x01b, 0);
    cmd(g, 0x01c, 1);
    gl_ccw_triangle_ub(g);
    assert_eq!(gl_px(g, 200, 120), 0xff << 16, "cull back keeps a CCW front face");
    // Cull front: culled.
    cmd(g, 0x104, fl(0.0));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    cmd(g, 0x01b, 1);
    cmd(g, 0x01c, 0);
    gl_ccw_triangle_ub(g);
    assert_eq!(gl_px(g, 200, 120), 0, "cull front removes it");
    // Front face CW + cull back: the CCW triangle is now a back face.
    cmd(g, 0x108, 0);
    cmd(g, 0x01b, 0);
    cmd(g, 0x01c, 1);
    gl_ccw_triangle_ub(g);
    assert_eq!(gl_px(g, 200, 120), 0, "CW front face: CCW triangle culled as back");
}

#[test]
fn gl_polygon_mode_line_outlines_quads() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x0e2, 3); // GL_LINE
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for v in [[80.0f32, 60.], [320., 60.], [320., 240.], [80., 240.]] {
        for x in [1.0f32, 1.0, 0.0] { cmd(g, 0x1982, fl(x)); }
        for x in v { cmd(g, 0x1263, fl(x)); }
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    let yellow = 0xffff;
    assert_eq!(gl_px(g, 200, 60), yellow, "bottom edge");
    assert_eq!(gl_px(g, 320, 150), yellow, "right edge");
    assert_eq!(gl_px(g, 200, 240), yellow, "top edge");
    assert_eq!(gl_px(g, 80, 150), yellow, "left edge");
    assert_eq!(gl_px(g, 200, 150), 0, "interior not filled, no diagonal");
}

#[test]
fn gl_edge_flag_suppresses_polygon_mode_edges() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x0e2, 3);
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for (i, v) in [[80.0f32, 60.], [320., 60.], [320., 240.], [80., 240.]].into_iter().enumerate() {
        cmd(g, 0x0f6, u32::from(i != 0));
        for x in [1.0f32, 1.0, 0.0] {
            cmd(g, 0x1982, fl(x));
        }
        for x in v {
            cmd(g, 0x1263, fl(x));
        }
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 200, 60), 0, "disabled bottom edge");
    assert_eq!(gl_px(g, 320, 150), 0xffff, "right edge");
    assert_eq!(gl_px(g, 200, 240), 0xffff, "top edge");
    assert_eq!(gl_px(g, 80, 150), 0xffff, "left edge");
}

/// 12-bit RGB double-buffered visual: MakeCurrent mode 2, write masks per
/// swap state; pixels are 4:4:4 (R low) in the selected 12-bit buffer.
#[test]
fn gl_rgb12_double_buffer() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x004, 2);
    cmd(g, 0x10b, 0x00fff000); // swap state 0: back = buffer 1 (23:12)
    cmd(g, 0x10b, 0x00000fff);
    cmd(g, 0x104, fl(1.0));
    for v in [0.5f32, 0.75, 1.0] { data(g, fl(v)); }
    g.wait_idle();
    let pink12 = 0xf | (0x8 << 4) | (0xc << 8); // 0.75 -> 192 -> 0xc
    assert_eq!(gl_px(g, 10, 10), pink12 << 12, "clear goes to buffer 1 only");
    cmd(g, 0x1e7, 1); // swap: state 1, back = buffer 0
    gl_ccw_triangle_ub(g);
    assert_eq!(gl_px(g, 200, 120), (pink12 << 12) | (0xf << 8), "blue into buffer 0, buffer 1 kept");
    // 2D afterwards is back to native packing.
    assert_eq!(g.re3_ctx_pixfmt(), 0);
}

/// 12-bit RGB with GL_DITHER: RE3 dithers 8 -> 4 bits with the REX3 4x4
/// Bayer matrix; without it the value is truncated.
#[test]
fn gl_rgb12_dither() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x004, 2);
    cmd(g, 0x10b, 0x00000fff);
    cmd(g, 0x10b, 0x00000fff);
    let red_levels = |g: &Gr2| -> std::collections::BTreeSet<u32> {
        let mut set = std::collections::BTreeSet::new();
        for y in 10..14 {
            for x in 10..14 {
                set.insert(gl_px(g, x, y) & 0xf);
            }
        }
        set
    };
    // 0.53 * 255 = 135 = 7.94 * 17: truncates to level 8 (135 >> 4),
    // dithers between levels 7 and 8 (REX3 scaling, x15/255).
    cmd(g, 0x011, 0);
    cmd(g, 0x104, fl(0.53));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(red_levels(g).into_iter().collect::<Vec<_>>(), vec![8], "no dither: truncated");
    cmd(g, 0x011, 1);
    cmd(g, 0x104, fl(0.53));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(red_levels(g).into_iter().collect::<Vec<_>>(), vec![7, 8], "dither mixes adjacent levels");
    assert_eq!(g.re3_reg(super::re3::RE3_DITHER_ON), 0, "2D sees dithering off afterwards");
}

/// Polygon stipple is window-aligned: row (y - window y0) mod 32 from the
/// bottom, bit 31 = window x mod 32 == 0. Pattern: row 0 solid, other rows
/// only their leftmost pixel. Window origin (64, 660): 660 mod 32 = 20, so
/// window alignment and screen alignment differ.
#[test]
fn gl_polygon_stipple_window_aligned() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x104, fl(0.0));
    for v in [0.0f32, 0.0, 0.0] { data(g, fl(v)); }
    // GL mask rows -> the hardware layout libglcore's stipple conversion
    // sends: word i = left halves of rows 30-2i (high) and 31-2i (low),
    // word 16+i = right halves.
    let row = |r: usize| -> u32 { if r == 0 { 0xffff_ffff } else { 0x8000_0000 } };
    cmd(g, 0x01f, 1);
    for i in 0..16 { data(g, (row(30 - 2 * i) & 0xffff_0000) | (row(31 - 2 * i) >> 16)); }
    for i in 0..16 { data(g, (row(30 - 2 * i) << 16) | (row(31 - 2 * i) & 0xffff)); }
    for smooth in [0u32, 1] {
        cmd(g, 0x013, smooth);
        cmd(g, 0x0f3, 0);
        cmd(g, 0x4f5, 0);
        for v in [[0.0f32, 0.], [400., 0.], [400., 300.], [0., 300.]] {
            for x in [1.0f32, 1.0, 1.0] { cmd(g, 0x1982, fl(x)); }
            for x in v { cmd(g, 0x1263, fl(x)); }
        }
        cmd(g, 0x0f4, 0);
        cmd(g, 0x465, 0);
        g.wait_idle();
        let white = 0xff_ffff;
        assert_eq!(gl_px(g, 5, 0), white, "row 0 is solid (smooth={smooth})");
        assert_eq!(gl_px(g, 5, 32), white, "row 32 repeats row 0");
        assert_eq!(gl_px(g, 0, 1), white, "row 1: leftmost pixel of the window");
        assert_eq!(gl_px(g, 32, 1), white, "... and every 32nd");
        assert_eq!(gl_px(g, 1, 1), 0, "row 1: other pixels masked");
        assert_eq!(gl_px(g, 31, 1), 0);
    }
    cmd(g, 0x01e, 0);
    g.wait_idle();
}

/// Window + ortho(0..400, 0..300, -1..1) with a depth range of `zbits`
/// (viewport zscale = zcenter = (2^zbits - 1) / 2), as libglcore sends it.
fn gl_setup_window_z(g: &Gr2, zbits: u32) {
    let fl = |v: f32| v.to_bits();
    gl_setup_window(g);
    let zs = ((1u32 << zbits) - 1) as f32 / 2.0;
    cmd(g, 0x03b, fl(1.0));
    for v in [0.0f32, 399.0, 0.0, 299.0, zs, zs] { data(g, fl(v)); }
}

fn gl_quad3(g: &Gr2, c: [f32; 3], v: [[f32; 3]; 4]) {
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for p in v {
        for x in c { cmd(g, 0x1982, fl(x)); }
        for x in p { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
}

/// glprim --scene depth (6.5.22 trace values): 24-bit Z visual (23-bit
/// range), GL_LESS, CZClear to depth 0x7FFFFF; red triangle at z = 0, blue
/// band from z -0.5 (far) on the left to +0.5 (near) on the right.
#[test]
fn gl_depth_test_less() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window_z(g, 23);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x014, 1);
    cmd(g, 0x024, 1);
    cmd(g, 0x00a, 0x7fffff);
    cmd(g, 0x0a0, fl(1.0));
    for v in [fl(0.5), fl(0.75), 0, 0x7fffff, 0xffff_ffff] { data(g, v); }
    cmd(g, 0x0f0, 0);
    cmd(g, 0x4f2, 0);
    for p in [[120.0f32, 30., 0.], [280., 30., 0.], [200., 270., 0.]] {
        for x in [1.0f32, 0., 0.] { cmd(g, 0x1982, fl(x)); }
        for x in p { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0f1, 0);
    cmd(g, 0x465, 0);
    gl_quad3(g, [0., 0., 1.], [[40., 120., -0.5], [360., 120., 0.5], [360., 180., 0.5], [40., 180., -0.5]]);
    g.wait_idle();
    let (red, blue) = (0xff, 0xff << 16);
    assert_eq!(gl_px(g, 170, 150), red, "band behind the triangle on the left");
    assert_eq!(gl_px(g, 230, 150), blue, "band in front on the right");
    assert_eq!(gl_px(g, 100, 150), blue, "band outside the triangle");
    assert_eq!(gl_px(g, 200, 60), red, "triangle below the band");
    assert_eq!(g.re3_zctl(), 0, "Z control reset for 2D");
}

/// Software spans (blast trace): 0x029 = x + 6144, dx, y + 6144, dy, z, dz;
/// then one packed colour (IDX_INT_SOURCE|CP, 0xAABBGGRR) per pixel on 0x02A. iris models
/// 0x026 alone (IRIS GL's alpha function) as SRC_ALPHA blending, so alpha-0 pixels vanish.
#[test]
fn gl_software_span_packed() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x104, fl(0.0));
    for v in [0.0f32, 1.0, 1.0] { data(g, fl(v)); }
    for v in [0u32, 1, 0] { cmd(g, 0x025, v); }
    cmd(g, 0x026, 1);
    for v in [6144.0 + 10.0, 1.0, 6144.0 + 20.0, 0.0, 0.0, 0.0f32] { cmd(g, 0x029, fl(v)); }
    for c in [0xff00_00ffu32, 0x0000_ff00, 0xff00_ff00] { cmd(g, 0x682a, c); }
    // Vertical span on 0x02C.
    for v in [6144.0 + 30.0, 0.0, 6144.0 + 40.0, 1.0, 0.0, 0.0f32] { cmd(g, 0x029, fl(v)); }
    for _ in 0..3 { cmd(g, 0x682c, 0xffff_ffff); }
    g.wait_idle();
    assert_eq!(gl_px(g, 10, 20), 0xff, "opaque red");
    assert_eq!(gl_px(g, 11, 20), 0x00ff_0000, "alpha 0: background (blue) kept");
    assert_eq!(gl_px(g, 12, 20), 0x00ff00, "opaque green");
    assert_eq!(gl_px(g, 30, 42), 0xff_ffff, "vertical span, third pixel");
    assert_eq!(gl_px(g, 31, 40), 0x00ff_0000, "vertical span does not step x");
}

/// Per-context GL state through kernel memory, the way Gr2PcxSwap drives it
/// (IRIX 6.5.22, amesh after blast): GE_CTX_SWITCH (0x1F0) = context id; DATA
/// state (0 = new), mode. The microcode reports the outgoing context's image
/// size in shram word 0x302 and its owner in 0x303; 0x1E1 hands the image
/// out on HQ2_GEDMA reads; 0x1E2 = word count takes it back on HQ2_GEDMA
/// writes when the context returns with state 2. A new context starts from
/// the defaults (IRIS GL winopen never turns lighting off).
#[test]
fn gl_context_switch_through_kernel_memory() {
    let g = &live_gr2(Gr2Variant::Xz);
    let fl = |v: f32| v.to_bits();
    let switch = |g: &Gr2, id: u32, state: u32| {
        cmd(g, 0x1f0, id);
        data(g, state);
        data(g, 0);
        g.wait_idle();
    };
    let tri = |g: &Gr2| {
        cmd(g, 0x0f0, 0);
        cmd(g, 0x4f2, 0);
        for p in [[80.0f32, 60.], [320., 60.], [200., 240.]] {
            cmd(g, 0x6913, 0x0000_ff00); // IRIS GL cpack green
            // A normal after the colour, or LMC_COLOR leaves it unlit.
            for n in [0.0f32, 0.0, 1.0] { cmd(g, 0x035, fl(n)); }
            for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
        }
        cmd(g, 0x0f1, 0);
        cmd(g, 0x465, 0);
        g.wait_idle();
    };
    // Context A (id 0x74) turns lighting on with a black material.
    switch(g, 0x74, 0);
    assert_eq!(r32(g, 0xc08), 0, "first context: nothing to save");
    gl_setup_window(g);
    for t in [0x076u32, 0x078, 0x07c] { for _ in 0..3 { cmd(g, t, fl(0.0)); } }
    for v in [0.0f32, 0.0, 0.0, 1.0] { cmd(g, 0x07a, fl(v)); }
    cmd(g, 0x0db, 0);
    data(g, 1);
    tri(g);
    assert_eq!(gl_px(g, 200, 100), 0, "context A: lit, black material");

    // New context B (0xe8): A's image is offered for saving.
    switch(g, 0xe8, 0);
    let words = r32(g, 0xc08);
    assert_eq!(words as usize, hq2::CX_WORDS, "SHRAM_CTX_WORDS = image words");
    eprintln!("GL context image: {words} words ({} bytes)", words * 4);
    assert_eq!(r32(g, 0xc0c), 0x74, "owner of the image = A");
    cmd(g, 0x1e1, 0);
    g.wait_idle();
    let image: Vec<u32> = (0..words).map(|_| r32(g, 0x6a068)).collect();
    assert_eq!(image[0], 0x474c_4358, "image header");
    gl_setup_window(g);
    tri(g);
    assert_eq!(gl_px(g, 200, 100), 0x00ff00, "context B: defaults, unlit");

    // Back to A with state 2: its image is written back through HQ2_GEDMA.
    switch(g, 0x74, 2);
    cmd(g, 0x1e2, words);
    for &w in &image { w32(g, 0x6a068, w); }
    g.wait_idle();
    tri(g);
    assert_eq!(gl_px(g, 200, 100), 0, "context A restored from kernel memory");

    // A exits (Gr2DestroyDDRN): (A, 3, mode) detaches its live state, then
    // the kernel switches to another context. No later switch may name A as
    // the owner of state to save: its kernel-side node is freed (IRIX 6.5.22 kernel
    // fault at address 4 after ideas exited while powerflip ran).
    switch(g, 0x74, 3);
    switch(g, 0xe8, 2);
    assert_eq!(r32(g, 0xc08), 0, "nothing to save after a detach");
    switch(g, 0x15c, 0);
    assert_eq!(r32(g, 0xc0c) != 0x74 || r32(g, 0xc08) == 0, true, "the exited context is never the save owner");
}

/// IRIS GL mmode(MSINGLE) (amesh trace): 0x036 loads the whole
/// object-to-clip matrix, replacing P * MV; the next 0x037 / 0x038 returns
/// to P * MV. Here 0x036 = ortho with x scaled by 2.
#[test]
fn iris_single_matrix() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [4.0 / 400.0, 0., 0., 0., 0., 2.0 / 300.0, 0., 0., 0., 0., -1., 0., -1., -1., 0., 1.0f32] {
        cmd(g, 0x036, fl(v));
    }
    let tri = |g: &Gr2, c: [f32; 3], pts: [[f32; 2]; 3]| {
        cmd(g, 0x0f0, 0);
        cmd(g, 0x4f2, 0);
        for p in pts {
            for x in c { cmd(g, 0x1982, fl(x)); }
            for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
        }
        cmd(g, 0x0f1, 0);
        cmd(g, 0x465, 0);
    };
    tri(g, [1., 0., 0.], [[40., 60.], [160., 60.], [100., 240.]]);
    g.wait_idle();
    assert_eq!(gl_px(g, 200, 100), 0xff, "x doubled: (100, 100) lands at window (200, 100)");
    assert_eq!(gl_px(g, 70, 70), 0, "left of the scaled triangle");
    // Back to P * MV: object coordinates are window coordinates again.
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    tri(g, [0., 0., 1.], [[20., 20.], [60., 20.], [40., 50.]]);
    g.wait_idle();
    assert_eq!(gl_px(g, 40, 30), 0xff << 16, "unscaled after 0x037");
}

/// IRIS GL depth (powerflip, IRIX 6.5.22 trace): the full signed 24-bit
/// range (lsetdepth ZMIN..ZMAX), zclear to ZMIN = 0xFF800000 through the
/// depth-only clear 0x68A0, zfunction(ZF_GEQUAL). Window z of the geometry
/// is negative for half the range; an unsigned compare rejected all of it.
#[test]
fn gl_depth_signed_geequal() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x03b, fl(1.0));
    for v in [0.0f32, 399.0, 0.0, 299.0, 8388607.5, -0.5] { data(g, fl(v)); }
    cmd(g, 0x104, fl(0.0));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    cmd(g, 0x014, 1);
    cmd(g, 0x024, 6);
    cmd(g, 0x00a, 0xffffff);
    cmd(g, 0x68a0, 0);
    data(g, 0xff80_0000);
    data(g, 0xfff);
    cmd(g, 0x0f0, 0);
    cmd(g, 0x4f2, 0);
    for p in [[120.0f32, 30., 0.], [280., 30., 0.], [200., 270., 0.]] {
        for x in [1.0f32, 0., 0.] { cmd(g, 0x1982, fl(x)); }
        for x in p { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0f1, 0);
    cmd(g, 0x465, 0);
    gl_quad3(g, [0., 0., 1.], [[40., 120., -0.5], [360., 120., 0.5], [360., 180., 0.5], [40., 180., -0.5]]);
    g.wait_idle();
    let (red, blue) = (0xff, 0xff << 16);
    assert_eq!(gl_px(g, 200, 60), red, "triangle drawn over the ZMIN clear");
    assert_eq!(gl_px(g, 170, 150), blue, "band in front (GEQUAL) on the left");
    assert_eq!(gl_px(g, 230, 150), red, "band behind on the right");
    assert_eq!(gl_px(g, 100, 150), blue, "band outside the triangle");
}

/// 0x1E5 as the kernel's clip update sends it for the test window (x 64, GL y 660,
/// 400x300): wid, obscured, pieces, then up to 4 rectangles
/// ((x1 << 11) | x0, (ytop << 10) | ybottom; inclusive, GL y up).
fn gl_window_clip(g: &Gr2, wid: u32, obscured: u32, n: u32, rects: &[[u32; 4]]) {
    cmd(g, 0x1e5, 64);
    for v in [660, 400, 300, wid, obscured, n] { data(g, v); }
    for k in 0..4 {
        let (w0, w1) = match rects.get(k) {
            Some(r) => ((r[2] << 11) | r[0], (r[3] << 10) | r[1]),
            None => (0, 0),
        };
        data(g, w0);
        data(g, w1);
    }
}

/// Window clipping (0x1E5): an obscured window with 2 visible pieces gets
/// clears and triangles only inside them, and a span that starts at a
/// piece's left edge carries the colour the unclipped span has there.
#[test]
fn gl_clip_to_visible_pieces() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    // Visible: window x 0..199 (all rows) and x 300..399, rows 0..99.
    // obscured = 0, 2 pieces: as the kernel sends it (atlantis trace).
    gl_window_clip(g, 3, 0, 2, &[[64, 660, 64 + 199, 660 + 299], [64 + 300, 660, 64 + 399, 660 + 99]]);
    cmd(g, 0x104, fl(0.0));
    for v in [0.0f32, 1.0, 1.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(gl_px(g, 100, 150), 0xff_0000, "piece 1 cleared (blue)");
    assert_eq!(gl_px(g, 350, 50), 0xff_0000, "piece 2 cleared");
    assert_eq!(gl_px(g, 250, 150), 0, "hidden: untouched");
    assert_eq!(gl_px(g, 350, 150), 0, "hidden above piece 2");
    // Smooth quad across the whole window: red 0 at x 0 to 255 at x 400.
    cmd(g, 0x013, 1);
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for (x, y, r) in [(0.0f32, 0.0f32, 0.0f32), (400., 0., 1.), (400., 300., 1.), (0., 300., 0.)] {
        for c in [r, 0.0, 0.0] { cmd(g, 0x1982, fl(c)); }
        for c in [x, y, 0.0] { cmd(g, 0xa63, fl(c)); }
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 250, 150), 0, "triangle clipped away in the hidden part");
    let red = |v: u32| v & 0xff;
    let r300 = red(gl_px(g, 300, 50));
    assert!((r300 as i32 - 191).abs() <= 2, "piece 2 starts with the unclipped colour: {r300}");
    assert!(red(gl_px(g, 199, 150)).abs_diff(127) <= 2, "piece 1 right end");
}

/// More pieces than 0x1E5 carries: the RE3 WID test clips against the CID
/// planes Xsgi painted (2D_CID_FIELD).
#[test]
fn gl_clip_by_wid() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    // Xsgi: CID 5 over X rows 0..1023, columns 0..263 (window x 0..199).
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 4);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xffffff, 3, 0] { data(g, v); }
    cmd(g, X2D_CID_FIELD, (5 << 8) | 0xf000);
    cmd(g, X2D_FILL_BOXES, 0);
    for v in [0, 0, 264, 1024] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_CID_FIELD, 0);
    gl_window_clip(g, 5, 0, 7, &[]);
    cmd(g, 0x104, fl(1.0));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(gl_px(g, 100, 150), 0xff, "CID matches: drawn");
    assert_ne!(gl_px(g, 300, 150), 0xff, "other CID: not drawn");
}

/// A stale FIN3 must not satisfy a new Finish wait. The kernel restores a
/// context's saved FIN3 (0x6B000 = 1), or an older Finish raises it late;
/// with a deep FIFO the waiting client would then swap a frame the HQ has not
/// drawn yet, and stay one frame behind (ideas flicker). FIN3 reads as clear
/// while a Finish is still queued.
#[test]
fn fin3_waits_for_queued_finish() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    g.wait_idle();
    // Keep Finish queued until its pending flag has been observed. A live
    // worker can drain any amount of preceding work before the CPU polls.
    g.stop();
    w32(g, 0x6b000, 1); // stale FIN3, as a context restore leaves it
    cmd(g, 0x0a3, 0);
    let early = r32(g, 0x6a040) & 1;
    g.start();
    g.wait_idle();
    let late = r32(g, 0x6a040) & 1;
    assert_eq!(early, 0, "FIN3 hidden while the Finish is queued");
    assert_eq!(late, 1, "FIN3 set once the Finish has executed");
}

/// IRIS GL zclear() (atlantis trace): 0x09F = 0x00FFFFFF clears Z to the far
/// value GD_ZMAX = 0x7FFFFF (Z is signed); the word is the plane mask. As a
/// value it would be -1 and hide all geometry at positive Z under LEQUAL.
#[test]
fn iris_zclear_is_far() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window_z(g, 23);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x014, 1);
    cmd(g, 0x024, 3);
    cmd(g, 0x00a, 0xffffff);
    cmd(g, 0x09f, 0x00ff_ffff);
    gl_quad3(g, [1., 0., 0.], [[40., 40., 0.5], [360., 40., 0.5], [360., 260., 0.5], [40., 260., 0.5]]);
    g.wait_idle();
    assert_eq!(gl_px(g, 200, 150), 0xff, "geometry at positive Z passes LEQUAL after zclear");
    let _ = fl;
}

/// IRIS GL czclear (powerflip trace): 0x68A0 = packed colour; DATA depth;
/// DATA plane mask. A zero mask (libglcore depth-only Clear) leaves colour
/// alone; a non-zero one clears those planes to the packed colour.
#[test]
fn gl_czclear_packed_colour() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x104, fl(1.0));
    for v in [0.0f32, 1.0, 1.0] { data(g, fl(v)); }
    cmd(g, 0x68a0, 0x00ff_0000);
    data(g, 0xff80_0000);
    data(g, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 200, 150), 0x00ff_00ff, "mask 0: colour untouched");
    cmd(g, 0x68a0, 0x0000_ff00);
    data(g, 0xff80_0000);
    data(g, 0x00ff_ffff);
    g.wait_idle();
    assert_eq!(gl_px(g, 200, 150), 0x0000_ff00, "cleared to the packed colour (green)");
}

/// glprim --scene stencil: a triangle runs `zpass` `tris` times with colour writes off, then
/// a blue quad EQUAL `qref` under `qmask`; returns its pixels inside the triangle and at two corners.
fn gl_stencil_quad(zpass: u32, tris: usize, qref: u32, qmask: u32) -> (u32, u32, u32) {
    gl_stencil_then(zpass, tris, qref, 2, qmask, |g| {
        gl_quad3(g, [0., 0., 1.], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    })
}

/// `gl_stencil_quad`'s setup (`tris` triangles with stencil op `zpass`, then the
/// stencil test `qfunc` against `qref` and `qmask`), then `draw`.
fn gl_stencil_then(zpass: u32, tris: usize, qref: u32, qfunc: u32, qmask: u32, draw: impl Fn(&Gr2)) -> (u32, u32, u32) {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window_z(g, 20);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x104, fl(1.0));
    for v in [0.5f32, 0.75, 1.0] { data(g, fl(v)); }
    cmd(g, 0x0a1, 0);
    data(g, 0xf);
    cmd(g, 0x010, 0xf);
    cmd(g, 0x00f, 1);
    for v in [1, 7, 0xf, 0, 0, zpass] { data(g, v); }
    cmd(g, 0x10b, 0);
    cmd(g, 0x10b, 0);
    for _ in 0..tris {
        cmd(g, 0x0f0, 0);
        cmd(g, 0x4f2, 0);
        for p in [[80.0f32, 60.], [320., 60.], [200., 240.]] {
            for x in [1.0f32, 1., 1.] { cmd(g, 0x1982, fl(x)); }
            for x in p { cmd(g, 0x1263, fl(x)); }
        }
        cmd(g, 0x0f1, 0);
        cmd(g, 0x465, 0);
    }
    cmd(g, 0x10b, 0xffffff);
    cmd(g, 0x10b, 0xffffff);
    cmd(g, 0x00f, 1);
    for v in [qref, qfunc, qmask, 0, 0, 0] { data(g, v); }
    draw(g);
    cmd(g, 0x00f, 0);
    for _ in 0..6 { data(g, 0); }
    g.wait_idle();
    (gl_px(g, 200, 120), gl_px(g, 20, 20), gl_px(g, 380, 280))
}

/// Stencil operands are 4 bits: the quad's ref 0x11 and mask 0xff act as 1
/// and 0xf, so it matches the 1 the triangle wrote.
#[test]
fn gl_stencil_mask_quad() {
    let (inside, outside, corner) = gl_stencil_quad(3, 1, 0x11, 0xff);
    // 0.75 is 192: the GE takes min(255, floor(v * 256)) (real Indy XZ).
    let pink = 0xff | (0x80 << 8) | (0xc0 << 16);
    assert_eq!(inside, 0xff << 16, "inside the stencilled triangle: blue");
    assert_eq!(outside, pink, "outside: stencil 0, quad rejected");
    assert_eq!(corner, pink);
}

/// INCR stops at 15, the top of a 4-plane stencil: 17 triangles leave 15.
#[test]
fn gl_stencil_incr_saturates_at_15() {
    let (inside, ..) = gl_stencil_quad(4, 17, 15, 0xf);
    assert_eq!(inside, 0xff << 16, "stencil saturated at 15");
}

/// glprim --scene blend: red quad, then a blue triangle with alpha 0.5
/// blended SRC_ALPHA / ONE_MINUS_SRC_ALPHA (blend mode 1; factors 1, 4, 5).
#[test]
fn gl_blend_src_alpha() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x104, fl(1.0));
    for v in [0.5f32, 0.75, 1.0] { data(g, fl(v)); }
    gl_quad3(g, [1., 0., 0.], [[40., 30., 0.], [240., 30., 0.], [240., 180., 0.], [40., 180., 0.]]);
    cmd(g, 0x026, 1);
    for v in [1, 4, 5] { cmd(g, 0x025, v); }
    cmd(g, 0x0f0, 0);
    cmd(g, 0x4f2, 0);
    for p in [[120.0f32, 90.], [360., 90.], [240., 270.]] {
        for x in [0.0f32, 0., 1., 0.5] { cmd(g, 0x2182, fl(x)); }
        for x in p { cmd(g, 0x1263, fl(x)); }
    }
    cmd(g, 0x0f1, 0);
    cmd(g, 0x465, 0);
    cmd(g, 0x026, 0);
    for v in [0, 1, 0] { cmd(g, 0x025, v); }
    g.wait_idle();
    let c = |p: u32| (p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff);
    let (r, gg, b) = c(gl_px(g, 200, 120));
    assert!(r.abs_diff(128) <= 1 && gg == 0 && b.abs_diff(128) <= 1, "red under 50% blue: {:?}", (r, gg, b));
    let (r, gg, b) = c(gl_px(g, 300, 120));
    assert!(r.abs_diff(128) <= 1 && gg.abs_diff(64) <= 1 && b.abs_diff(223) <= 1, "pink (255,128,191) under 50% blue: {:?}", (r, gg, b));
    assert_eq!(gl_px(g, 60, 60), 0xff, "unblended red");
}

/// A GL point (begin 0x11d, routine 0x523) of colour `c` at window `p`.
fn gl_point3(g: &Gr2, c: [f32; 3], p: [f32; 3]) {
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x11d, 0);
    cmd(g, 0x523, 0);
    for x in c { cmd(g, 0x1982, fl(x)); }
    for x in p { cmd(g, 0xa63, fl(x)); }
    cmd(g, 0x168, 0);
    cmd(g, 0x465, 0);
}

/// 23-bit Z window, GL_LESS (nearer is larger object z), Z and colour cleared to
/// far and black, then a red quad over x 40..240, y 100..200 at object z 0.
fn gl_depth_scene(g: &Gr2) {
    let fl = |v: f32| v.to_bits();
    gl_setup_window_z(g, 23);
    cmd(g, 0x014, 1);
    cmd(g, 0x024, 1);
    cmd(g, 0x00a, 0x7fffff);
    cmd(g, 0x0a0, fl(0.0));
    for v in [0, 0, 0, 0x7fffff, 0xffff_ffff] { data(g, v); }
    gl_quad3(g, [1., 0., 0.], [[40., 100., 0.], [240., 100., 0.], [240., 200., 0.], [40., 200., 0.]]);
}

/// A point behind the quad is rejected, one in front draws, one off the quad draws
/// against the cleared Z, and with the depth test off the point draws over the quad.
#[test]
fn gl_point_is_depth_tested() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_depth_scene(g);
    gl_point3(g, [0., 0., 1.], [100.5, 150.5, -0.5]);
    gl_point3(g, [0., 1., 0.], [120.5, 150.5, 0.5]);
    gl_point3(g, [0., 1., 0.], [300.5, 150.5, -0.5]);
    cmd(g, 0x014, 0);
    gl_point3(g, [1., 1., 0.], [140.5, 150.5, -0.5]);
    g.wait_idle();
    assert_eq!(gl_px(g, 100, 150), 0xff, "behind the quad: rejected");
    assert_eq!(gl_px(g, 120, 150), 0xff00, "in front: drawn");
    assert_eq!(gl_px(g, 300, 150), 0xff00, "off the quad: drawn");
    assert_eq!(gl_px(g, 140, 150), 0xffff, "depth test off: drawn over the quad");
}

/// Stencil alone tests points: the triangle's stencil is 1 inside it, so the point in it draws.
#[test]
fn gl_point_is_stencil_tested() {
    let (inside, outside, corner) = gl_stencil_then(3, 1, 1, 2, 0xf, |g| {
        gl_point3(g, [0., 0., 1.], [200.5, 120.5, 0.]);
        gl_point3(g, [0., 0., 1.], [20.5, 20.5, 0.]);
    });
    let pink = 0xff | (0x80 << 8) | (0xc0 << 16);
    assert_eq!((inside, outside, corner), (0xff << 16, pink, pink));
}

/// glBitmap pixels depth-test at the raster position's Z (0x105: x; DATA y, z, w).
#[test]
fn gl_bitmap_is_depth_tested_at_the_raster_z() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_depth_scene(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x6913, 0x00ff_0000);
    for (x, z) in [(100.0f32, -0.5), (120.0, 0.5)] {
        cmd(g, 0x105, fl(x));
        for v in [150.0f32, z, 1.0] { data(g, fl(v)); }
        for v in [(8u32 << 16) | 1, fl(0.0), fl(0.0), fl(9.0), fl(0.0), 1] { cmd(g, 0x18c, v); }
        for r in 0..9u32 { data(g, if r == 0 { 0xff00_0000 } else { 0 }); }
    }
    g.wait_idle();
    assert_eq!(gl_px(g, 100, 150), 0xff, "raster z behind the quad: rejected");
    assert_eq!(gl_px(g, 120, 150), 0xff_0000, "in front: drawn");
    assert_eq!(gl_px(g, 127, 150), 0xff_0000, "to the end of the row");
}

/// A blended bitmap and DrawPixels row mix with the frame buffer; red under
/// 50% blue is (128, 0, 128) as for polygons (`gl_blend_src_alpha`).
#[test]
fn gl_bitmap_and_pixel_row_blend() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    gl_quad3(g, [1., 0., 0.], [[40., 30., 0.], [240., 30., 0.], [240., 180., 0.], [40., 180., 0.]]);
    cmd(g, 0x026, 1);
    for v in [0.0f32, 0., 1., 0.5] { cmd(g, 0x2182, fl(v)); }
    cmd(g, 0x105, fl(50.0));
    for v in [60.0f32, 0.0, 1.0] { data(g, fl(v)); }
    for v in [(8u32 << 16) | 1, fl(0.0), fl(0.0), fl(9.0), fl(0.0), 1] { cmd(g, 0x18c, v); }
    for r in 0..9u32 { data(g, if r == 0 { 0xff00_0000 } else { 0 }); }
    gl_draw_row(g, 0, 1.0, 37, 100, 6, &[0x80ff_0000; 6]);
    g.wait_idle();
    let near = |p: u32, want: [u32; 3], what: &str| {
        let got = [p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff];
        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{what}: {got:?}");
    };
    near(gl_px(g, 53, 60), [128, 0, 128], "bitmap over the quad");
    near(gl_px(g, 41, 100), [127, 0, 128], "row over the quad");
    near(gl_px(g, 38, 100), [0, 0, 128], "row over the cleared window");
}

/// Pixel rows depth-test at the raster Z: the row at the far Z is cut by the quad, the near one is whole.
#[test]
fn gl_pixel_row_is_depth_tested_at_the_raster_z() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_depth_scene(g);
    let fl = |v: f32| v.to_bits();
    for (y, z) in [(120.0f32, -0.5), (130.0, 0.5)] {
        cmd(g, 0x105, fl(0.0));
        for v in [y, z, 1.0] { data(g, fl(v)); }
        gl_draw_row(g, 0, 1.0, 37, y as u32, 6, &[0xffff_ffff; 6]);
    }
    g.wait_idle();
    let row = |y: i32| (37..43).map(|x| gl_px(g, x, y)).collect::<Vec<_>>();
    let (red, white) = (0xff, 0xff_ffff);
    assert_eq!(row(120), [white, white, white, red, red, red], "far row: the quad hides its part");
    assert_eq!(row(130), [white; 6], "near row: whole");
}

/// IRIS GL lrectwrite rows (pixel DMA) blend but are not depth-tested: with the raster Z
/// left far behind the quad, the row is still whole, and a blended row mixes with the quad.
#[test]
fn iris_lrectwrite_row_blends_and_ignores_depth() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_depth_scene(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x105, fl(0.0));
    for v in [120.0f32, -0.5, 1.0] { data(g, fl(v)); }
    let lrectwrite = |y: u32, px: u32| {
        cmd(g, 0x0b5, 37);
        for v in [y, 6, 1, 6, 0, 0] { w32(g, 0x40000, v); }
        for _ in 0..6 { w32(g, 0x6a068, px); }
    };
    lrectwrite(120, 0xffff_ffff);
    cmd(g, 0x026, 1);
    lrectwrite(130, 0x80ff_0000);
    g.wait_idle();
    let row = |y: i32| (37..43).map(|x| gl_px(g, x, y)).collect::<Vec<_>>();
    assert_eq!(row(120), [0xff_ffff; 6], "behind the quad at the raster Z: not rejected");
    let near = |p: u32, want: [u32; 3]| {
        let got = [p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff];
        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{got:?}");
    };
    near(gl_px(g, 38, 130), [0, 0, 128]);
    near(gl_px(g, 41, 130), [128, 0, 128]);
}

/// IRIS GL screen boxes and characters depth-test too: the box (z 0) is not nearer than
/// the quad (z 0), and the character at cmov z -0.9 is behind the one at 0.9.
#[test]
fn iris_sbox_and_glyph_are_depth_tested() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_depth_scene(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x052, fl(20.0));
    for v in [120.0f32, 60.0, 140.0] { data(g, fl(v)); }
    let glyph = [0x0002_0003, 0x0000_0000, 0x0005_0000, 0xffff_0000, 0x8000_dead, 0xc000_4000, 0, 0, 0, 0, 0, 0, 0];
    for (y, z) in [(150.0f32, 0.9), (170.0, -0.9)] {
        for x in [50.0f32, y, z] { cmd(g, 0x866, fl(x)); }
        for w in glyph { cmd(g, 0x069, w); }
    }
    // Z slopes with x (0.3 at the first corner, -0.1 at the second): the first corner's Z decides.
    for v in [1., 0., -0.01, 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0.5, 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x052, fl(20.0));
    for v in [185.0f32, 60.0, 195.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(gl_px(g, 30, 120), 0xff_ffff, "box left of the quad");
    assert_eq!(gl_px(g, 50, 120), 0xff, "box not in front of the quad: rejected");
    assert_eq!(gl_px(g, 50, 185), 0xff_ffff, "box drawn at its first corner's Z, not the second's");
    assert_eq!(gl_px(g, 50, 150), 0xff_ffff, "character in front");
    assert_eq!(gl_px(g, 50, 170), 0xff, "character behind");
}

/// A point takes the same per-vertex fog as a polygon: linear fog to white over eye distance 0..1
/// (0x027 on; 0x028 mode, end, 1 / (end - start), RGB) turns black at eye z -0.5 mid grey.
#[test]
fn gl_point_is_fogged_like_a_polygon() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x027, 1);
    cmd(g, 0x028, 0);
    for v in [1.0f32, 1.0, 1.0, 1.0, 1.0] { cmd(g, 0x028, fl(v)); }
    gl_point3(g, [0., 0., 0.], [100.5, 100.5, -0.5]);
    gl_quad3(g, [0., 0., 0.], [[200., 100., -0.5], [260., 100., -0.5], [260., 160., -0.5], [200., 160., -0.5]]);
    g.wait_idle();
    for (what, p) in [("point", gl_px(g, 100, 100)), ("polygon", gl_px(g, 230, 130))] {
        let c = [p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff];
        assert!(c.iter().all(|&v| v.abs_diff(128) <= 1), "{what}: {c:?}");
    }
}

/// Fog follows lighting and sees the clamped lit colour: emission (2, 0.5, 0) lights to (1, 0.5, 0),
/// half linear fog towards blue leaves (0.5, 0.25, 0.5).
#[test]
fn gl_lit_point_is_fogged_after_clamping() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for (t, v) in [(0x076u32, [2.0f32, 0.5, 0.0]), (0x078, [0.0; 3]), (0x07c, [0.0; 3])] {
        for x in v { cmd(g, t, fl(x)); }
    }
    for v in [0.0f32, 0.0, 0.0, 1.0] { cmd(g, 0x07a, fl(v)); }
    cmd(g, 0x0db, 0);
    data(g, 1);
    cmd(g, 0x027, 1);
    cmd(g, 0x028, 0);
    for v in [1.0f32, 1.0, 0.0, 0.0, 1.0] { cmd(g, 0x028, fl(v)); }
    gl_point3(g, [1., 1., 1.], [100.5, 100.5, -0.5]);
    g.wait_idle();
    let p = gl_px(g, 100, 100);
    let c = [p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff];
    assert!(c[0].abs_diff(128) <= 1 && c[1].abs_diff(64) <= 1 && c[2].abs_diff(128) <= 1, "{c:?}");
}

/// Lighting does not divide the eye position by w (inferred): (100.5, 100.5, -0.5, 2) lights like
/// the same position with w = 1, 1 unit from the light, attenuation 1 / (1 + 1). Dividing gives 0.
#[test]
fn gl_lighting_does_not_divide_the_eye_position_by_w() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for (a, v) in [(5.0f32, 0.0f32), (6.0, -1.0), (4.0, 0.0), (10.0, 1.0)] {
        cmd(g, 0x080, fl(a));
        cmd(g, 0x080, fl(v));
    }
    let ports: [(u32, &[f32]); 4] = [(0x07e, &[1.0; 3]), (0x07f, &[100.5, 100.5, 0.5, 1.0]), (0x109, &[1.0, 0.0, 1.0]), (0x07a, &[1.0; 4])];
    for (t, v) in ports { for x in v { cmd(g, t, fl(*x)); } }
    for t in [0x076u32, 0x078, 0x07c, 0x075] { for _ in 0..3 { cmd(g, t, 0); } }
    cmd(g, 0x0db, 0);
    data(g, 1);
    for (w, at) in [(1.0f32, 100), (2.0, 50)] {
        for (i, v) in [(0x11du32, 0.0f32), (0x523, 0.0)] { cmd(g, i, fl(v)); }
        for v in [0.0f32, 0.0, 1.0] { cmd(g, 0x035, fl(v)); }
        for v in [100.5f32, 100.5, -0.5, w] { cmd(g, 0x263, fl(v)); }
        cmd(g, 0x168, 0);
        cmd(g, 0x465, 0);
        g.wait_idle();
        assert!((gl_px(g, at, at) & 0xff).abs_diff(128) <= 2, "w {w}");
    }
}

/// Clears ignore depth, stencil and blend: with the depth function NEVER and blending on,
/// a colour clear still fills the window with the exact colour.
#[test]
fn gl_clear_ignores_depth_and_blend() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window_z(g, 23);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x014, 1);
    cmd(g, 0x024, 0);
    cmd(g, 0x026, 1);
    cmd(g, 0x104, fl(1.0));
    for v in [0.0f32, 0.0, 0.5] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(gl_px(g, 10, 10), 0xff, "cleared to red, not blended or depth-rejected");
    assert_eq!(gl_px(g, 399, 299), 0xff);
}

/// Software fragments (GL_ALPHA_TEST path): IDX_INT_SOURCE token 0x2B = x + 6144;
/// IDX_INT_SOURCE DATA (0x41DF) y + 6144, z; DATA r, g, b, a. Plus a colour readback.
#[test]
fn gl_software_fragment_and_readback() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x402b, 6144 + 318);
    cmd(g, 0x41df, 6144 + 61);
    cmd(g, 0x41df, 0);
    for v in [0.25f32, 1.0, 0.0, 0.6] { data(g, fl(v)); }
    // Current colour, then glGet-style readback through the mailbox.
    for v in [0.5f32, 0.25, 0.125, 1.0] { cmd(g, 0x2182, fl(v)); }
    cmd(g, 0x0e9, 0);
    cmd(g, 0x0a3, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 318, 61), 64 | (255 << 8), "fragment at window (318, 61)");
    let sh = |w: u32| f32::from_bits(r32(g, w * 4));
    assert_eq!([sh(0x4022), sh(0x4023), sh(0x4024), sh(0x4025)], [0.5, 0.25, 0.125, 1.0]);
}

/// Replay a captured HQ2 FIFO stream (testdata/*.trace: "index value" hex
/// per line, '#' comments) into the board.
fn replay_trace(g: &Gr2, text: &str) {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        let idx = u32::from_str_radix(it.next().unwrap(), 16).unwrap();
        let val = u32::from_str_radix(it.next().unwrap(), 16).unwrap();
        if idx == hq2::HQ_TOKEN_GEDMA {
            w32(g, 0x6a068, val); // kernel VDMA data ("GEDMA data" trace lines)
        } else {
            cmd(g, idx, val);
        }
    }
    g.wait_idle();
}

fn assert_trace_is_supported(g: &Gr2, name: &str) {
    let unsupported = g.unimplemented_commands();
    assert!(unsupported.is_empty(), "{name} used unimplemented HQ2 commands: {unsupported:#x?}");
    eprintln!("{name}: {:?}", g.telemetry_snapshot());
}

/// Screen pixel of a GL window pixel, given the window origin the trace set.
fn win_px(g: &Gr2, origin: (usize, usize), x: usize, y: usize) -> u32 {
    g.vram()[(origin.1 + y) * FB_W + origin.0 + x] & 0xff_ffff
}

fn assert_rgb_near(got: u32, want: u32, tol: u32, what: &str) {
    let ch = |v: u32, k: u32| (v >> (8 * k)) & 0xff;
    let ok = (0..3).all(|k| ch(got, k).abs_diff(ch(want, k)) <= tol);
    assert!(ok, "{what}: got {got:06x} (R low) want {want:06x}");
}

/// glprim --scene lit replayed from the real libglcore stream: one
/// directional light towards (1,1,2), material ambient 0.2, diffuse
/// (0.8, 0.3, 0.2), specular 0.6, shininess 20 (specular table), emission
/// (0, 0, 0.1), scene ambient 0.2 + light ambient 0.1. Centre vertex normal
/// (0, 0, 1): 0.06 + 0.816 * diffuse + 0.953^20 * 0.6 (+ emission) =
/// (0.94, 0.53, 0.55).
#[test]
fn gl_lighting_directional_from_trace() {
    let g = &live_gr2(Gr2Variant::Xz);
    replay_trace(g, include_str!("testdata/glprim_lit.trace"));
    assert_trace_is_supported(g, "glprim_lit");
    let origin = (32, 692);
    // Colours are stored R in the low byte: (0.94, 0.53, 0.55) = 0x8d88f0.
    assert_rgb_near(win_px(g, origin, 200, 150), 0x8d88f0, 4, "centre vertex");
}

/// glprim --scene litlocal: positional light 0 at (100, 225, 100) with
/// linear attenuation 0.002, spot light 1 (green, 20 degree cutoff, exponent
/// 4) at (300, 150, 200) pointing down -z. Centre vertex (200, 150): spot
/// outside its cone; light 0 at distance 160 (attenuation 0.757), N.L 0.625,
/// N.H 0.901: about (0.49, 0.25, 0.31). The rim vertex (320, 150) is inside
/// the spot cone.
#[test]
fn gl_lighting_local_and_spot_from_trace() {
    let g = &live_gr2(Gr2Variant::Xz);
    replay_trace(g, include_str!("testdata/glprim_litlocal.trace"));
    assert_trace_is_supported(g, "glprim_litlocal");
    let origin = (0x40, 0x294);
    assert_rgb_near(win_px(g, origin, 200, 150), 0x4f417d, 6, "centre vertex (no spot)");
    // Rim vertex (320, 150), normal (0.866, 0, 0.5): light 0 is behind it
    // (N.L < 0, ambient only, attenuation 0.663); the spot reaches it
    // (cos 0.995, table ~0.98) and adds 0.8 * 0.3 (material green) * N.L
    // 0.41 = 0.097: (0.053, 0.150, 0.153).
    assert_rgb_near(win_px(g, origin, 318, 150), 0x27260e, 3, "rim vertex lit by the spot");
}

/// glprim --scene twoside: two-sided lighting, front diffuse red, back
/// diffuse blue, light from +z. The front-facing quad is lit (0.94, 0.14,
/// 0.14); the back-facing quad uses the back material with the negated
/// normal (0, 0, -1), facing away from the light: ambient only (0.04).
#[test]
fn gl_lighting_two_sided_from_trace() {
    let g = &live_gr2(Gr2Variant::Xz);
    replay_trace(g, include_str!("testdata/glprim_twoside.trace"));
    assert_trace_is_supported(g, "glprim_twoside");
    let origin = (0x60, 0x274);
    assert_rgb_near(win_px(g, origin, 110, 150), 0x2424f0, 3, "front face");
    assert_rgb_near(win_px(g, origin, 290, 150), 0x0a0a0a, 3, "back face");
}

/// glprim --scene fog: linear fog start 0, end 1, green; white quad from
/// eye distance 0 (left) to 1 (right).
#[test]
fn gl_fog_linear_from_trace() {
    let g = &live_gr2(Gr2Variant::Xz);
    replay_trace(g, include_str!("testdata/glprim_fog.trace"));
    assert_trace_is_supported(g, "glprim_fog");
    let origin = (0x80, 0x254);
    assert_rgb_near(win_px(g, origin, 41, 150), 0xffffff, 4, "no fog at the left");
    assert_rgb_near(win_px(g, origin, 358, 150), 0x00ff00, 4, "full fog at the right");
    assert_rgb_near(win_px(g, origin, 200, 150), 0x80ff80, 6, "half fog in the middle");
}

/// Offline replay tool (not a regression test): replays the HQ2 FIFO stream
/// in $GR2_REPLAY ("index value" hex per line) into a fresh board and dumps
/// the framebuffer to $GR2_REPLAY_OUT (default gr2replay/). Run with
/// `GR2_REPLAY=trace cargo test --release --lib gr2_replay_file -- --ignored`.
#[test]
#[ignore]
#[cfg(not(feature = "engine-crate"))]
fn gr2_replay_file() {
    let Ok(path) = std::env::var("GR2_REPLAY") else { return };
    let out = std::env::var("GR2_REPLAY_OUT").unwrap_or_else(|_| "gr2replay".into());
    let g = &live_gr2(Gr2Variant::Xz);
    // A default XMAP/DAC setup so the composed screen is meaningful: 24-bit
    // RGB mode for every DID, identity DAC ramps, read masks open.
    for did in 0..32u32 {
        w32(g, 0x6c1a0 + 0x14, 0);
        w32(g, 0x6c1a0 + 0x10, did * 4);
        w32(g, 0x6c1a0 + 0x04, 0x07f1_0800);
    }
    for dac in [0x6c0a0u32, 0x6c0c0, 0x6c0e0] {
        w32(g, dac, 0);
        for i in 0..256 { w32(g, dac + 4, i); }
        w32(g, dac, 4);
        w32(g, dac + 8, 0xff);
    }
    // Traces usually start mid-session: give 2D a full scissor (as
    // Xsgi's init 2D_SESSION_START does) and drop 2D_SYNC, whose FIN3 would wait for
    // a CPU acknowledge that the replay cannot give.
    cmd(g, hq2::X2D_SESSION_START, 0);
    let text: String = std::fs::read_to_string(&path)
        .expect("read GR2_REPLAY")
        .lines()
        .filter(|l| !l.trim_start().starts_with("155 "))
        .map(|l| format!("{l}\n"))
        .collect();
    replay_trace(g, &text);
    g.dump_framebuffer(std::path::Path::new(&out)).expect("dump");
    eprintln!("replayed {path} -> {out}/");
}

/// PLL bit-bang is decoded (PROM clock start: LSB first, strobe on the
/// last bit) so monitor changes (xsetmon) are visible.
#[cfg(not(feature = "engine-crate"))]
#[test]
fn pll_programming_is_decoded() {
    let g = &live_gr2(Gr2Variant::Xz);
    let table = [0x00u8, 0x10, 0x00, 0x15, 0x18, 0x01, 0x0f];
    for (i, &byte) in table.iter().enumerate() {
        for j in 0..8 {
            let bit = ((byte >> j) & 1) as u32;
            let strobe = if i == 6 && j == 7 { 2 } else { 0 };
            w32(g, 0x6c020, bit | strobe);
        }
    }
    let mut out = Vec::new();
    g.cmd_gr2(&["status"], &mut out).unwrap();
    let s = String::from_utf8(out).unwrap();
    assert!(s.contains("107.352 MHz (the 60 Hz table)"), "{s}");
}

/// showmap (IRIX 6.5.22 trace): a 12-bit colour-index window (BIND_CONTEXT
/// 10) draws each CLUT entry as a rectangle: color(i) on IDX_INT_SOURCE|C1 0x030, then
/// 0x044 / IDX_VERTEX_ROUTINE|0x1AE, four IDX_INT_SOURCE|V3 vertices on 0x045, 0x042 / IDX_VERTEX_ROUTINE|0x065.
/// The index lands unclamped; writemask 0xFFF keeps it to bank 0.
#[test]
fn iris_ci12_rect() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 10);
    cmd(g, 0x005, 0xfff);
    let fl = |v: f32| v.to_bits();
    for v in [2.0 / 40.0, 0., 0., 0., 0., 2.0 / 30.0, 0., 0., 0., 0., -1., 0., -1., -1., 0., 1.0f32] {
        cmd(g, 0x036, fl(v));
    }
    let rect = |g: &Gr2, i: u32, x: u32, y: u32| {
        cmd(g, 0x7030, i);
        cmd(g, 0x044, 0);
        cmd(g, 0x5ae, 0);
        for (px, py) in [(x, y), (x + 1, y), (x + 1, y + 1), (x, y + 1)] {
            for w in [px, py, 0] { cmd(g, 0x4845, w); }
        }
        cmd(g, 0x042, 0);
        cmd(g, 0x465, 0);
    };
    rect(g, 0x9a5, 3, 2);
    rect(g, 7, 4, 2);
    g.wait_idle();
    // One unit = 10 x 10 pixels.
    assert_eq!(gl_px(g, 35, 25), 0x9a5);
    assert_eq!(gl_px(g, 45, 25), 7);
    assert_eq!(gl_px(g, 25, 25), 0, "outside");
}

/// gr_osview (IRIX 6.5.22 trace): move / draw outlines (0x05B, then points
/// on V3 0x85D) and cmov (0x866) + getcpos (0x068) through the mailbox.
#[test]
fn iris_move_draw_and_getcpos() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x0000_ff00);
    cmd(g, 0x05b, 0);
    for p in [[20.0f32, 20.5, 0.], [120.0, 20.5, 0.], [120.0, 80.5, 0.]] {
        for x in p { cmd(g, 0x85d, fl(x)); }
    }
    for x in [33.0f32, 44.0, 0.0] { cmd(g, 0x866, fl(x)); }
    cmd(g, 0x068, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 60, 20), 0xff00, "bottom edge drawn");
    assert_eq!(gl_px(g, 120, 50), 0xff00, "right edge drawn");
    assert_eq!(gl_px(g, 60, 50), 0, "outline only");
    let sh = |i: u32| r32(g, (0x4022 + i) * 4);
    // Screen coordinates: the window's origin is (64, 660).
    assert_eq!((sh(0), sh(1), sh(2)), (64 + 33, 660 + 44, 1));
}

/// IRIX 4.0.5's curve evaluation (the curve demo): after the move, the
/// points go on the bare 0x05D, four words each (x, y, z, w), divided by w.
#[test]
fn iris_draw4_on_the_bare_token() {
    let g = &live_gr2(Gr2Variant::Xz);
    start_405(g);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x0000_ff00);
    cmd(g, 0x05b, 0);
    for x in [20.0f32, 20.5, 0.] { cmd(g, 0x85d, fl(x)); }
    for x in [240.0f32, 41.0, 0., 2.0] { cmd(g, 0x05d, fl(x)); } // (120, 20.5)
    for x in [120.0f32, 80.5, 0., 1.0] { cmd(g, 0x05d, fl(x)); }
    g.wait_idle();
    assert_eq!(gl_px(g, 60, 20), 0xff00, "first segment, w = 2 divided out");
    assert_eq!(gl_px(g, 120, 50), 0xff00, "second segment");
    assert_eq!(gl_px(g, 60, 50), 0, "lines only");
}

/// IRIX 4.0.5's library reads GL answers at shram 0x3C00, not 0x4022
/// (gr_osview's getcpos, jot's colour reads); zeros there gave gr_osview
/// NaN matrices and an empty window.
#[test]
fn irix_405_getcpos_answers_at_3c00() {
    let g = &live_gr2(Gr2Variant::Xz);
    start_405(g);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    for x in [33.0f32, 44.0, 0.0] { cmd(g, 0x866, fl(x)); }
    cmd(g, 0x068, 0);
    g.wait_idle();
    let sh = |i: u32| r32(g, (0x3c00 + i) * 4);
    assert_eq!((sh(0), sh(1), sh(2)), (64 + 33, 660 + 44, 1));
}

/// getgpos (later numbering 0x0CE; 4.0.5 sends 0x0CF): the current
/// graphics position, the last move / draw point in clip coordinates.
#[test]
fn iris_getgpos_returns_the_clip_position_of_the_pen() {
    let g = &live_gr2(Gr2Variant::Xz);
    start_405(g);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    let m = [0.5, 0., 0., 0., 0., 0.25, 0., 0., 0., 0., 1., 0., 0.1, 0.2, 0.3, 1.0f32];
    for v in m { cmd(g, 0x036, fl(v)); } // single-mode matrix, as 4.0.5 sends it
    cmd(g, 0x05b, 0);
    for x in [2.0f32, 4.0, 1.0] { cmd(g, 0x85d, fl(x)); }
    cmd(g, 0x0cf, 0); // 4.0.5 numbering
    g.wait_idle();
    let sh = |i: u32| f32::from_bits(r32(g, (0x3c00 + i) * 4));
    assert_eq!((sh(0), sh(1), sh(2), sh(3)), (1.1, 1.2, 1.3, 1.0));
}

/// gr_osview text: cmov, then 0x069 glyphs (w << 16 | h, orig, move, flags,
/// 9 words of 16-bit rows, low half first, top row first; flags bit 0 clear
/// = one padding slot first). The position advances by xmove.
#[test]
fn iris_glyph16_at_cmov() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_0000);
    for x in [40.0f32, 50.0, 0.0] { cmd(g, 0x866, fl(x)); }
    // After cmov: charstr draws in the colour current when it runs, not the
    // one at the cmov (SOFTIMAGE sets its button label colour here).
    cmd(g, 0x6913, 0x0000_00ff);
    // 3 rows (odd: padding first): top 0x8000, middle 0x4000, bottom 0xc000.
    let glyph = [0x0002_0003, 0x0000_0000, 0x0005_0000, 0xffff_0000, 0x8000_dead, 0xc000_4000, 0, 0, 0, 0, 0, 0, 0];
    for _ in 0..2 {
        for w in glyph { cmd(g, 0x069, w); }
    }
    g.wait_idle();
    assert_eq!(gl_px(g, 40, 52), 0xff, "top row, leftmost pixel");
    assert_eq!(gl_px(g, 41, 52), 0, "top row, second pixel clear");
    assert_eq!(gl_px(g, 41, 51), 0xff, "middle row");
    assert_eq!((gl_px(g, 40, 50), gl_px(g, 41, 50)), (0xff, 0xff), "bottom row");
    assert_eq!(gl_px(g, 45, 52), 0xff, "second glyph advanced by xmove 5");
}

/// xterm's hollow cursor (IRIX 6.5.22 trace): XDrawRectangle through
/// Xsgi's segment draw with CapNotLast = LINE_QUADS, reversed edges swapped with +1,
/// then a (0, 0)-(0, 0) segment. Every pixel once, nothing past the corners.
#[test]
fn ddx_line_seg_cap_not_last() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, hq2::X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 2);
    for v in [0xff, 3, 0] { data(g, v); }
    let px = |x: i32, y: i32| g.vram()[(1023 - y) as usize * FB_W + x as usize] & 0xff;
    cmd(g, X2D_LINE_QUADS, 0);
    for v in [103, 497, 110, 497, 110, 497, 110, 511, 104, 511, 111, 511, 103, 498, 103, 512, 0, 0, 0, 0] {
        data(g, v);
    }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    assert!((103..=110).all(|x| px(x, 497) == 2 && px(x, 511) == 2), "top and bottom");
    assert!((497..=511).all(|y| px(103, y) == 2 && px(110, y) == 2), "sides");
    assert_eq!(px(111, 511), 0, "no pixel past the bottom-right corner");
    assert_eq!(px(103, 512), 0, "no pixel below the left edge");
    assert_eq!(px(0, 0), 0, "(0, 0)-(0, 0) draws nothing");
}

/// twilight on the root window (IRIX 6.5.22 trace): 0x1E5 with obscured = 1
/// and 0 pieces; the kernel sends only the bounding box. Xsgi paints the
/// root's visible region with the context's CID, so the WID test decides.
#[test]
fn gl_clip_obscured_no_pieces_uses_wid() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 4);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xffffff, 3, 0] { data(g, v); }
    cmd(g, X2D_CID_FIELD, (1 << 8) | 0xf000);
    cmd(g, X2D_FILL_BOXES, 0);
    for v in [0, 0, 264, 1024] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_CID_FIELD, 0);
    // Window (64, 660) 400x300 as in gl_setup_window, obscured, 0 pieces,
    // bounding box in the first pair.
    cmd(g, 0x1e5, 64);
    for v in [660, 400, 300, 1, 1, 0, (463 << 11) | 64, (959 << 10) | 660, 0, 0, 0, 0, 0, 0] { data(g, v); }
    cmd(g, 0x104, fl(1.0));
    for v in [0.0f32, 0.0, 1.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(gl_px(g, 100, 150), 0xff, "CID 1: the root's visible part");
    assert_ne!(gl_px(g, 300, 150), 0xff, "CID 0: a window on top, untouched");
}

/// twilight stars: sboxf (0x053: x1; DATA y1, x2, y2, f32) and sboxfi
/// (0x4053 / 0x41DF, integers) fill the screen-aligned box between the
/// transformed corners in the current colour.
#[test]
fn iris_sboxf_fills_box() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x053, fl(10.0));
    for v in [20.0f32, 40.0, 30.0] { data(g, fl(v)); }
    cmd(g, 0x4053, 100);
    for v in [50, 90, 60] { cmd(g, 0x41df, v); }
    g.wait_idle();
    assert_eq!(gl_px(g, 25, 25), 0xffffff, "sboxf inside");
    assert_eq!(gl_px(g, 45, 25), 0, "sboxf right of the box");
    assert_eq!(gl_px(g, 95, 55), 0xffffff, "sboxfi inside");
    assert_eq!(gl_px(g, 95, 65), 0, "sboxfi above the box");
}

/// IRIX 4.0.5's libgl sends DATA to FIFO word 0, with the same modifier
/// bits as later releases put on word 479: sboxfi is 0x4053 x1, then
/// 0x4000 y1, x2, y2 (the xdm login window's fill).
#[test]
fn iris_405_sboxfi_takes_its_corners_on_word_zero() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x4053, 100);
    for v in [50, 90, 60] { cmd(g, 0x4000, v); }
    g.wait_idle();
    assert_eq!(gl_px(g, 95, 55), 0xffffff, "inside");
    assert_eq!(gl_px(g, 95, 65), 0, "above the box");
}

/// IRIS GL tmesh with swaptmesh (0x04B), the fan idiom from the IRIS GL
/// manual: bgntmesh; v(c); v(1); swaptmesh; v(2); swaptmesh; v(3); endtmesh
/// draws (1, c, 2) and (2, c, 3). Backseat Driver's road and terrain are
/// tmeshes full of swaps. Without the swap the second triangle is (1, 2, 3).
#[test]
fn iris_swaptmesh_fan() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x046, 0);
    cmd(g, 0x447, 0);
    let v = |g: &Gr2, x: f32, y: f32| for w in [x, y, 0.0] { cmd(g, 0xa63, fl(w)); };
    v(g, 100.0, 100.0); // centre
    v(g, 200.0, 100.0);
    cmd(g, 0x04b, 0);
    v(g, 200.0, 200.0);
    cmd(g, 0x04b, 0);
    v(g, 100.0, 200.0);
    cmd(g, 0x04a, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 170, 120), 0xffffff, "first wedge (1, c, 2)");
    assert_eq!(gl_px(g, 120, 170), 0xffffff, "second wedge (2, c, 3), around the centre");
}

/// Near-plane clipping (Backseat Driver's road and terrain): a ground quad
/// under a perspective camera runs from in front of the eye to behind it.
/// Dropping every triangle with a vertex behind the eye lost the whole
/// ground; clipped at z = -w, the visible part is drawn.
#[test]
fn gl_near_plane_clips_ground() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    // glFrustum(-1, 1, -1, 1, 1, 100) (column-major), identity modelview.
    let (n, f) = (1.0f32, 100.0f32);
    let proj = [n, 0., 0., 0., 0., n, 0., 0., 0., 0., -(f + n) / (f - n), -1., 0., 0., -2. * f * n / (f - n), 0.];
    for v in proj { cmd(g, 0x038, fl(v)); }
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x0000_ff00);
    // Ground at y = -1 from z = +5 (behind the eye) to z = -50.
    cmd(g, 0x1a4, 0);
    cmd(g, 0x5ae, 0);
    for p in [[-10.0f32, -1., 5.], [10., -1., 5.], [10., -1., -50.], [-10., -1., -50.]] {
        for x in p { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x041, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    // Window 400x300: the ground fills the lower half up to the horizon.
    assert_eq!(gl_px(g, 200, 20), 0xff00, "near ground, bottom centre");
    assert_eq!(gl_px(g, 200, 140), 0xff00, "far ground just below the horizon");
    assert_eq!(gl_px(g, 200, 250), 0, "sky");
}

/// Far-plane and user-plane clipping. A quad from z = -0.5 to z = -150
/// under glFrustum(near 1, far 100) is cut at the far plane, not drawn out
/// to its end with clamped depth. A user plane (0x02E / 0x02F, eye space,
/// x >= 0) removes the left half.
#[test]
fn gl_clip_far_and_user_planes() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    let (n, f) = (1.0f32, 100.0f32);
    let proj = [n, 0., 0., 0., 0., n, 0., 0., 0., 0., -(f + n) / (f - n), -1., 0., 0., -2. * f * n / (f - n), 0.];
    for v in proj { cmd(g, 0x038, fl(v)); }
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    let ground = |g: &Gr2| {
        cmd(g, 0x1a4, 0);
        cmd(g, 0x5ae, 0);
        for p in [[-10.0f32, -1., -0.5], [10., -1., -0.5], [10., -1., -150.], [-10., -1., -150.]] {
            for x in p { cmd(g, 0xa63, fl(x)); }
        }
        cmd(g, 0x041, 0);
        cmd(g, 0x465, 0);
    };
    cmd(g, 0x6913, 0x0000_ff00);
    ground(g);
    g.wait_idle();
    // Screen y of the far edge: y_ndc = -1/100 -> window 150 - 1.5 = 148.5.
    assert_eq!(gl_px(g, 200, 147), 0xff00, "ground just in front of the far plane");
    assert_eq!(gl_px(g, 200, 149), 0, "beyond the far plane: clipped");

    // User plane 0: x >= 0 in eye space.
    cmd(g, 0x6913, 0x00ff_0000);
    cmd(g, 0x02f, 0);
    for v in [1.0f32, 0., 0., 0.] { data(g, fl(v)); }
    cmd(g, 0x02e, 1);
    cmd(g, 0x02e, 0);
    ground(g);
    g.wait_idle();
    assert_eq!(gl_px(g, 300, 60), 0xff_0000, "right of x = 0: drawn");
    assert_eq!(gl_px(g, 100, 60), 0xff00, "left of x = 0: clipped (old colour)");
}

fn gl_identity_mv(g: &Gr2) {
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, v.to_bits()); }
}

/// A GL_POLYGON with more vertices than the vertex buffer (32) is drawn in
/// convex chunks from its first vertex: a 60-gon disc has no holes.
#[test]
fn gl_polygon_longer_than_buffer() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    gl_identity_mv(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x0f7, 0);
    cmd(g, 0x4f8, 0);
    for i in 0..60 {
        let a = i as f32 / 60.0 * std::f32::consts::TAU;
        for w in [200.0 + 100.0 * a.cos(), 150.0 + 100.0 * a.sin(), 0.0] { cmd(g, 0xa63, fl(w)); }
    }
    cmd(g, 0x0fc, 0);
    cmd(g, 0x0fd, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    for (x, y) in [(200, 150), (290, 150), (110, 150), (200, 240), (200, 60), (260, 210), (140, 90)] {
        assert_eq!(gl_px(g, x, y), 0xffffff, "inside the disc at ({x}, {y})");
    }
    assert_eq!(gl_px(g, 200, 255), 0, "outside");
}

/// A tmesh fan built with swaptmesh around one centre with more vertices
/// than the ring (8): the centre stays referenced and must not be
/// overwritten.
#[test]
fn gl_tmesh_long_swap_fan_keeps_centre() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    gl_identity_mv(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x046, 0);
    cmd(g, 0x447, 0);
    let v = |g: &Gr2, x: f32, y: f32| for w in [x, y, 0.0] { cmd(g, 0xa63, fl(w)); };
    v(g, 200.0, 150.0);
    for i in 0..=16 {
        let a = i as f32 / 16.0 * std::f32::consts::TAU;
        v(g, 200.0 + 100.0 * a.cos(), 150.0 + 100.0 * a.sin());
        if i < 16 {
            cmd(g, 0x04b, 0);
        }
    }
    cmd(g, 0x04a, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    for (x, y) in [(260, 160), (160, 200), (140, 120), (230, 90), (205, 145)] {
        assert_eq!(gl_px(g, x, y), 0xffffff, "wedge at ({x}, {y})");
    }
}

/// One polygon cut by three planes at once (near, right side, a user
/// plane): the clipped piece is drawn as one primitive, nothing outside.
#[test]
fn gl_polygon_clipped_by_several_planes() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    let (n, f) = (1.0f32, 100.0f32);
    let proj = [n, 0., 0., 0., 0., n, 0., 0., 0., 0., -(f + n) / (f - n), -1., 0., 0., -2. * f * n / (f - n), 0.];
    for v in proj { cmd(g, 0x038, fl(v)); }
    gl_identity_mv(g);
    // User plane: y <= 0.5 * -z (keeps the lower part), eye space.
    cmd(g, 0x02f, 0);
    for v in [0.0f32, -1.0, -0.5, 0.0] { data(g, fl(v)); }
    cmd(g, 0x02e, 1);
    cmd(g, 0x02e, 0);
    cmd(g, 0x6913, 0x0000_ff00);
    // Ground from behind the eye (z = 5) to z = -50, and far out to x = 200.
    cmd(g, 0x1a4, 0);
    cmd(g, 0x5ae, 0);
    for p in [[-10.0f32, -1., 5.], [200., -1., 5.], [200., -1., -50.], [-10., -1., -50.]] {
        for x in p { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x041, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 200, 20), 0xff00, "near ground");
    assert_eq!(gl_px(g, 395, 60), 0xff00, "right edge of the window (side plane)");
    assert_eq!(gl_px(g, 200, 250), 0, "sky");
}

/// A smooth-shaded quad is drawn as a fan of two triangles from its first
/// vertex, as a real Indy XZ shows it: the centre lies on the v0-v2
/// diagonal and takes the average of those two corners. Flat shading uses
/// the provoking vertex: the first one for polygons.
#[test]
fn gl_quad_gouraud_and_flat_provoking() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    gl_identity_mv(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x013, 1); // smooth
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for (c, p) in [([1.0f32, 0., 0.], [100.0f32, 100.]), ([0., 1., 0.], [300., 100.]),
                   ([0., 0., 1.], [300., 200.]), ([1., 1., 1.], [100., 200.])] {
        for x in c { cmd(g, 0x1982, fl(x)); }
        for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    let px = gl_px(g, 200, 150);
    let (r, gg, b) = (px & 0xff, (px >> 8) & 0xff, px >> 16);
    // Centre = average of v0 (red) and v2 (blue): (0.5, 0, 0.5).
    for c in [r, b] {
        assert!((120..=136).contains(&c), "centre {px:#08x}");
    }
    assert!(gg <= 4, "centre {px:#08x}: green comes from v1 and v3 only");
    assert!(gl_px(g, 101, 100) & 0xff >= 250, "near the red corner");

    cmd(g, 0x013, 0); // flat: polygon provoking vertex = first
    cmd(g, 0x0f7, 0);
    cmd(g, 0x4f8, 0);
    for (c, p) in [([1.0f32, 0., 0.], [100.0f32, 220.]), ([0., 1., 0.], [200., 220.]), ([0., 0., 1.], [150., 280.])] {
        for x in c { cmd(g, 0x1982, fl(x)); }
        for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0fc, 0);
    cmd(g, 0x0fd, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 150, 240), 0xff, "flat polygon: first vertex's red");
}

/// IRIX 5.3 "Gr2PixelDma: TIMEOUT gfx DMA did not complete (finish flag not
/// set)": the kernel polls version bit 1 (FIN2) in a counted loop right after
/// the VDMA of a pixel rectangle, while our HQ2 may still be drawing it. With
/// FIN2 awaited (acked just before), a version read stalls while the HQ2 has
/// work, so the kernel's very first poll already sees FIN2.
#[test]
fn kernel_pixel_dma_fin2_poll_waits_for_hq() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    let (rows, wpr) = (400u32, 320u32); // 1280 8-bit pixels per row
    w32(g, 0x6a04c, 0); // fin2 = 0
    cmd(g, PIXDMA_TO_SCREEN, 0);
    for v in [100, wpr * 4, rows, wpr, 0, 0] {
        w32(g, 0x40000, v);
    }
    for i in 0..rows * wpr {
        w32(g, 0x6a068, i.wrapping_mul(0x0101_0101));
    }
    assert_eq!(r32(g, 0x6a040) & 2, 2, "first poll after the DMA sees FIN2");
    // With the HQ2 idle and FIN2 set, reads return at once.
    assert_eq!(r32(g, 0x6a040) & 2, 2);
}

/// IRIS GL lrectwrite by pixel DMA (IRIX 5.3 MRI software, libgl): 0x0B5 = x; GE_DATA y, width, height, words/row,
/// flag, 0; 16-bit colour indices through HQ2_GEDMA, first pixel in the
/// high half; rows arrive top row first (the kernel's VDMA runs the
/// bottom-up lrectwrite array from its end), y = bottom of the rectangle;
/// FIN2 at the end. Unimplemented, it timed out the kernel ("Gr2PixelDma:
/// TIMEOUT") and got Xsgi killed.
#[test]
fn gl_pixel_dma_lrectwrite_ci16() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g); // window at screen (64, 660), 400x300
    cmd(g, 0x004, 10); // 12-bit colour index
    cmd(g, 0x005, 0xfff);
    w32(g, 0x6a04c, 0); // fin2 = 0
    cmd(g, 0x0b5, 4);
    for v in [10, 4, 2, 2, 0, 0] { w32(g, 0x40000, v); }
    for v in [0x0204_0205, 0x0206_0207, 0x0210_0211, 0x0212_0213] { w32(g, 0x6a068, v); }
    assert_eq!(r32(g, 0x6a040) & 2, 2, "FIN2 after the last row");
    g.wait_idle();
    assert_eq!(gl_px(g, 4, 11) & 0xfff, 0x204, "first DMA row is the top row");
    assert_eq!(gl_px(g, 7, 11) & 0xfff, 0x207);
    assert_eq!(gl_px(g, 5, 10) & 0xfff, 0x211, "second DMA row below it, at y");
    assert_eq!(gl_px(g, 8, 10) & 0xfff, 0, "past the width");

    // Zoomed (0x0B8): pixel zoom 2 x 2 from 0x0BB.
    for v in [0.0f32, 2.0, 2.0] { cmd(g, 0x0bb, v.to_bits()); }
    w32(g, 0x6a04c, 0);
    cmd(g, 0x0b8, 100);
    for v in [50, 2, 1, 1, 0, 0] { w32(g, 0x40000, v); }
    w32(g, 0x6a068, 0x0300_0301);
    assert_eq!(r32(g, 0x6a040) & 2, 2);
    g.wait_idle();
    assert_eq!(gl_px(g, 101, 51) & 0xfff, 0x300, "first pixel covers 2x2");
    assert_eq!(gl_px(g, 102, 50) & 0xfff, 0x301);
}

/// IRIX 4.0.5's libgl sends the same pixel DMA as 0x0B5 on 0x0B6 (pandora's
/// login icons, 16-bit colour indices); the kernel waits for FIN2 after it.
#[test]
fn gl_pixel_dma_0b6_draws_and_finishes() {
    let g = &live_gr2(Gr2Variant::Xz);
    start_405(g);
    gl_setup_window(g);
    cmd(g, 0x004, 10);
    cmd(g, 0x005, 0xfff);
    w32(g, 0x6a04c, 0);
    cmd(g, 0x0b6, 4);
    for v in [10, 4, 2, 2, 0, 0] { w32(g, 0x40000, v); }
    for v in [0x0204_0205, 0x0206_0207, 0x0210_0211, 0x0212_0213] { w32(g, 0x6a068, v); }
    assert_eq!(r32(g, 0x6a040) & 2, 2, "FIN2 after the last row");
    g.wait_idle();
    assert_eq!(gl_px(g, 4, 11) & 0xfff, 0x204);
    assert_eq!(gl_px(g, 5, 10) & 0xfff, 0x211);
}

/// A window partly off the left and bottom of the screen: 0x1E5 carries a
/// negative x (and y = 0x400 - (yorg + ysize) < 0). The visible part must be
/// drawn at the screen edge, not wrapped to the far right / top.
#[test]
fn gl_window_off_screen_left_bottom() {
    let g = &live_gr2(Gr2Variant::Xz);
    let fl = |v: f32| v.to_bits();
    // Window at screen (-50, -20), 200x100, one visible piece: x 0..149,
    // y 0..79 (GL y up).
    cmd(g, 0x1e5, (-50i32) as u32);
    for v in [(-20i32) as u32, 200, 100, 0x10, 0, 1, (149 << 11) | 0, (79 << 10) | 0, 0, 0, 0, 0, 0, 0] { data(g, v); }
    cmd(g, 0x03b, fl(1.0));
    for v in [0.0f32, 199.0, 0.0, 99.0, 1073741823.0, 1073741823.0] { data(g, fl(v)); }
    for v in [2.0 / 200.0, 0., 0., 0., 0., 2.0 / 100.0, 0., 0., 0., 0., -1., 0., -1., -1., 0., 1.0f32] { cmd(g, 0x038, fl(v)); }
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    // Fill the whole window (window coordinates 0..200 x 0..100).
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for p in [[0.0f32, 0.], [200., 0.], [200., 100.], [0., 100.]] {
        for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    let px = |x: usize, y: usize| g.vram()[y * FB_W + x] & 0xff_ffff;
    assert_eq!(px(0, 0), 0xffffff, "visible corner at the screen origin");
    assert_eq!(px(149, 79), 0xffffff, "far visible corner");
    assert_eq!(px(150, 40), 0, "right of the window");
    assert_eq!(px(1279 - 40, 40), 0, "nothing wrapped to the right edge");
}

/// The kernel queues 0x1E1 (save main) and starts its VDMA read of
/// HQ2_GEDMA at once. With work queued ahead of the save, a read that beat
/// the HQ2 got the end of the previous image and shifted the saved image by
/// one word; the restore was rejected and the other context's state stayed
/// live (ideas drawn in amesh's window, IRIX 6.5.22). GEDMA reads now wait
/// for the queued save.
#[test]
fn gl_context_save_read_waits_for_hq() {
    let g = &live_gr2(Gr2Variant::Xz);
    let fl = |v: f32| v.to_bits();
    let switch = |g: &Gr2, id: u32, state: u32| {
        cmd(g, 0x1f0, id);
        data(g, state);
        data(g, 0);
    };
    switch(g, 0x74, 0);
    gl_setup_window(g);
    g.wait_idle();
    // Plenty of work ahead of the switch and the save, so the HQ2 is busy.
    for _ in 0..3000 {
        for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    }
    switch(g, 0xe8, 0);
    cmd(g, 0x1e1, 0);
    // No wait: read the image the way the kernel's VDMA does.
    assert_eq!(r32(g, 0x6a068), 0x474c_4358, "first word read is the image header");
    assert_eq!(r32(g, 0x6a068), ((hq2::CX_WORDS - 2) * 4) as u32, "then the GlState size");
}

/// atlantis with ideas over the middle of its right side (clipping.log,
/// IRIX 6.5.22): the visible region is a C, and 0x1E5 carries it as two
/// pieces, [whole window, covered rectangle], obscured = 0. Read as a union
/// that is the whole window (atlantis drew over ideas); read as XOR (odd
/// coverage) it is the C. The L case (two disjoint pieces) is unchanged.
#[test]
fn gl_clip_pieces_are_xor() {
    let g = &live_gr2(Gr2Variant::Xz);
    let fl = |v: f32| v.to_bits();
    let piece = |x0: u32, x1: u32, yb: u32, yt: u32| [(x1 << 11) | x0, (yt << 10) | yb];
    let window = |g: &Gr2, pieces: &[[u32; 2]]| {
        cmd(g, 0x1e5, 60);
        for v in [566, 259, 320, 0, 0, pieces.len() as u32] { data(g, v); }
        for k in 0..4 {
            let p = pieces.get(k).copied().unwrap_or([0, 0]);
            data(g, p[0]);
            data(g, p[1]);
        }
    };
    let fill = |g: &Gr2, c: u32| {
        cmd(g, 0x03b, fl(1.0));
        for v in [0.0f32, 258.0, 0.0, 319.0, 1073741823.0, 1073741823.0] { data(g, fl(v)); }
        for v in [2.0 / 259.0, 0., 0., 0., 0., 2.0 / 320.0, 0., 0., 0., 0., -1., 0., -1., -1., 0., 1.0f32] { cmd(g, 0x038, fl(v)); }
        for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
        cmd(g, 0x6913, c);
        cmd(g, 0x0f3, 0);
        cmd(g, 0x4f5, 0);
        for p in [[0.0f32, 0.], [259., 0.], [259., 320.], [0., 320.]] {
            for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
        }
        cmd(g, 0x0f4, 0);
        cmd(g, 0x465, 0);
        g.wait_idle();
    };
    let px = |x: usize, y: usize| g.vram()[y * FB_W + x] & 0xff_ffff;
    // C: whole window + covered rectangle (the exact 8.926 s packet).
    window(g, &[piece(60, 318, 566, 885), piece(165, 318, 582, 865)]);
    fill(g, 0x00ff_ffff);
    assert_eq!(px(100, 700), 0xffffff, "left strip visible");
    assert_eq!(px(250, 875), 0xffffff, "top band visible");
    assert_eq!(px(250, 570), 0xffffff, "bottom band visible");
    assert_eq!(px(250, 700), 0, "under ideas: not drawn");
    // L: two disjoint pieces (the 11.617 s packet) = their union.
    window(g, &[piece(60, 318, 704, 885), piece(60, 156, 566, 703)]);
    fill(g, 0x0000_ff00);
    assert_eq!(px(250, 800), 0x00ff00, "top band");
    assert_eq!(px(100, 600), 0x00ff00, "bottom-left strip");
    assert_eq!(px(250, 600), 0, "covered corner: never drawn");
}

/// GL lines are one RE3 SMOOTH primitive stepping DX / DY from a subpixel
/// start (not a horizontal span): a smooth diagonal line gets its colour
/// iterated, keeps to the right pixels, and is clipped by the window's
/// pieces through RE3's scissor (XOR: C-shaped atlantis packet).
#[test]
fn gl_line_is_one_re3_primitive() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g); // window at (64, 660), 400x300
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x013, 1); // smooth
    cmd(g, 0x17c, 0);
    cmd(g, 0x456, 0);
    for (c, p) in [([1.0f32, 0., 0.], [10.5f32, 10.5]), ([0., 0., 1.], [110.5, 60.5])] {
        for x in c { cmd(g, 0x1982, fl(x)); }
        for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x057, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    // Slope 1/2 from (10, 10): pixel (10 + 2k, 10 + k).
    assert_eq!(gl_px(g, 10, 10) & 0xff, 0xff, "start pixel red");
    assert_ne!(gl_px(g, 50, 30), 0, "middle on the line");
    let mid = gl_px(g, 50, 30);
    assert!((mid & 0xff) > 0x40 && (mid >> 16) > 0x40, "colour iterated: {mid:#08x}");
    assert_eq!(gl_px(g, 50, 31), 0, "one pixel wide");
    assert_eq!(gl_px(g, 110, 60), 0, "last point not drawn");
}

/// Y-major line drawn downwards: DY = -1.0, DX = slope, SUBPIXEL holds the x
/// start fraction in 1/16 pixel. From (25.5, 110.5) to (20.5, 10.5): the
/// pixel at row y is x = floor(25.5 - 0.05 * (110 - y)).
#[test]
fn gl_line_steep_downwards() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x17c, 0);
    cmd(g, 0x456, 0);
    for p in [[25.5f32, 110.5], [20.5, 10.5]] {
        for x in [p[0], p[1], 0.0] { cmd(g, 0xa63, fl(x)); }
    }
    cmd(g, 0x057, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    for y in [110, 90, 60, 30, 11] {
        let x = (25.5f32 - 0.05 * (110 - y) as f32).floor() as i32;
        assert_eq!(gl_px(g, x, y), 0xffffff, "row {y} at x {x}");
        assert_eq!(gl_px(g, x + 1, y), 0, "one pixel wide at row {y}");
    }
    assert_eq!(gl_px(g, 20, 10), 0, "last point not drawn");
}

/// Kernel pixel-DMA read as Xsgi's image read drives it for large
/// rectangles (XGetImage, readximage.log): PIXEL_LAYOUT; fin2 = 0; 0x152 x;
/// GE_DATA y, width, rows, words/row, flag, 0; the VDMA then reads the
/// packed rows (top first, X-style y) from HQ2_GEDMA and waits for FIN2.
/// Before IRIS knew 0x152 the reads got zeros, FIN2 never came and the
/// kernel reset the board.
#[test]
fn ddx_dma_read_pixels_streams_gedma_and_sets_fin2() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_PUT_IMAGE, 100);
    for v in [50, 6, 2, 2, 2, 0] { data(g, v); }
    for v in [0x01020304u32, 0x05060000, 0x11121314, 0x15160000, 0xdeadbeef, 0xdeadbeef] {
        data(g, v);
    }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    cmd(g, X2D_PIXEL_LAYOUT, 2);
    data(g, 0);
    w32(g, 0x6a04c, 0);
    cmd(g, PIXDMA_FROM_SCREEN, 100);
    for v in [50, 6, 2, 2, 0, 0] { cmd(g, 0, v); }
    // No wait: read the way the VDMA does, right after the header.
    let words: Vec<u32> = (0..4).map(|_| r32(g, 0x6a068)).collect();
    assert_eq!(words, vec![0x0102_0304, 0x0506_0000, 0x1112_1314, 0x1516_0000]);
    assert_eq!(r32(g, 0x6a040) & 2, 2, "FIN2 after the transfer");
}

/// A GEDMA read with nothing produced and the HQ2 idle is an overrun: 0,
/// not a hang. (With the HQ2 busy it waits instead; see the save test.)
#[test]
fn gedma_read_with_hq_idle_is_an_overrun() {
    let g = &live_gr2(Gr2Variant::Xz);
    g.wait_idle();
    assert_eq!(r32(g, 0x6a068), 0);
}

fn gl_dma_read(g: &Gr2, x: u32, y: u32, w: u32, rows: u32) -> Vec<u32> {
    w32(g, 0x6a04c, 0);
    cmd(g, super::hq2::GLDMA_FROM_WINDOW, x);
    for v in [y, w, rows, w, 0, 0] { cmd(g, 0, v); }
    let words = (0..w * rows).map(|_| r32(g, 0x6a068)).collect();
    assert_eq!(r32(g, 0x6a040) & 2, 2, "FIN2 after the transfer");
    words
}

/// glReadPixels RGBA through the kernel pixel DMA (libglcore, readback.log): 0x10A read source; 0x0AC x;
/// GE_DATA y (window-relative, bottom row), width, rows, words/row, 0, 0.
/// 24-bit RGB: one pixel per word as 0xAABBGGRR (the order 0x0B5 takes),
/// alpha 0xFF; rows go out top first.
#[test]
fn gl_dma_read_rgb24_top_row_first() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    gl_quad3(g, [1., 0., 0.], [[0., 0., 0.], [400., 0., 0.], [400., 150., 0.], [0., 150., 0.]]);
    gl_quad3(g, [0., 0., 1.], [[0., 150., 0.], [400., 150., 0.], [400., 300., 0.], [0., 300., 0.]]);
    for v in [0, 0] { cmd(g, 0x10a, v); }
    let (red, blue) = (0xff00_00ff, 0xffff_0000);
    assert_eq!(gl_dma_read(g, 10, 148, 2, 4), vec![blue, blue, blue, blue, red, red, red, red]);
}

/// Double-buffered 12-bit RGB (BIND_CONTEXT 2): GL_BACK draws with the write
/// masks 0xFFF000 / 0x000FFF, so in swap state 0 the back buffer is bank 1.
/// A back read (0x10A = 0, 1) returns it with the nibbles widened; a front
/// read returns bank 0.
#[test]
fn gl_dma_read_rgb12_back_and_front_banks() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 2);
    for v in [0x00ff_f000, 0x0000_0fff] { cmd(g, 0x10b, v); }
    cmd(g, 0x011, 0);
    gl_quad3(g, [1., 0.5, 0.], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    for v in [0, 1] { cmd(g, 0x10a, v); }
    let back = gl_dma_read(g, 20, 20, 1, 1);
    assert_eq!(back[0] & 0xff00_00ff, 0xff00_00ff, "back: red nibble 0xF widened to 0xFF, alpha 0xFF");
    assert_eq!(back[0] & 0x00ff_0000, 0, "back: no blue");
    for v in [0, 0] { cmd(g, 0x10a, v); }
    assert_eq!(gl_dma_read(g, 20, 20, 1, 1), vec![0xff00_0000], "front bank untouched");
}

/// XGetImage of a 12-bit double-buffered window (cap.log, glprim --scene
/// quadrants --db): Xsgi's 12-bit image read sets MODE 0x1002 and ROP flag = the
/// window's buffer * 8, reads 32-bit words by 0x152 and keeps the low
/// nibble of each byte. So the read returns the flagged bank as 8:8:8 with
/// the nibbles replicated, not the raw 24 bits of both banks.
#[test]
fn ddx_dma_read_rgb12_takes_the_flagged_bank() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 2);
    cmd(g, 0x011, 0);
    // Bank 0 red, bank 1 blue (12-bit: R 3:0, G 7:4, B 11:8).
    for v in [0x0000_0fff, 0x0000_0fff] { cmd(g, 0x10b, v); }
    gl_quad3(g, [1., 0., 0.], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    for v in [0x00ff_f000, 0x00ff_f000] { cmd(g, 0x10b, v); }
    gl_quad3(g, [0., 0., 1.], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    let read = |buffer: u32| {
        cmd(g, X2D_SESSION_START, 0);
        cmd(g, X2D_PLANE_SELECT, 0x1002);
        cmd(g, X2D_FG_ALU, 0);
        for v in [0xff_ffff, 3, buffer * 8] { data(g, v); }
        cmd(g, X2D_PIXEL_LAYOUT, 0);
        data(g, 0);
        w32(g, 0x6a04c, 0);
        // Screen x 100, X-style y 1023 - 700 (inside the window).
        cmd(g, PIXDMA_FROM_SCREEN, 100);
        for v in [1023 - 700, 1, 1, 1, 0, 0] { cmd(g, 0, v); }
        let w = r32(g, 0x6a068);
        (w & 0xf) | ((w & 0xf00) >> 4) | ((w & 0xf0000) >> 8)
    };
    assert_eq!(read(0), 0x00f, "buffer 0: red as an X 12-bit pixel");
    assert_eq!(read(1), 0xf00, "buffer 1: blue");
}

fn ddx_12bit_setup(g: &Gr2, planemask: u32, buffer: u32) {
    use super::hq2::*;
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1002);
    cmd(g, X2D_FG_ALU, 0);
    for v in [planemask, 3, buffer.wrapping_mul(8)] { data(g, v); }
}

/// 12-bit TrueColor windows (MODE 0x1002): the buffers stay put in VRAM
/// (bank 0 = bits 11:0, bank 1 = bits 23:12) and the ROP flag (dbc buffer
/// * 8) says which one X draws into. A GC pixel is the visual's 12-bit
/// value (R 3:0, G 7:4, B 11:8).
#[test]
fn ddx_12bit_fill_goes_to_the_flagged_bank() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    // Solid rect, X-style y: (10, 1023 - 20) .. (13, 1023 - 20).
    let rect = |g: &Gr2, fg: u32, pm: u32, buffer: u32| {
        ddx_12bit_setup(g, pm, buffer);
        cmd(g, X2D_FG_ALU, fg);
        for v in [pm, 3, buffer.wrapping_mul(8)] { data(g, v); }
        cmd(g, X2D_FILL_BOXES, 0);
        for v in [10, 1023 - 20, 14, 1023 - 19] { data(g, v); }
        cmd(g, X2D_PRIM_TERMINATOR, 0);
        g.wait_idle();
    };
    rect(g, 0x00f, 0xff_ffff, 0);
    assert_eq!(pixel(g, 11, 20), 0x00_000f, "buffer 0 only, even with an all-ones plane mask");
    rect(g, 0xf00, 0xfff, 1);
    assert_eq!(pixel(g, 11, 20), 0xf0_000f, "buffer 1: the low mask moved up");
    // dbc -1: the DDX doubles the mask itself.
    rect(g, 0x0f0, 0xff_ffff, u32::MAX);
    assert_eq!(pixel(g, 11, 20), 0x0f_00f0, "both buffers");
}

/// Image words in 12-bit mode come widened by the DDX (Xsgi's 12-bit image draw:
/// (x & 0xF) << 4 | (x & 0xF0) << 8 | (x & 0xF00) << 12) and land as the
/// 12-bit pixel.
#[test]
fn ddx_12bit_image_word_is_widened_pixel() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    ddx_12bit_setup(g, 0xfff, 0);
    let widen = |x: u32| ((x & 0xf) << 4) | ((x & 0xf0) << 8) | ((x & 0xf00) << 12);
    cmd(g, X2D_PUT_IMAGE, 100);
    for v in [50, 2, 1, 2, 0, 0] { data(g, v); }
    for v in [widen(0x123), widen(0xabc)] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    assert_eq!(pixel(g, 100, 1023 - 50), 0x123);
    assert_eq!(pixel(g, 101, 1023 - 50), 0xabc);
}

/// A 2D 12-bit draw must not leave the RE3 in 12-bit mode for a 24-bit GL
/// window drawn next.
#[test]
fn gl_24bit_after_ddx_12bit_draw() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    ddx_12bit_setup(g, 0xfff, 0);
    cmd(g, X2D_FILL_BOXES, 0);
    for v in [0, 0, 2, 2] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    gl_quad3(g, [1., 0.5, 0.25], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    g.wait_idle();
    assert_eq!(gl_px(g, 20, 20), 0x40_80ff);
}

/// glIndexi in a colour-index window (gr_osview, IRIX 6.5.22, grosview.log):
/// IDX_INT_SOURCE|C1|0x0FE (0x70FE) carries the index before each Begin; vertices
/// (V2|IDX_VERTEX_CONSUME 0x1263) carry no colour. Ignoring 0x0FE drew every bar in the
/// default colour (index 255): a black window.
#[test]
fn gl_index_sets_ci_colour() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    let quad = |g: &Gr2, index: u32, x0: f32, x1: f32| {
        cmd(g, 0x70fe, index);
        cmd(g, 0x0f3, 0);
        cmd(g, 0x4f5, 0);
        for (x, y) in [(x0, 10.0f32), (x1, 10.0), (x1, 20.0), (x0, 20.0)] {
            cmd(g, 0x1263, fl(x));
            cmd(g, 0x1263, fl(y));
        }
        cmd(g, 0x0f4, 0);
        cmd(g, 0x465, 0);
    };
    quad(g, 5, 10.0, 20.0);
    quad(g, 6, 30.0, 40.0);
    // The float form (C1|0x0FE) too.
    cmd(g, 0x30fe, fl(7.0));
    cmd(g, 0x0f3, 0);
    cmd(g, 0x4f5, 0);
    for (x, y) in [(50.0f32, 10.0f32), (60.0, 10.0), (60.0, 20.0), (50.0, 20.0)] {
        cmd(g, 0x1263, fl(x));
        cmd(g, 0x1263, fl(y));
    }
    cmd(g, 0x0f4, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    assert_eq!(gl_px(g, 15, 15) & 0xff, 5);
    assert_eq!(gl_px(g, 35, 15) & 0xff, 6);
    assert_eq!(gl_px(g, 55, 15) & 0xff, 7);
}

/// glRasterPos + glBitmap (gr_osview labels, grosview.log): 0x105 x; DATA
/// y, z, w. 0x18C x6: (16 << 16) | 7, xorig, yorig, xmove, ymove, 1; then 9
/// DATA rows, top row first (bottom-first drew the labels upside down), MSB
/// leftmost. The raster then moves by xmove: the second glyph lands 7
/// pixels to the right.
#[test]
fn gl_bitmap_draws_at_raster_and_advances() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x70fe, 9);
    cmd(g, 0x105, fl(20.0));
    for v in [30.0f32, 0.0, 1.0] { data(g, fl(v)); }
    let glyph = |g: &Gr2| {
        for v in [(16u32 << 16) | 7, fl(0.0), fl(0.0), fl(7.0), fl(0.0), 1] { cmd(g, 0x18c, v); }
        // Top row (first): pixels 0..3; bottom row (row 6): leftmost only.
        for r in 0..9u32 {
            data(g, match r { 0 => 0xf000_0000, 6 => 0x8000_0000, _ => 0 });
        }
    };
    glyph(g);
    glyph(g);
    g.wait_idle();
    assert_eq!(gl_px(g, 20, 30) & 0xff, 9, "bottom-left pixel at the raster position");
    assert_eq!(gl_px(g, 21, 30) & 0xff, 0);
    assert_eq!(gl_px(g, 23, 36) & 0xff, 9, "top row, 4 pixels wide");
    assert_eq!(gl_px(g, 24, 36) & 0xff, 0);
    assert_eq!(gl_px(g, 27, 30) & 0xff, 9, "second glyph after xmove 7");
}

/// glClearIndex + glClear in a colour-index window (gr_osview: C1|0x104 =
/// 0x3104, index 46.0; DATA 0, 0, 0). Unimplemented, the window kept
/// whatever was under it.
#[test]
fn gl_index_clear_fills_window_with_index() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x3104, 46.0f32.to_bits());
    for _ in 0..3 { data(g, 0); }
    g.wait_idle();
    assert_eq!(gl_px(g, 0, 0) & 0xff, 46);
    assert_eq!(gl_px(g, 399, 299) & 0xff, 46);
}

/// BIND_CONTEXT 9 = 8-bit colour index (gr_osview). The index lands in the
/// low byte (and the byte above, for the other 8-bit buffer's mask), blending
/// is off in CI, and a 0x0AC read returns the index, not RGB.
#[test]
fn gl_ci8_draw_and_read() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 9);
    for v in [0xff, 0xff] { cmd(g, 0x10b, v); }
    cmd(g, 0x70fe, 0x2a);
    gl_quad3(g, [0x2a as f32 / 255.0, 0., 0.], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    g.wait_idle();
    assert_eq!(gl_px(g, 20, 20) & 0xff, 0x2a);
    for v in [0, 0] { cmd(g, 0x10a, v); }
    // 4 pixels per word (8-bit), MSB first.
    w32(g, 0x6a04c, 0);
    cmd(g, super::hq2::GLDMA_FROM_WINDOW, 20);
    for v in [20, 4, 1, 1, 0, 0] { cmd(g, 0, v); }
    assert_eq!(r32(g, 0x6a068), 0x2a2a_2a2a);
}

/// BIND_CONTEXT 1 = 8-bit 3:3:2 TrueColor (R 7:5, B 4:3, G 2:0).
#[test]
fn gl_rgb8_packs_332() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 1);
    for v in [0xff, 0xff] { cmd(g, 0x10b, v); }
    cmd(g, 0x011, 0);
    gl_quad3(g, [1., 0., 1.], [[0., 0., 0.], [400., 0., 0.], [400., 300., 0.], [0., 300., 0.]]);
    g.wait_idle();
    assert_eq!(gl_px(g, 20, 20) & 0xff, 0xe0 | 0x18, "red + blue");
    for v in [0, 0] { cmd(g, 0x10a, v); }
    let w = gl_dma_read(g, 20, 20, 1, 1);
    assert_eq!(w, vec![0xffff_00ff], "read back widened, alpha 0xFF");
}

/// glBitmap's largest block (0x18E: 33 rows): a 20-row bitmap, top row
/// first.
#[test]
fn gl_bitmap_huge_block() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    cmd(g, 0x70fe, 3);
    cmd(g, 0x105, fl(50.0));
    for v in [50.0f32, 0.0, 1.0] { data(g, fl(v)); }
    for v in [(8u32 << 16) | 20, fl(0.0), fl(0.0), fl(9.0), fl(0.0), 1] { cmd(g, 0x18e, v); }
    for r in 0..33u32 {
        data(g, match r { 0 => 0xff00_0000, 19 => 0x8000_0000, _ => 0 });
    }
    g.wait_idle();
    assert_eq!(gl_px(g, 57, 69) & 0xff, 3, "top row (first) is 8 wide at y + 19");
    assert_eq!(gl_px(g, 50, 50) & 0xff, 3, "bottom row (20th) at the raster");
    assert_eq!(gl_px(g, 51, 50) & 0xff, 0);
}

/// IRIS GL writepixels (mandel, IRIX 6.5.22): cmov, then getcpos; a zero
/// status word made writepixels return without drawing (grey window),
/// so a valid position must read back positive. After the row it moves the
/// character position with 0x0D0 x; DATA y, 0 (window pixels).
#[test]
fn iris_getcpos_status_and_setcpos() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    for x in [0.0f32, 2.0, 0.0] { cmd(g, 0x866, fl(x)); }
    cmd(g, 0x068, 0);
    g.wait_idle();
    let sh = |i: u32| r32(g, (0x4022 + i) * 4);
    // Screen coordinates (window origin (64, 660)), as getorigin.
    assert_eq!((sh(0), sh(1)), (64, 662));
    assert!(sh(2) as i32 > 0, "valid position: positive status");
    cmd(g, 0x0cd, 0);
    g.wait_idle();
    assert_eq!((sh(0), sh(1)), (64, 660), "getorigin");
    cmd(g, 0x0d0, 64 + 100);
    data(g, 662);
    data(g, 0);
    cmd(g, 0x068, 0);
    g.wait_idle();
    assert_eq!((sh(0), sh(1)), (164, 662));
}

/// IRIS GL gRGBcolor / getcolor (solid.log; blast per frame): 0x0CF, Finish,
/// then libgl reads shram 0x4022..0x4024 and takes (w >> 11) & 0xff of each.
/// Answering nothing returned black.
#[test]
fn iris_get_color_reads_back_the_current_colour() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    // IRIS GL colour, three floats (conversion 3), all on the port's index.
    for v in [1.0f32, 0.5, 0.0] { cmd(g, 0x1913, fl(v)); }
    cmd(g, 0x0cf, 0);
    g.wait_idle();
    let sh = |i: u32| (r32(g, (0x4022 + i) * 4) >> 11) & 0xff;
    assert_eq!((sh(0), sh(1), sh(2)), (255, 128, 0));
}

/// IRIS GL writepixels row (mandel2.log): 0x0B1; 0x071 blocks of 16 words,
/// one colour index per word; 0x0B2 x; DATA y, width, width, flag; 0x0B3.
/// The chunk lands at window (x, y); flag set = right to left.
#[test]
fn iris_writepixels_fifo_chunk() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let chunk = |g: &Gr2, x: u32, y: u32, px: &[u32], flag: u32| {
        cmd(g, 0x0b1, 0);
        let mut block = px.to_vec();
        block.resize(16, 0);
        cmd(g, 0x071, block[0]);
        for &v in &block[1..] { data(g, v); }
        cmd(g, 0x0b2, x);
        for v in [y, px.len() as u32, px.len() as u32, flag] { data(g, v); }
        cmd(g, 0x0b3, 0);
    };
    chunk(g, 10, 20, &[5, 6, 7, 8], 0);
    chunk(g, 10, 21, &[5, 6, 7, 8], 1);
    g.wait_idle();
    let row = |y: i32| (10..14).map(|x| gl_px(g, x, y) & 0xff).collect::<Vec<_>>();
    assert_eq!(row(20), vec![5, 6, 7, 8]);
    assert_eq!(row(21), vec![8, 7, 6, 5]);
    assert_eq!(gl_px(g, 14, 20) & 0xff, 0, "only width pixels, not the padding");
}

/// IRIS GL rectzoom (snoop): 0x0BB = 0.0 on the token, the zooms on DATA
/// (OpenGL sends all three to the token; both forms must set the zoom).
#[test]
fn iris_rectzoom_token_then_data() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 10);
    cmd(g, 0x005, 0xfff);
    cmd(g, 0x0bb, 0.0f32.to_bits());
    for v in [3.0f32, 3.0] { data(g, v.to_bits()); }
    w32(g, 0x6a04c, 0);
    cmd(g, 0x0b8, 100);
    for v in [50, 2, 1, 1, 0, 0] { w32(g, 0x40000, v); }
    w32(g, 0x6a068, 0x0300_0301);
    assert_eq!(r32(g, 0x6a040) & 2, 2);
    g.wait_idle();
    assert_eq!(gl_px(g, 102, 52) & 0xfff, 0x300, "first pixel covers 3x3");
    assert_eq!(gl_px(g, 103, 50) & 0xfff, 0x301);
}

/// IRIS GL readpixels / lrectread (snoop): 0x0AD x; DATA y, w, h, 1, 0, 0.
/// The pixels land in shram from the mailbox (0x4022), one per word, rows
/// bottom first (as libglcore takes them), and the microcode
/// raises FIN3 itself (libgl polls without a Finish).
#[test]
fn iris_read_rect_to_mailbox_and_fin3() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 10);
    cmd(g, 0x005, 0xfff);
    w32(g, 0x6a04c, 0);
    cmd(g, 0x0b5, 4);
    for v in [10, 4, 2, 2, 0, 0] { w32(g, 0x40000, v); }
    for v in [0x0204_0205, 0x0206_0207, 0x0210_0211, 0x0212_0213] { w32(g, 0x6a068, v); }
    w32(g, 0x6b000, 0);
    cmd(g, 0x0ad, 5);
    for v in [10, 2, 2, 1, 0, 0] { data(g, v); }
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    let sh: Vec<u32> = (0..4).map(|i| r32(g, (0x4022 + i) * 4) & 0xfff).collect();
    assert_eq!(sh, vec![0x211, 0x212, 0x205, 0x206], "bottom row first, one pixel per word");
}

/// Zoomed pixel DMA (0x0B8, snoop's rectzoom 6 view): the kernel's
/// request-bit-0x10 path walks the lrectwrite array forward, so rows arrive
/// BOTTOM first (0x0B5 gets them top first). Drawn top-first, snoop's
/// magnified image was upside down.
#[test]
fn gl_pixel_dma_zoomed_rows_bottom_first() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 10);
    cmd(g, 0x005, 0xfff);
    for v in [0.0f32, 2.0, 2.0] { cmd(g, 0x0bb, v.to_bits()); }
    w32(g, 0x6a04c, 0);
    cmd(g, 0x0b8, 100);
    for v in [50, 2, 2, 1, 0, 0] { w32(g, 0x40000, v); }
    w32(g, 0x6a068, 0x0300_0301); // first DMA row
    w32(g, 0x6a068, 0x0310_0311); // second DMA row
    assert_eq!(r32(g, 0x6a040) & 2, 2);
    g.wait_idle();
    assert_eq!(gl_px(g, 100, 50) & 0xfff, 0x300, "first DMA row at the bottom (y 50..51)");
    assert_eq!(gl_px(g, 101, 51) & 0xfff, 0x300);
    assert_eq!(gl_px(g, 100, 52) & 0xfff, 0x310, "second row above it");
    assert_eq!(gl_px(g, 103, 53) & 0xfff, 0x311);
}

/// IRIS GL lmcolor(LMC_COLOR) (Graphics Library Programming Guide 9.6.4):
/// "if a color command follows the last normal before a primitive is drawn,
/// that primitive is not lighted". The desktop X-logo background redraws its
/// gradient with n3f once, then c3f per vertex, lighting still on from the
/// logo (xlogo.log): unlit it is blue, lit it was white. A normal after the
/// colour lights again; OpenGL colours (0x0??) do not unlight.
#[test]
fn iris_lmc_color_after_normal_is_unlit() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    // White material lit by a light along +z.
    for v in [0.0f32, 0.0, 0.0, 1.0] { cmd(g, 0x07a, fl(v)); }
    for t in [0x076u32, 0x078] { for _ in 0..3 { cmd(g, t, fl(0.0)); } }
    for v in [1.0f32, 1.0, 1.0, 1.0] { cmd(g, 0x07a, fl(v)); }
    cmd(g, 0x0db, 0);
    data(g, 1);
    for v in [0.0f32, 0.0, 0.0] { cmd(g, 0x081, fl(v)); } // LMC_COLOR
    let quad = |g: &Gr2, normal_last: bool| {
        cmd(g, 0x1a4, 0);
        cmd(g, 0x5ae, 0);
        if !normal_last {
            for v in [0.0f32, 0.0, 1.0] { cmd(g, 0x035, fl(v)); }
        }
        for (x, y) in [(10.0f32, 10.0f32), (60.0, 10.0), (60.0, 60.0), (10.0, 60.0)] {
            for c in [0.0f32, 0.0, 0.5] { cmd(g, 0x1913, fl(c)); }
            if normal_last {
                for v in [0.0f32, 0.0, 1.0] { cmd(g, 0x035, fl(v)); }
            }
            for v in [x, y, 0.0] { cmd(g, 0xa63, fl(v)); }
        }
        cmd(g, 0x041, 0);
        cmd(g, 0x465, 0);
        g.wait_idle();
    };
    quad(g, false);
    assert_eq!(gl_px(g, 30, 30), 0x80_0000, "colour after the normal: unlit, the vertex colour");
    quad(g, true);
    assert_ne!(gl_px(g, 30, 30), 0x80_0000, "normal after the colour: lit");
}

/// lmcolor(LMC_DIFFUSE) writes the colour into the active material; binding
/// another material afterwards replaces it (IRIS GL Programming Guide 9.6.4).
/// X-logo background, first frame (xlogo.log): diffuse tracking on, colour
/// gold, then the grey material is loaded and the logo is drawn with normals
/// only. It must be grey; substituting the current colour drew it gold.
#[test]
fn iris_lmcolor_change_lost_on_material_bind() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    // Light along +z, colour (1, 1, 1); only diffuse matters below.
    // As the trace: select light 0, end of list, list head 0, 1 light.
    for (a, v) in [(5.0f32, 0.0f32), (6.0, -1.0), (4.0, 0.0), (10.0, 1.0)] {
        cmd(g, 0x080, fl(a));
        cmd(g, 0x080, fl(v));
    }
    for _ in 0..3 { cmd(g, 0x07e, fl(1.0)); }
    for v in [0.0f32, 0.0, 1.0, 0.0] { cmd(g, 0x07f, fl(v)); }
    for t in [0x076u32, 0x078, 0x07c] { for _ in 0..3 { cmd(g, t, fl(0.0)); } }
    cmd(g, 0x0db, 0);
    data(g, 1);
    for v in [3u32, 0, 1] { cmd(g, 0x081, v); } // LMC_DIFFUSE
    for c in [1.0f32, 0.0, 0.0, 1.0] { cmd(g, 0x2113, fl(c)); } // red: into the material
    for v in [0.0f32, 1.0, 0.0, 1.0] { cmd(g, 0x07a, fl(v)); } // lmbind: green material
    cmd(g, 0x1a4, 0);
    cmd(g, 0x5ae, 0);
    for v in [0.0f32, 0.0, 1.0] { cmd(g, 0x035, fl(v)); }
    for (x, y) in [(10.0f32, 10.0f32), (60.0, 10.0), (60.0, 60.0), (10.0, 60.0)] {
        for v in [x, y, 0.0] { cmd(g, 0xa63, fl(v)); }
    }
    cmd(g, 0x041, 0);
    cmd(g, 0x465, 0);
    g.wait_idle();
    let p = gl_px(g, 30, 30);
    assert_eq!(p & 0xff, 0, "no red: the bind replaced the tracked colour ({p:06x})");
    assert!((p >> 8) & 0xff > 0x80, "green material ({p:06x})");
}

/// One OpenGL glDrawPixels row: 0x0A7 = packing,
/// 0x0BB = 0, zoom x, 1; 0x0B1; the words on 0x071 (+ DATA); 0x0B2 x;
/// DATA y, pixels, words, flag; 0x0B3.
fn gl_draw_row(g: &Gr2, pack: u32, zoom_x: f32, x: u32, y: u32, n: u32, words: &[u32]) {
    cmd(g, 0x0a7, pack);
    for v in [0.0f32, zoom_x, 1.0] { cmd(g, 0x0bb, v.to_bits()); }
    cmd(g, 0x0b1, 0);
    cmd(g, 0x071, words[0]);
    for &w in &words[1..] { data(g, w); }
    cmd(g, 0x0b2, x);
    for v in [y, n, words.len() as u32, 0] { data(g, v); }
    cmd(g, 0x0b3, 0);
}

/// Colour-index glDrawPixels of UNSIGNED_BYTE (pixtest --ci 8): four
/// indices a word, first in the MSB (0x0A7 = 2); an integer x zoom
/// replicates each pixel (libglcore repeats the rows itself).
#[test]
fn gl_draw_pixels_packed_indices_and_x_zoom() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 9); // MakeCurrent: 8-bit colour index
    gl_draw_row(g, 2, 1.0, 10, 20, 5, &[0x1122_3344, 0x5500_0000]);
    gl_draw_row(g, 2, 2.0, 10, 21, 3, &[0x0102_0300]);
    g.wait_idle();
    let row = |y: i32, n: i32| (10..10 + n).map(|x| gl_px(g, x, y) & 0xff).collect::<Vec<_>>();
    assert_eq!(row(20, 6), vec![0x11, 0x22, 0x33, 0x44, 0x55, 0]);
    assert_eq!(row(21, 7), vec![1, 1, 2, 2, 3, 3, 0]);
}

/// glCopyPixels: 0x0BB = 0, |zoom x|, |zoom y|;
/// 0x0BA 0; DATA source y, destination y, height, source x, destination x,
/// width (window coordinates). Each source pixel covers zoom x by zoom y.
#[test]
fn gl_copy_pixels_with_zoom() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    gl_draw_row(g, 0, 1.0, 10, 20, 3, &[0xff00_00ff, 0xff00_ff00, 0xffff_0000]);
    for v in [0.0f32, 2.0, 2.0] { cmd(g, 0x0bb, v.to_bits()); }
    cmd(g, 0x0ba, 0);
    for v in [20, 40, 1, 10, 50, 3] { data(g, v); }
    g.wait_idle();
    for y in [40, 41] {
        let row = (50..57).map(|x| gl_px(g, x, y)).collect::<Vec<_>>();
        assert_eq!(row, vec![0xff, 0xff, 0xff00, 0xff00, 0xff_0000, 0xff_0000, 0], "row {y}");
    }
    assert_eq!(gl_px(g, 50, 42), 0, "two rows only");
    assert_eq!(gl_px(g, 10, 20), 0xff, "source kept");
}

/// Colour-index clear with depth (IDX_INT_SOURCE|C1|0x0A0, pixtest --ci 8): integer
/// index 3; DATA 0, 0, 0, depth, ~0.
#[test]
fn gl_clear_index_and_depth() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 9);
    cmd(g, 0x70a0, 3);
    for v in [0, 0, 0, 0xf_ffff, 0xffff_ffff] { data(g, v); }
    g.wait_idle();
    assert_eq!(gl_px(g, 0, 0) & 0xff, 3);
    assert_eq!(gl_px(g, 399, 299) & 0xff, 3);
}

/// A z20 s4 visual (0x00E = 4): a depth read (0x10A = 2, 0; READ_BOX)
/// returns Z in bits 19:0 with the stencil above it in 23:20. libglcore's
/// depth reads drop everything above Z (Z write mask 0x0FFFFF).
#[test]
fn gl_depth_read_puts_4_bit_stencil_above_z() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x00e, 4);
    cmd(g, 0x004, 4);
    cmd(g, 0x70a0, 0);
    for v in [0, 0, 0, 0x1_2345, 0xffff_ffff] { data(g, v); }
    cmd(g, 0x0a1, 5);
    data(g, 0xf);
    cmd(g, 0x10a, 2);
    cmd(g, 0x10a, 0);
    cmd(g, 0x0a7, 0);
    w32(g, 0x6b000, 0);
    cmd(g, 0x0ad, 7);
    for v in [9, 1, 1, 1, 0, 0] { data(g, v); }
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    assert_eq!(r32(g, 0x4022 * 4), 0x51_2345);
}

/// 4-bit 1:2:1 TrueColor (Xsgi visual 0x24, MakeCurrent 0): R in bit 3, G
/// 2:1, B 0, in both 4-bit banks; reads widen it to 8 bits a component.
#[test]
fn gl_rgb4_clear_and_read() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 0);
    cmd(g, 0x104, 1.0f32.to_bits());
    for v in [0.5f32, 0.0, 1.0] { data(g, v.to_bits()); }
    g.wait_idle();
    assert_eq!(gl_px(g, 5, 5) & 0xff, 0xcc, "R | G 2 = 0xC in both banks");
    cmd(g, 0x10a, 0);
    cmd(g, 0x10a, 0);
    cmd(g, 0x0a7, 0);
    w32(g, 0x6b000, 0);
    cmd(g, 0x0ad, 5);
    for v in [5, 1, 1, 1, 0, 0] { data(g, v); }
    let t = std::time::Instant::now();
    while r32(g, 0x6a040) & 1 == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "FIN3 never set");
    }
    assert_eq!(r32(g, 0x4022 * 4), 0xff00_aaff);
}

/// A software fragment on a colour-index visual (pixtest --ci 12, FLOAT
/// indices): IDX_INT_SOURCE 0x02B x + 6144; IDX_INT_SOURCE DATA y + 6144, z; C1 DATA the index
/// (f32, libglcore adds 0.5); DATA 0, 0, 0. The index wraps to the visual.
#[test]
fn gl_fragment_colour_index() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 10); // 12-bit colour index
    for (x, i) in [(3u32, 17.5f32), (4, 4096.0 + 381.5)] {
        cmd(g, 0x402b, 6144 + x);
        cmd(g, 0x41df, 6144 + 7);
        cmd(g, 0x41df, 0);
        cmd(g, 0x31df, i.to_bits());
        for _ in 0..3 { data(g, 0); }
    }
    g.wait_idle();
    assert_eq!(gl_px(g, 3, 7) & 0xfff, 17);
    assert_eq!(gl_px(g, 4, 7) & 0xfff, 381);
}

/// HQ2 + RE3 throughput on smooth, Z-buffered triangles fed through the
/// FIFO as libglcore sends them (`--ignored --nocapture`; `GR2_BENCH_N`
/// triangles, default 20000, per size).
#[test]
#[ignore]
fn bench_gl_smooth_triangles() {
    let n: usize = std::env::var("GR2_BENCH_N").ok().and_then(|v| v.parse().ok()).unwrap_or(20000);
    let fl = |v: f32| v.to_bits();
    for size in [8.0f32, 32.0, 128.0] {
        let g = &live_gr2(Gr2Variant::Xz);
        gl_setup_window_z(g, 23);
        cmd(g, 0x013, 1);
        cmd(g, 0x014, 1);
        cmd(g, 0x024, 7);
        cmd(g, 0x00a, 0x7fffff);
        g.wait_idle();
        let mut t = std::time::Instant::now();
        // The first 1000 are a warm-up (shader compiles), not timed.
        for i in 0..n + 1000 {
            if i == 1000 {
                g.wait_idle();
                t = std::time::Instant::now();
            }
            let (x, y) = ((i * 37 % 250) as f32 + 10.0, (i * 53 % 150) as f32 + 10.0);
            cmd(g, 0x0f0, 0);
            cmd(g, 0x4f2, 0);
            for (c, p) in [([1.0f32, 0., 0.], [x, y, 0.]), ([0., 1., 0.], [x + size, y, 0.5]), ([0., 0., 1.], [x, y + size, -0.5])] {
                for v in c { cmd(g, 0x1982, fl(v)); }
                for v in p { cmd(g, 0xa63, fl(v)); }
            }
            cmd(g, 0x0f1, 0);
            cmd(g, 0x465, 0);
        }
        g.wait_idle();
        let s = t.elapsed().as_secs_f64();
        println!("{size:5} px legs: {:8.0} tris/s  {:6.1} Mpx/s", n as f64 / s, n as f64 * size as f64 * size as f64 / 2.0 / s / 1e6);
    }
}

/// IRIS GL drawmode(OVERDRAW) (Blender's toolbox, IRIX 5.3): MakeCurrent
/// 11, colour planes masked off (0x005 = 0), aux write mask 0x003 = 3 (the
/// 2-bit overlay, aux bits 1:0), then sboxfi / sboxi (0x4053 / 0x4052,
/// IDX_INT_SOURCE) in colour indices set by 0x7030. Only the overlay bits change;
/// sbox draws the outline alone.
#[test]
fn iris_overdraw_boxes_into_the_overlay_planes() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let ints = |g: &Gr2, tok: u32, v: [u32; 4]| {
        cmd(g, tok, v[0]);
        for &w in &v[1..] { cmd(g, 0x41df, w); }
    };
    cmd(g, 0x004, 11);
    cmd(g, 0x005, 0);
    cmd(g, 0x003, 3);
    cmd(g, 0x008, 1);
    cmd(g, 0x008, 0);
    cmd(g, 0x7030, 2);
    ints(g, 0x4053, [10, 10, 20, 20]);
    cmd(g, 0x7030, 1);
    ints(g, 0x4052, [30, 10, 40, 20]);
    // Back to normal drawing, as Blender does.
    cmd(g, 0x004, 2);
    cmd(g, 0x003, 0);
    g.wait_idle();
    let aux = |x: i32, y: i32| (g.vram()[((660 + y) as usize) * FB_W + (64 + x) as usize] >> 24) & 0xf;
    assert_eq!(aux(15, 15), 2, "filled box in the overlay");
    assert_eq!(gl_px(g, 15, 15), 0, "colour planes untouched");
    assert_eq!(aux(30, 15), 1, "outline left side");
    assert_eq!(aux(35, 20), 1, "outline top");
    assert_eq!(aux(35, 15), 0, "outline only, not filled");
    assert_eq!(aux(25, 15), 0, "between the boxes");
    assert_eq!(g.re3_reg(super::re3::RE3_AUX_PLANE_MASK), 0, "aux mask reset for 2D");
}

/// IRIS GL readsource (0x008 = plane, absolute bank) picks the bank a
/// rectcopy reads. Blender keeps its views in the back buffer and copies
/// them to the front with readsource bank 1 and write mask 0x000FFF; reading
/// bank 0 instead left those views black.
#[test]
fn iris_rectcopy_reads_the_readsource_bank() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    cmd(g, 0x004, 2); // MakeCurrent: 12-bit RGB
    cmd(g, 0x005, 0xfff000); // draw into bank 1 only
    cmd(g, 0x6913, 0x00ff_ffff); // cpack white
    cmd(g, 0x09e, 0); // clear
    cmd(g, 0x005, 0x000fff); // now bank 0 ...
    cmd(g, 0x008, 0);
    cmd(g, 0x008, 1); // ... reading bank 1
    cmd(g, 0x0ba, 0);
    for v in [20, 40, 1, 10, 50, 3] { data(g, v); }
    g.wait_idle();
    assert_eq!(gl_px(g, 50, 40), 0xfff_fff, "bank 1 copied into bank 0");
    assert_eq!(gl_px(g, 53, 40), 0xfff_000, "outside the copy bank 0 is untouched");
}

/// A composed-frame pin for GR2, with no guest. The icon tile scene
/// (`ddx_tile_large_icon`) draws a gradient of colour indices through the
/// HQ2 2-D path; XMAP DID 0 is 8-bit colour index through a CLUT ramp and the
/// DACs are the identity; `gr2comp::compose` is the scan-out the display
/// thread runs. Variants Xz and Extreme must give the same frame.
fn gr2_frame_hash(variant: Gr2Variant, gpu: bool) -> String {
    use super::gr2comp;
    use super::hq2::*;
    let g = &live_gr2(variant);
    tp_init(g);
    w32(g, 0x6c1a0 + 0x10, 0);
    w32(g, 0x6c1a0 + 0x14, 0);
    w32(g, 0x6c1a0 + 0x04, 0x8200_0000);
    w32(g, 0x6c1a0 + 0x14, 0x10);
    for i in 0..256u32 {
        w32(g, 0x6c1a0 + 0x10, i);
        for c in [(i * 3) as u8, (255 - i) as u8, (i * 7) as u8] {
            assert_eq!(g.write8(GR2_BASE + 0x6c1a0 + 0x08, c), BUS_OK);
        }
    }
    for dac in [0x6c0a0u32, 0x6c0c0, 0x6c0e0] {
        w32(g, dac, 0);
        for i in 0..256 {
            w32(g, dac + 4, i);
        }
        w32(g, dac, 4);
        w32(g, dac + 8, 0xff);
    }
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_AUX_PLANE_MASK, 0);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_TILE_BEGIN, 0x40);
    for v in [85, 67, 2, 0xd022] { data(g, v); }
    let mut words = Vec::new();
    for y in 0..67u32 {
        for w in 0..22u32 {
            let mut v = 0;
            for k in 0..4 {
                let x = w * 4 + k;
                let p = if x == 84 { 0xee } else if x < 84 { y + 1 } else { 0 };
                v |= p << (24 - 8 * k);
            }
            words.push(v);
        }
    }
    words.resize(1480, 0);
    cmd(g, X2D_TILE_CHUNK_FIRST, words[0]);
    for &v in &words[1..] { data(g, v); }
    cmd(g, X2D_TILE_FILL_RAGGED, 0);
    for v in [40, 210, 16, 16, 295, 83] { data(g, v); }
    g.wait_idle();
    let r = g.regs();
    let mut out = vec![0u32; gr2comp::OUT_STRIDE * 1024];
    #[cfg(feature = "wgpu")]
    if gpu {
        let dev = super::scanout::test_gpu().expect("an adapter");
        out = super::scanout::gpu_frame(&dev, g.vram(), &r.vc1, &r.xmap, &r.dac);
    } else {
        gr2comp::compose(g.vram(), &r.vc1, &r.xmap, &r.dac, &mut out);
    }
    #[cfg(not(feature = "wgpu"))]
    {
        assert!(!gpu);
        gr2comp::compose(g.vram(), &r.vc1, &r.xmap, &r.dac, &mut out);
    }
    let colours = crate::test_frame_pin::colour_count(1280, 1024, gr2comp::OUT_STRIDE, &out);
    assert!(colours > 20, "{colours} colours");
    crate::test_frame_pin::frame_hash(1280, 1024, gr2comp::OUT_STRIDE, &out)
}

#[test]
fn gr2_composed_frame_is_pinned() {
    let a = gr2_frame_hash(Gr2Variant::Xz, false);
    eprintln!("gr2 frame hash {a}");
    assert_eq!(a, gr2_frame_hash(Gr2Variant::Xz, false), "two runs");
    assert_eq!(a, gr2_frame_hash(Gr2Variant::Extreme, false), "Xz and Extreme");
    assert_eq!(a, "8522d00003541205becd1900df477acb6fdd992aab70ac125f451e5c5dca0999");
}

/// The same scene through the GPU scan-out gives the same frame.
#[cfg(feature = "wgpu")]
#[test]
fn gr2_composed_frame_is_pinned_on_the_gpu() {
    if super::scanout::test_gpu().is_none() {
        return;
    }
    assert_eq!(gr2_frame_hash(Gr2Variant::Xz, true), "8522d00003541205becd1900df477acb6fdd992aab70ac125f451e5c5dca0999");
}

/// An engine thread that panics is reported to the shell's hook and kept.
#[test]
fn a_panic_on_an_engine_thread_is_reported() {
    let g = Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = parking_lot::Mutex::new(tx);
    g.set_panic_hook(Box::new(move |m| {
        let _ = tx.lock().send(m.to_string());
    }));
    g.guarded("RE3", |_| panic!("boom"));
    let said = rx.try_recv().expect("the hook ran");
    assert!(said.contains("RE3 thread: boom"), "{said}");
    assert_eq!(g.panic_message().as_deref(), Some(said.as_str()));
    g.clear_panic();
    assert_eq!(g.panic_message(), None);
}

/// A shell asks what would wait before it makes the access, and for the time a time-limited stall ends.
/// The board is not started, so queued words stay queued and nothing moves behind the test.
#[test]
fn what_would_wait_matches_what_does_and_a_stall_names_its_end() {
    let g = Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    let waits = |off: u32, write: bool| g.access_would_wait(off, write);
    let busy_read = |off: u32| g.reg_read(off).status == BUS_BUSY;
    for off in [0x6a040, 0x6a068, 0x6c200, 0x6c600, 0x40000] {
        assert!(!waits(off, false) && !busy_read(off), "{off:#x}: nothing queued");
    }
    // Queued HQ2 words: the read port and an awaited FIN2 wait on them.
    assert_eq!(g.reg_write(0x6a04c, 0), BUS_OK, "FIN2 awaited");
    assert_eq!(g.reg_write(0x40000 + 4 * hq2::PUC_COLOR, 7), BUS_OK);
    assert!(waits(0x6a068, false) && busy_read(0x6a068), "read port empty, HQ2 has work");
    assert!(waits(0x6a040, false), "FIN2 awaited, HQ2 has work");
    assert_eq!(g.stall_deadline(), None, "no poll has been held yet");
    g.set_time(5);
    assert!(busy_read(0x6a040));
    assert_eq!(g.stall_deadline(), Some(5 + 2_000_000_000), "the poll gives up two seconds after its first stall");
    // A queued RE3 write: its registers read busy until it runs.
    assert_eq!(g.reg_write(0x6c200 + 4 * re3::RE3_LOGIC_OP as u32, 3), BUS_OK);
    assert!(waits(0x6c200, false) && busy_read(0x6c200));
    // A full queue refuses a store, and says so before one is made.
    let mut n = 0;
    while !waits(0x40000, true) {
        assert_eq!(g.reg_write(0x40000 + 4 * hq2::PUC_DATA, n), BUS_OK);
        n += 1;
    }
    assert_eq!(g.reg_write(0x40000 + 4 * hq2::PUC_DATA, 0), BUS_BUSY);
}

/// An outline box (sbox) whose far corner is off any screen: the edge sat at i32::MAX, `xb + 1` overflowed and the
/// row loop stepped two billion rows. Only the part inside the window draws.
#[test]
fn a_box_far_off_the_screen_is_clipped_not_walked() {
    let g = &live_gr2(Gr2Variant::Xz);
    gl_setup_window(g);
    let fl = |v: f32| v.to_bits();
    for v in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.0f32] { cmd(g, 0x037, fl(v)); }
    cmd(g, 0x6913, 0x00ff_ffff);
    cmd(g, 0x052, fl(10.0));
    for v in [20.0f32, 1e30, 1e30] { data(g, fl(v)); }
    cmd(g, 0x052, fl(-1e30));
    for v in [-1e30f32, 50.0, 30.0] { data(g, fl(v)); }
    g.wait_idle();
    assert_eq!(g.panic_message(), None);
    assert_eq!(gl_px(g, 30, 20), 0xffffff, "the near corner's edges draw");
    assert_eq!(gl_px(g, 30, 25), 0, "outline only");
}

/// A segment spanning more than any 16-bit coordinates can is dropped: walked, `2 * err` overflowed and
/// the walk ran for billions of steps. A segment after it still draws.
#[test]
fn a_line_longer_than_a_coordinate_can_span_is_dropped() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, hq2::X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 2);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_LINE_QUADS, 0);
    for v in [0, 0, 0x7fff_ffff, 0x7fff_ffff, 200, 300, 210, 300, 0, 0, 0, 0] { data(g, v); }
    cmd(g, X2D_PRIM_TERMINATOR, 0);
    g.wait_idle();
    assert_eq!(g.panic_message(), None);
    let px = |x: i32, y: i32| g.vram()[(1023 - y) as usize * FB_W + x as usize] & 0xff;
    assert_eq!(px(5, 5), 0, "the long segment is not drawn");
    assert!((200..=209).all(|x| px(x, 300) == 2), "the next one is");
}

/// A pixel read asks for rows * words-per-row words, both a guest's: the engine built that many in memory
/// before it sent them, so a huge one panicked or took the host's memory. One bigger than two frames is refused.
#[test]
fn a_pixel_read_of_an_absurd_size_is_refused() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, hq2::X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_PIXEL_LAYOUT, 2);
    data(g, 0);
    w32(g, 0x6a04c, 0);
    cmd(g, PIXDMA_FROM_SCREEN, 100);
    for v in [50, 6, 0x7fff_ffff, 0x7fff_ffff, 0, 0] { cmd(g, 0, v); }
    g.wait_idle();
    assert_eq!(g.panic_message(), None);
    assert_eq!(r32(g, 0x6a040) & 2, 0, "no FIN2: the request was refused");
    // The board still reads.
    w32(g, 0x6a04c, 0);
    cmd(g, PIXDMA_FROM_SCREEN, 100);
    for v in [50, 6, 1, 2, 0, 0] { cmd(g, 0, v); }
    let words: Vec<u32> = (0..2).map(|_| r32(g, 0x6a068)).collect();
    assert_eq!(words.len(), 2);
    assert_eq!(r32(g, 0x6a040) & 2, 2, "FIN2 after the one that is allowed");
}

/// Zero words a row passes a bound on the product, and the rows still counted four billion of them.
#[test]
fn a_pixel_read_of_many_empty_rows_is_refused_too() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    cmd(g, hq2::X2D_SESSION_START, 0);
    cmd(g, X2D_PIXEL_LAYOUT, 2);
    data(g, 0);
    let t = std::time::Instant::now();
    cmd(g, X2D_IMAGE_TO_SHRAM, 0);
    for v in [50, 6, 40, u32::MAX] { data(g, v); }
    g.wait_idle();
    assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
    assert_eq!(g.panic_message(), None);
}

/// Operands at the ends of their range, sent as a guest could: each used to overflow in a debug build
/// (a fault on the HQ2 thread) or keep the thread walking rows off the screen.
#[test]
fn operands_at_the_ends_of_their_range_are_bounded() {
    use super::hq2::*;
    let g = &live_gr2(Gr2Variant::Xz);
    let t = std::time::Instant::now();
    tp_init(g);
    cmd(g, X2D_SESSION_START, 0);
    cmd(g, X2D_PLANE_SELECT, 0x1009);
    cmd(g, X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] { data(g, v); }
    cmd(g, X2D_PIXEL_LAYOUT, 2);
    data(g, 0);
    // A screen-to-host read, a text-port copy and fills at the ends of the i32 range.
    cmd(g, X2D_IMAGE_TO_SHRAM, 2);
    for v in [0x7fff_fff0, 0x8000_0000, 40, 3] { data(g, v); }
    cmd(g, hq2::PUC_RECTCOPY, 0);
    for v in [0, 0, 0x8000_0000, 10, 10, 0, 0] { data(g, v); }
    cmd(g, hq2::PUC_COLOR, 1);
    cmd(g, hq2::PUC_RECTI2D, 0x8000_0000);
    for v in [0, 0x7fff_ffff, 5] { data(g, v); }
    cmd(g, hq2::PUC_RECTI2D, 0);
    for v in [0, 10, 0x7fff_ffff] { data(g, v); }
    // A copy of the largest rectangle, a tile of the largest sides and a stipple of the widest span.
    cmd(g, X2D_SCREEN_COPY, 0);
    for v in [0, 0, 32767, 32767, 0, 0, 0] { data(g, v); }
    cmd(g, X2D_TILE_BEGIN, 0x40);
    for v in [u32::MAX, u32::MAX, 3, 0xd022] { data(g, v); }
    cmd(g, X2D_TILE_FILL, 0);
    for v in [0x8000_0000, 0, 0x7fff_ffff, 0, 0x7fff_ffff, 0x7fff_ffff] { data(g, v); }
    // A GL window and scissor of the largest words, then a box.
    gl_setup_window(g);
    cmd(g, 0x1e5, 0x7fff_ffff);
    for v in [0x7fff_ffff, 0x7fff_ffff, 0x7fff_ffff, 0x10, 0, 0] { data(g, v); }
    for v in 0..8 { data(g, v & 1); }
    cmd(g, 0x4052, 10);
    for v in [10, 20, 20] { cmd(g, 0x41df, v); }
    g.wait_idle();
    assert_eq!(g.panic_message(), None);
    assert!(t.elapsed() < std::time::Duration::from_secs(10), "took {:?}", t.elapsed());
    // And the board draws after them.
    cmd(g, hq2::PUC_COLOR, 7);
    cmd(g, hq2::PUC_RECTI2D, 10);
    data(g, 20);
    data(g, 12);
    data(g, 21);
    g.wait_idle();
    assert_eq!(pixel(g, 11, 20), 7);
}

/// The IP22 kernel's flat-panel probe stores 0, 0x55 and 0xaa at +0x6c1e0 + idx and reads each back.
/// iris's boards keep what they always did (one word at +0x6c1c0, zeros after); a board configured with
/// the byte window holds what it was given; an Indigo-style board has no window.
#[test]
fn the_window_at_6c1c0_follows_the_board_configuration() {
    let built = |w| Gr2::build(Gr2Variant::Xz, Gr2Probe { aux_window: w, ..Gr2Variant::Xz.probe() }, crate::status::MachineStatus::detached(), None).unwrap();
    let legacy = built(AuxWindow::Legacy);
    assert_eq!(Gr2Variant::Xz.probe().aux_window, AuxWindow::Legacy, "iris's boards default to the old window");
    assert_eq!(legacy.write32(GR2_BASE + 0x6c1c0, 0xdead_beef), BUS_OK);
    assert_eq!(legacy.read32(GR2_BASE + 0x6c1c0).data, 0xdead_beef, "AB1 reads back its word");
    assert_eq!(legacy.write8(GR2_BASE + 0x6c1e0, 0x55), BUS_OK);
    assert_eq!(legacy.read8(GR2_BASE + 0x6c1e0).data, 0, "CC1 does not echo the probe");
    let g = &built(AuxWindow::Bytes);
    for idx in [0u32, 4, 8] {
        for v in [0u8, 0x55, 0xaa] {
            assert_eq!(g.write8(GR2_BASE + 0x6c1e0 + idx as u64, v), BUS_OK);
            assert_eq!(g.read8(GR2_BASE + 0x6c1e0 + idx as u64).data, v, "idx {idx} after {v:#x}");
        }
    }
    assert_eq!(g.write8(GR2_BASE + 0x6c1c0, 0x12), BUS_OK);
    assert_eq!(r32(g, 0x6c1c0), 0x12);
    let none = built(AuxWindow::None);
    assert_eq!(none.write32(GR2_BASE + 0x6c1c0, 0x1234), BUS_OK);
    assert_eq!(none.read32(GR2_BASE + 0x6c1c0).data, 0, "no window: nothing is kept");
    assert_eq!(none.write8(GR2_BASE + 0x6c1e0, 0x55), BUS_OK);
    assert_eq!(none.read8(GR2_BASE + 0x6c1e0).data, 0);
}

/// An access past the decoded registers reads 0 or is dropped, is counted, and is reported on a power
/// of two only.
#[test]
fn undecoded_accesses_read_zero_drop_and_are_counted() {
    let g = &Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    assert_eq!(g.write32(GR2_BASE + 0x3c0000, 0x1234), BUS_OK);
    assert_eq!(g.read32(GR2_BASE + 0x3c0000).data, 0);
    assert_eq!(r32(g, 0), 0, "the store did not land on a decoded word");
    assert_eq!(g.undecoded_accesses(), (1, 1));
    for _ in 0..9 {
        g.read32(GR2_BASE + 0x3f8004);
    }
    assert_eq!(g.undecoded_accesses(), (10, 1));
    let due: Vec<u32> = (1..=20).filter(|&n| report_due(n)).collect();
    assert_eq!(due, [1, 2, 4, 8, 16]);
}

/// The offsets an Entry board's probe touches in each of its four head windows read 0 and drop stores,
/// and are not counted as undecoded; the next word of a head and the window's edges still are.
#[test]
fn entry_probe_offsets_are_answered_quietly() {
    let g = &Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    for head in [0x3e0000, 0x3e8000, 0x3f0000, 0x3f8000] {
        for off in [0x0, 0xc, 0x14, 0x800] {
            assert_eq!(g.write32(GR2_BASE + head + off, 0x1234_5678), BUS_OK);
            assert_eq!(g.read32(GR2_BASE + head + off).data, 0, "{head:#x} + {off:#x}");
        }
    }
    assert_eq!(g.undecoded_accesses(), (0, 0));
    for off in [0x3dfffc, 0x3f0004, 0x3f0010, 0x3f0804, 0x3ffffc] {
        g.read32(GR2_BASE + off);
        g.write32(GR2_BASE + off, 0);
    }
    assert_eq!(g.undecoded_accesses(), (5, 5));
}

/// The first probe access after a reset is logged, whichever offset and direction; later ones are not.
#[test]
fn entry_probe_is_reported_once_per_reset() {
    let g = &Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached());
    assert_eq!(g.entry_probe_reports(), 0);
    g.write32(GR2_BASE + 0x3f000c, 0x1234_5678);
    g.write32(GR2_BASE + 0x3f0000, 0);
    g.read32(GR2_BASE + 0x3f0800);
    g.read32(GR2_BASE + 0x3e0014);
    assert_eq!(g.entry_probe_reports(), 1);
    g.power_on();
    g.read32(GR2_BASE + 0x3e0000);
    g.read32(GR2_BASE + 0x3f8014);
    assert_eq!(g.entry_probe_reports(), 2);
    g.read32(GR2_BASE + 0x3f0004);
    assert_eq!(g.entry_probe_reports(), 2, "an undecoded offset is not an Entry probe");
}

/// Drops every RE3 write: these tests read the interpreter's word accounting, not pixels.
struct NullSink;
impl hq2::Re3Sink for NullSink {
    fn reg(&mut self, _: usize, _: u32) {}
    fn copy(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
    fn finish(&mut self, _: usize) {}
    fn read_image(&mut self, _: &hq2::ReadImage, _: hq2::ReadDest) {}
    fn op(&mut self, _: u32, _: u64) {}
    fn shram(&mut self, _: usize, _: u32) {}
    fn gedma_out(&mut self, _: &[u32]) {}
}

fn engine() -> Box<hq2::Hq2Engine> {
    // SAFETY: the interpreter's state is plain data, valid when zeroed.
    unsafe { Box::<hq2::Hq2Engine>::new_zeroed().assume_init() }
}

/// Push (index, word) pairs and collect what the interpreter reports for each command it completes.
fn feed(e: &mut hq2::Hq2Engine, words: &[(u32, u32)]) -> Vec<String> {
    let mut log = Vec::new();
    for &(index, val) in words {
        e.push(index, val, &mut NullSink, Some(&mut |s: String| log.push(s)));
    }
    log
}

fn strays(log: &[String]) -> usize {
    log.iter().filter(|s| s.starts_with("stray DATA")).count()
}

/// Commands whose effect is not modelled still take exactly their words (counts from shipped binaries): the
/// command is done at its last word, and the next DATA word is a stray, not an argument.
#[test]
fn unmodelled_commands_take_exactly_their_words() {
    for (tok, n) in [(1u32, 1usize)] {
        let mut e = engine();
        let mut words = vec![(tok, 0)];
        words.extend((1..n).map(|_| (hq2::PUC_DATA, 0)));
        let log = feed(&mut e, &words);
        assert_eq!(log.len(), 1, "token {tok} completes at word {n}: {log:?}");
        assert!(log[0].contains(&format!("({n} words, not implemented)")), "token {tok}: {}", log[0]);
        let log = feed(&mut e, &[(hq2::PUC_DATA, 0)]);
        assert_eq!(strays(&log), 1, "token {tok}: word {} is not its argument", n + 1);
    }
}

/// Counts what reaches the RE3 and the finish flags.
#[derive(Default)]
struct CountSink {
    writes: usize,
    finishes: Vec<usize>,
}
impl hq2::Re3Sink for CountSink {
    fn reg(&mut self, _: usize, _: u32) { self.writes += 1; }
    fn copy(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) { self.writes += 1; }
    fn finish(&mut self, flag: usize) { self.finishes.push(flag); }
    fn read_image(&mut self, _: &hq2::ReadImage, _: hq2::ReadDest) { self.writes += 1; }
    fn op(&mut self, _: u32, _: u64) { self.writes += 1; }
    fn shram(&mut self, _: usize, _: u32) { self.writes += 1; }
    fn gedma_out(&mut self, _: &[u32]) { self.writes += 1; }
}

/// Slot 354: the token word is dropped, then five words a segment (pattern, x1, y1, x2, y2) until the next
/// token; the terminating 0xffff, 0, 0, 0, 0 group is one more. Nothing is drawn and no flag is raised, and the
/// command after the list parses.
#[test]
fn fast_line_takes_five_words_a_segment_and_draws_nothing() {
    let mut e = engine();
    let mut sink = CountSink::default();
    let mut log = Vec::new();
    let mut feed = |e: &mut hq2::Hq2Engine, words: &[(u32, u32)]| {
        for &(index, val) in words {
            e.push(index, val, &mut sink, Some(&mut |s: String| log.push(s)));
        }
    };
    let list = [[0x00ff, 10, 20, 110, 70], [0xaaaa, 300, 400, 5, 6], [0xffff, 0, 0, 0, 0]];
    let mut words = vec![(hq2::CMD_X_FAST_LINE, 0)];
    words.extend(list.iter().flatten().map(|&v| (hq2::PUC_DATA, v)));
    words.push((hq2::X2D_PRIM_TERMINATOR, 0));
    words.extend([(hq2::X2D_FG_ALU, 7), (hq2::PUC_DATA, 0xff), (hq2::PUC_DATA, 3), (hq2::PUC_DATA, 0)]);
    feed(&mut e, &words);
    assert_eq!(log, [
        "X_FAST_LINE segment 1 pattern=0x00ff (10, 20)-(110, 70) not drawn",
        "X_FAST_LINE segment 2 pattern=0xaaaa (300, 400)-(5, 6) not drawn",
        "X_FAST_LINE segment 3 pattern=0xffff (0, 0)-(0, 0) not drawn",
        "2D_PRIM_TERMINATOR 0x0",
        "2D_FG_ALU fg=0x7 planemask=0xff alu=3 flag=0x0",
    ]);
    assert_eq!(e.unimplemented_commands(), [hq2::CMD_X_FAST_LINE], "reported once, however many segments");
    assert_eq!(sink.writes, 0, "nothing reaches the RE3");
    assert!(sink.finishes.is_empty(), "slot 354 raises no finish flag: {:?}", sink.finishes);
    e.clear_runtime_diagnostics();
    assert!(e.unimplemented_commands().is_empty(), "a reset forgets it, so the next list is reported again");
}

/// 133 takes 2 words a dispatch.
#[test]
fn paired_commands_take_two_words_a_dispatch() {
    let mut e = engine();
    let log = feed(&mut e, &[(133, 0x40c0_0000), (133, 0x3f80_0000), (hq2::PUC_DATA, 0)]);
    assert_eq!(strays(&log), 1, "133 is a pair: {log:?}");
}

/// The raster-position token carries 4 operands with one microcode and none with another. The short form
/// ends where the next command starts, and that command is not lost: a 3-word normal follows intact.
#[test]
fn raster_position_takes_four_words_or_one() {
    let fl = |v: f32| v.to_bits();
    let rgb = [(0x1982, fl(0.25)), (0x1982, fl(0.5)), (0x1982, fl(0.75))];
    let mut e = engine();
    feed(&mut e, &rgb);
    let long = feed(&mut e, &[(0x105, fl(20.0)), (hq2::PUC_DATA, fl(30.0)), (hq2::PUC_DATA, 0), (hq2::PUC_DATA, fl(1.0))]);
    assert_eq!(long.len(), 1, "{long:?}");
    assert!(long[0].starts_with("GL_SET_RASTER_POS -> window"), "{long:?}");
    assert_eq!(strays(&feed(&mut e, &[(hq2::PUC_DATA, 0)])), 1, "the 4th word was the last");

    let mut e = engine();
    feed(&mut e, &rgb);
    let log = feed(&mut e, &[(0x105, 0), (0x10d, 0), (0x10d, 0), (0x10d, 0), (hq2::PUC_DATA, 0)]);
    assert!(log[0].starts_with("GL_SET_RASTER_POS (colour only)") && log[0].contains("colour (0.250, 0.500, 0.750)"), "{log:?}");
    assert_eq!(strays(&log), 1, "the normal took its 3 words: {log:?}");

    // A long form cut short is dropped, not read as the short form; UNSTALL ends a pending short form.
    let mut e = engine();
    feed(&mut e, &rgb);
    let log = feed(&mut e, &[(0x105, 0), (hq2::PUC_DATA, 0), (0x10d, 0)]);
    assert!(log.iter().all(|s| !s.contains("colour only")), "{log:?}");
    let mut e = engine();
    feed(&mut e, &rgb);
    let log = feed(&mut e, &[(0x105, 0), (hq2::HQ_TOKEN_UNSTALL, 0)]);
    assert!(log.len() == 1 && log[0].contains("colour only") && log[0].contains("(0.250, 0.500, 0.750)"), "{log:?}");
}

/// The trace labels of tokens 0x016, 0x017, 0x018 and 0x020.
#[test]
fn line_and_subpixel_tokens_have_their_labels() {
    for (tok, name) in [(0x016, "GL_LINE_STIPPLE_PATTERN"), (0x017, "GL_LINE_WIDTH"), (0x018, "GL_LINE_STIPPLE"), (0x020, "GL_POINT_SIZE")] {
        assert_eq!(hq2::index_label(tok), name);
    }
}

/// IRIX 4.0.5's token numbering: one higher than later releases in
/// 0x0A0..=0x0DC (zclear, finish, pixel DMA, read done, lighting), unchanged
/// below, modifier bits kept.
#[test]
fn irix_405_tokens_map_down_by_one() {
    use super::hq2::remap_405;
    assert_eq!(remap_405(0x0a0), 0x09f);
    assert_eq!(remap_405(0x0a4), 0x0a3);
    assert_eq!(remap_405(0x0b6), 0x0b5);
    assert_eq!(remap_405(0x0dc), 0x0db);
    assert_eq!(remap_405(0x40dc), 0x40db);
    for t in [0x000, 0x037, 0x083, 0x09e, 0x0dd, 0x1df, 0x4000, 0x6913] {
        assert_eq!(remap_405(t), t);
    }
}
