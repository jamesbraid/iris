//! Interpreter / JIT equivalence for the RE3 span shaders (`gr2-jit`), on the parity rig of `re3_scenes`.
//!
//! Two RE3s start identical: random VRAM and Z/stencil words. One draws
//! with the interpreter, the other with shaders compiled on first use
//! (`MODE_SYNC`). Every step picks a random pipeline configuration (each
//! key field uniformly, plus masks, scissor, WID, pattern bits, stencil and
//! Z data) and draws a few random SMOOTH, FLAT_5 and FLAT_20 spans through the
//! ordinary register path; after each step the two must agree word for
//! word: VRAM, the Z buffer and the span iterators. The test then asserts
//! that the JIT drew every span and that every value of every key field
//! was exercised. `GR2_JIT_SWEEP=<factor>` scales the steps (default 1 in
//! release, 0.15 in a debug build, where the full sweep takes over a minute
//! and the fewest steps that still draw every key value is about 0.05 of the
//! full count), `GR2_JIT_SEED` changes the seed.
//!
//! Run with `cargo test --release --features gr2-jit --lib re3_jit_tests`.

use super::re3::*;
use super::re3_jit::{self, Fmt, Pat, Prim, SpanKey, Wid, MODE_OFF, MODE_SYNC};
use super::re3_scenes::{self as scenes, SpanClass, Twin};
use std::collections::HashSet;

fn sweep_factor() -> f64 {
    let default = if cfg!(debug_assertions) { 0.15 } else { 1.0 };
    std::env::var("GR2_JIT_SWEEP").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn seed(salt: u64) -> u64 {
    std::env::var("GR2_JIT_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(0x5eed_6172) ^ salt
}

fn new_re3(mode: u32) -> Box<Re3> {
    let mut r = scenes::new_re3();
    r.jit.mode = mode;
    r
}

/// The rig's twin with the interpreter as the reference and the JIT as the subject.
struct Pair {
    twin: Twin,
    spans: u64,
}

impl std::ops::Deref for Pair {
    type Target = Twin;

    fn deref(&self) -> &Twin {
        &self.twin
    }
}

impl std::ops::DerefMut for Pair {
    fn deref_mut(&mut self) -> &mut Twin {
        &mut self.twin
    }
}

impl Pair {
    fn new(seed: u64) -> Pair {
        let mut twin = Twin::new(seed);
        twin.subject.jit.mode = MODE_SYNC;
        Pair { twin, spans: 0 }
    }

    fn reg(&mut self, r: usize, v: u32) {
        self.apply((r as u32, v as u64));
    }

    fn both(&mut self, f: impl Fn(&mut Re3)) {
        f(&mut self.twin.reference);
        f(&mut self.twin.subject);
    }

    /// A random pipeline configuration, every key field uniform.
    fn configure(&mut self) {
        let e = self.twin.scene.configure();
        self.twin.feed("configure", &e, false);
    }

    /// One random span of a random instruction; returns its key.
    fn span(&mut self) -> SpanKey {
        let e = self.twin.scene.span(SpanClass::Mixed);
        let (trigger, regs) = e.split_last().unwrap();
        self.twin.feed("span", regs, false);
        let prim = Prim::of_draw_op(trigger.1 as u32).unwrap();
        let key = re3_jit::key_of(&self.twin.subject, prim);
        self.twin.apply(*trigger);
        self.spans += 1;
        key
    }

    /// Every row a span changed is marked in both RE3s.
    fn assert_marked(&mut self, step: usize, key: &SpanKey) {
        self.twin.assert_marked(&format!("step {step} {key}"));
    }

    fn assert_same(&self, step: usize, key: &SpanKey) {
        self.twin.assert_same(&format!("step {step} {key}"));
    }
}

/// Every key field value the sweep drew, per field.
#[derive(Default)]
struct Coverage(HashSet<(&'static str, u64)>);

impl Coverage {
    fn add(&mut self, k: &SpanKey) {
        let f = &mut self.0;
        f.insert(("prim", k.prim as u64));
        f.insert(("fmt", k.fmt as u64));
        f.insert(("dither", k.dither as u64));
        f.insert(("rop", k.rop as u64));
        f.insert(("pat", k.pat as u64));
        f.insert(("wid", k.wid as u64));
        f.insert(("z", k.z.map_or(0, |z| z as u64 + 1)));
        if let Some(s) = k.stencil {
            f.insert(("sfunc", s.func as u64));
            f.insert(("sfail", s.fail as u64));
            f.insert(("szfail", s.zfail as u64));
            f.insert(("szpass", s.zpass as u64));
        }
        f.insert(("stencil", k.stencil.is_some() as u64));
        if let Some(b) = k.blend {
            f.insert(("bsrc", b.src as u64));
            f.insert(("bdst", b.dst as u64));
        }
        f.insert(("blend", k.blend.is_some() as u64));
    }

    fn assert_full(&self) {
        let want: &[(&str, u64)] = &[
            ("prim", Prim::ALL.len() as u64),
            ("fmt", Fmt::ALL.len() as u64),
            ("dither", 2),
            ("rop", 16),
            ("pat", Pat::ALL.len() as u64),
            ("wid", Wid::ALL.len() as u64),
            ("z", 9),
            ("sfunc", 8),
            ("sfail", 6),
            ("szfail", 6),
            ("szpass", 6),
            ("stencil", 2),
            ("bsrc", 6),
            ("bdst", 6),
            ("blend", 2),
        ];
        for &(field, n) in want {
            for v in 0..n {
                assert!(self.0.contains(&(field, v)), "key field {field} = {v} never drawn");
            }
        }
    }
}

#[test]
fn spans_match_the_interpreter() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(1));
    let mut cov = Coverage::default();
    let steps = (1500.0 * sweep_factor()) as usize;
    for step in 0..steps {
        p.configure();
        for _ in 0..4 {
            let k = p.span();
            cov.add(&k);
            p.assert_same(step, &k);
            p.assert_marked(step, &k);
        }
    }
    assert_eq!(p.subject.jit.hits, p.spans, "every span drawn by a shader");
    assert_eq!(p.reference.jit.hits, 0);
    cov.assert_full();
}

/// The rig's other scene classes: spans that revisit a pixel, start off screen or have no length, then
/// copies, Z fills and the host streams, which the sweep above does not draw.
#[test]
fn the_other_scene_classes_match_the_interpreter() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(7));
    for step in 0..(300.0 * sweep_factor()) as usize {
        p.configure();
        let scenes = [
            p.scene.span(SpanClass::Revisit),
            p.scene.span(SpanClass::OffScreen),
            p.scene.span(SpanClass::ZeroLength),
            p.scene.copy(),
            p.scene.zfill(),
            p.scene.host_write(),
            p.scene.host_read(),
        ];
        for (i, e) in scenes.iter().enumerate() {
            p.twin.feed(&format!("step {step} scene {i}"), e, false);
            p.twin.assert_same(&format!("step {step} scene {i}"));
            p.twin.assert_marked(&format!("step {step} scene {i}"));
        }
    }
    assert!(p.subject.jit.hits > 0, "no span reached a shader");
    assert_eq!(p.reference.jit.hits, 0);
}

/// The directed case of `rop_runs_before_dither_in_rgb12` (re3_tests): one
/// SMOOTH pixel through a shader gives the hand value and the interpreter's.
#[test]
fn rop_runs_before_dither_in_rgb12() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(3));
    p.both(|r| {
        r.set_pixfmt(PIXFMT_RGB12);
        r.vram[1] = 0x038 | 0x5a1 << 12;
    });
    for (reg, v) in [
        (RE3_LOGIC_OP, 6),
        (RE3_COLOR_PLANE_MASK, 0x00ff_ffff),
        (RE3_CLIP_X_HI, FB_W as u32 - 1),
        (RE3_CLIP_Y_HI, FB_H as u32 - 1),
        (RE3_DITHER_ON, 1),
        (RE3_RED_START, 0xc3 << 11),
        (RE3_GREEN_START, 0x28 << 11),
        (RE3_BLUE_START, 0x7f << 11),
        (RE3_CUR_X, 1),
        (RE3_CUR_Y, 0),
        (RE3_X_STEP, 1 << 14),
        (RE3_SPAN_LEN, 1),
    ] {
        p.reg(reg, v);
    }
    let key = re3_jit::key_of(&p.subject, Prim::of_draw_op(DRAW_SMOOTH).unwrap());
    p.reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
    assert_eq!(p.subject.jit.hits, 1);
    assert_eq!(p.subject.vram[1], 0x724 | 0x28c << 12);
    p.assert_same(0, &key);
}

/// The directed case of `logic_op_wins_over_blend` (re3_tests) through a
/// shader: ZERO/ZERO blending with XOR gives the XOR alone.
#[test]
fn logic_op_wins_over_blend() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(4));
    p.both(|r| {
        r.set_pixfmt(0);
        r.set_blend(1);
        r.vram[0] = 0x0f;
    });
    for (reg, v) in [
        (RE3_LOGIC_OP, 6),
        (RE3_COLOR_PLANE_MASK, 0x00ff_ffff),
        (RE3_CLIP_X_HI, FB_W as u32 - 1),
        (RE3_CLIP_Y_HI, FB_H as u32 - 1),
        (RE3_RED_START, 0xf0 << 11),
        (RE3_X_STEP, 1 << 14),
        (RE3_SPAN_LEN, 1),
    ] {
        p.reg(reg, v);
    }
    let key = re3_jit::key_of(&p.subject, Prim::of_draw_op(DRAW_SMOOTH).unwrap());
    assert!(key.blend.is_none());
    p.reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
    assert_eq!(p.subject.jit.hits, 1);
    assert_eq!(p.subject.vram[0] & 0xff, 0xff);
    p.assert_same(0, &key);
}

/// FLAT_5 and FLAT_20 spans with depth, stencil and blend on key their own shaders
/// and draw what the interpreter does (the directed cases of `flat_span_*` in re3_tests).
#[test]
fn flat_spans_test_depth_stencil_and_blend() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(6));
    p.both(|r| {
        r.set_pixfmt(0);
        r.set_zctl(1 | 1 << 1 | 0x00ff_ffff << 8);
        r.set_stencil(1 | 5 << 1 | 5 << 4 | 0xf << 12 | 0xf << 20 | 1 << 28 | 3 << 32 | 4 << 36);
        r.set_blend(1 | 4 << 1 | 5 << 4);
        r.ctx.a = 0x80 << 11;
        r.ctx.da = 0x100;
    });
    for (reg, v) in [
        (RE3_LOGIC_OP, ROP_COPY),
        (RE3_COLOR_PLANE_MASK, 0x00ff_ffff),
        (RE3_CLIP_X_HI, FB_W as u32 - 1),
        (RE3_CLIP_Y_HI, FB_H as u32 - 1),
        (RE3_RED_START, 0xf0 << 11),
        (RE3_Z_START, 0x80),
        (RE3_Z_STEP_FRAC, 0x2000),
        (RE3_CUR_X, 3),
        (RE3_CUR_Y, 0),
        (RE3_SPAN_LEN, 47),
    ] {
        p.reg(reg, v);
    }
    for (i, draw_op) in [DRAW_FLAT_5, DRAW_FLAT_20].into_iter().enumerate() {
        let key = re3_jit::key_of(&p.subject, Prim::of_draw_op(draw_op).unwrap());
        assert!(key.z.is_some() && key.stencil.is_some() && key.blend.is_some(), "{key}");
        p.reg(RE3_SPAN_LEN, 47);
        p.reg(RE3_DRAW_TRIGGER, draw_op);
        assert_eq!(p.subject.jit.hits, i as u64 + 1);
        p.assert_same(i, &key);
    }
    assert_ne!(p.subject.vram[..], Pair::new(seed(6)).subject.vram[..], "the spans drew");
}

/// The mode registers key the shader and draw what the interpreter does,
/// and rewriting one drops the memoised shader.
#[test]
fn mode_registers_shape_the_shader() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(5));
    p.both(|r| {
        r.set_pixfmt(0);
        r.set_zctl(1 | 0x00ff_ffff << 8);
        r.ctx.a = 0x50 << 11;
        r.ctx.da = 3 << 11;
    });
    for (reg, v) in [
        (RE3_COLOR_PLANE_MASK, 0x00ff_ffff),
        (RE3_CLIP_X_HI, FB_W as u32 - 1),
        (RE3_CLIP_Y_HI, FB_H as u32 - 1),
        (RE3_RED_START, 0xe0 << 11),
        (RE3_GREEN_START, 0x20 << 11),
        (RE3_Z_START, 0x7f_ff00),
        (RE3_Z_STEP_FRAC, 0x1000),
        (RE3_CUR_X, 8),
        (RE3_CUR_Y, 0),
        (RE3_X_STEP, 1 << 14),
        (RE3_SPAN_LEN, 40),
        (RE3_MODE, 4 << 4 | 5 << 7 | ROP_COPY),
        (RE3_Z_FUNC, 3),
        (RE3_STENCIL_WMASK, 0xf),
        (RE3_STENCIL_MODE, 1 << 23 | 5 << 4 | 5 | 0xd << 7 | 1 << 11 | 3 << 14 | 4 << 17),
    ] {
        p.reg(reg, v);
    }
    let prim = Prim::of_draw_op(DRAW_SMOOTH).unwrap();
    let key = re3_jit::key_of(&p.subject, prim);
    assert_eq!(key.blend.map(|b| (b.src, b.dst)), Some((4, 5)));
    assert_eq!(key.z, Some(3));
    let s = key.stencil.unwrap();
    assert_eq!((s.func, s.fail, s.zfail, s.zpass), (5, 1, 3, 4));
    p.reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
    assert_eq!(p.subject.jit.hits, 1);
    p.assert_same(0, &key);

    p.reg(RE3_Z_FUNC, 6);
    p.reg(RE3_CUR_X, 8);
    p.reg(RE3_SPAN_LEN, 40);
    let key2 = re3_jit::key_of(&p.subject, prim);
    assert_eq!(key2.z, Some(6));
    p.reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
    assert_eq!(p.subject.jit.hits, 2);
    p.assert_same(1, &key2);
}

/// A key-shaping register written between spans takes effect at once (the
/// memoised shader is dropped), and rewriting the same value keeps it.
#[test]
fn state_changes_drop_the_memoised_shader() {
    if re3_jit::forbidden() {
        return;
    }
    let mut p = Pair::new(seed(2));
    p.configure();
    for rop in [3u32, 6, 3, 3, 0xa] {
        p.reg(RE3_LOGIC_OP, rop);
        let k = p.span();
        assert_eq!(k.rop as u32, rop);
        p.assert_same(0, &k);
        assert_eq!(SpanKey::unpack(p.subject.jit.last_key()).rop as u32, rop);
    }
    for fmt in 0..6 {
        p.both(|r| r.set_pixfmt(fmt));
        let k = p.span();
        p.assert_same(1, &k);
        assert_eq!(SpanKey::unpack(p.subject.jit.last_key()).fmt, Fmt::of(fmt));
    }
}

/// Interpreter and JIT speed on GL-like spans (`--ignored --nocapture`).
#[test]
#[ignore]
fn bench_interpreter_vs_jit() {
    let cases: [(&str, u32, u32, u32, u32); 5] = [
        ("flat fill", DRAW_FLAT_5, 0, 0, 0),
        ("smooth", DRAW_SMOOTH, 0, 0, 0),
        ("smooth + z", DRAW_SMOOTH, 0, 1 | 7 << 1 | 0xff_ffff << 8, 0),
        ("smooth + z + blend", DRAW_SMOOTH, 0, 1 | 7 << 1 | 0xff_ffff << 8, 1 | 4 << 1 | 5 << 4),
        ("smooth 12-bit dither", DRAW_SMOOTH, PIXFMT_RGB12, 0, 0),
    ];
    for (name, draw_op, pixfmt, zctl, blend) in cases {
        let mut t = [0f64; 2];
        for (i, mode) in [MODE_OFF, MODE_SYNC].into_iter().enumerate() {
            let mut r = new_re3(mode);
            for (reg, v) in [(RE3_LOGIC_OP, ROP_COPY), (RE3_COLOR_PLANE_MASK, 0x00ff_ffff), (RE3_CLIP_X_HI, FB_W as u32 - 1), (RE3_CLIP_Y_HI, FB_H as u32 - 1),
                (RE3_X_STEP, 1 << 14), (RE3_RED_STEP, 0x40), (RE3_GREEN_STEP, 0x20), (RE3_BLUE_STEP, 0x10), (RE3_Z_STEP_INT, 1)] {
                r.write_reg(reg, v);
            }
            r.set_pixfmt(pixfmt);
            r.set_zctl(zctl);
            r.set_blend(blend);
            r.write_reg(RE3_DITHER_ON, (pixfmt == PIXFMT_RGB12) as u32);
            // Warm the shader up.
            r.write_reg(RE3_SPAN_LEN, 8);
            r.write_reg(RE3_DRAW_TRIGGER, draw_op);
            let start = std::time::Instant::now();
            let mut px = 0u64;
            for y in (0..20).flat_map(|_| 0..FB_H as u32) {
                for x0 in [0u32, 400, 800] {
                    r.write_reg(RE3_CUR_X, x0);
                    r.write_reg(RE3_CUR_Y, y);
                    r.write_reg(RE3_RED_START, 0x1000);
                    r.write_reg(RE3_Z_START, y * 100);
                    r.write_reg(RE3_SPAN_LEN, 400);
                    r.write_reg(RE3_DRAW_TRIGGER, draw_op);
                    px += 400;
                }
            }
            t[i] = px as f64 / start.elapsed().as_secs_f64() / 1e6;
        }
        println!("{name:20} interpreter {:7.1} Mpx/s  jit {:7.1} Mpx/s  x{:.1}", t[0], t[1], t[1] / t[0]);
    }
}

/// Warm-JIT baseline across the span lengths used by the M16 acceleration
/// gate (`--release --ignored --nocapture`).
#[test]
#[ignore]
fn bench_span_lengths_interpreter_vs_jit() {
    const TARGET_PIXELS: u64 = 64_000_000;
    const REPEATS: usize = 6;

    for n in [4u32, 16, 64, 400, 1280] {
        let mut engines = [new_re3(MODE_OFF), new_re3(MODE_SYNC)];
        for r in &mut engines {
            for (reg, value) in [
                (RE3_LOGIC_OP, ROP_COPY),
                (RE3_COLOR_PLANE_MASK, 0x00ff_ffff),
                (RE3_CLIP_X_HI, FB_W as u32 - 1),
                (RE3_CLIP_Y_HI, FB_H as u32 - 1),
                (RE3_X_STEP, 1 << 14),
                (RE3_RED_STEP, 0x40),
                (RE3_GREEN_STEP, 0x20),
                (RE3_BLUE_STEP, 0x10),
            ] {
                r.write_reg(reg, value);
            }
            r.write_reg(RE3_SPAN_LEN, n);
            r.write_reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
        }

        let spans = (TARGET_PIXELS / n as u64).max(1);
        let pixels = spans * n as u64;
        let mut samples = [[0.0f64; REPEATS]; 2];
        for repeat in 0..REPEATS {
            for pass in 0..2 {
                let slot = (repeat + pass) & 1;
                let r = &mut engines[slot];
                r.reset_telemetry();
                let start = std::time::Instant::now();
                for i in 0..spans {
                    let rows = FB_H as u64;
                    r.write_reg(RE3_CUR_X, 0);
                    r.write_reg(RE3_CUR_Y, (i % rows) as u32);
                    r.write_reg(RE3_RED_START, 0x1000);
                    r.write_reg(RE3_SPAN_LEN, n);
                    r.write_reg(RE3_DRAW_TRIGGER, DRAW_SMOOTH);
                }
                samples[slot][repeat] = pixels as f64 / start.elapsed().as_secs_f64() / 1e6;
                let telemetry = r.telemetry_snapshot();
                assert_eq!(telemetry.spans, spans);
                assert_eq!(telemetry.pixels, pixels);
            }
        }

        let mut throughput = [0.0f64; 2];
        for (slot, samples) in samples.iter_mut().enumerate() {
            samples.sort_by(f64::total_cmp);
            throughput[slot] = (samples[REPEATS / 2 - 1] + samples[REPEATS / 2]) / 2.0;
        }
        println!(
            "{n:4}-pixel spans  interpreter {:7.1} Mpx/s  warm jit {:7.1} Mpx/s  x{:.2} ({REPEATS} interleaved samples)",
            throughput[0],
            throughput[1],
            throughput[1] / throughput[0]
        );
    }
}
