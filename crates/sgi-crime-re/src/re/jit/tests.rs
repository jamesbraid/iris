//! The compiled kernels against the interpreter: random fragment state,
//! blocks, masks, textures and memory, the two runs compared byte for byte.

use super::super::*;
use crate::ram::Layout;
use crate::testing::{TestHost, Window};
use super::{Compiled, Key};

/// xorshift64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
    /// A value in lo..hi.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo) as u64) as i64
    }
}

const COLOUR_TILE: u32 = 0x100;
const DEPTH_TILE: u32 = 0x101;
/// The texture TLB's entries point at these 16 tiles, of random texels.
const TEX_TILE0: u32 = 0x110;

fn set(r: &mut [u32], off: u32, v: u32) {
    r[(off / 4) as usize] = v;
}

fn set64(r: &mut [u32], off: u32, v: i64) {
    r[(off / 4) as usize] = (v >> 32) as u32;
    r[(off / 4) as usize + 1] = v as u32;
}

/// TLB entry `e` of the TLB at `tlb`.
fn set_tlb(r: &mut [u32], tlb: u32, e: u32, v: u16) {
    let w = &mut r[((tlb + (e / 2) * 4) / 4) as usize];
    *w = if e % 2 == 0 { (*w & 0xffff) | (v as u32) << 16 } else { (*w & 0xffff_0000) | v as u32 };
}

/// A random map and its coordinate planes: some entries of the texture
/// TLB invalid, every format, wrap, filter and function, levels of detail
/// from magnified to far minified, and now and then q at or near 0.
fn random_texture(r: &mut [u32], rng: &mut Rng) {
    for e in 0..112 {
        let v = if rng.chance(1, 10) { 0 } else { 0x8000 | (TEX_TILE0 + e % 16) as u16 };
        set_tlb(r, TLB_TEX, e, v);
    }
    let (typ, depth) = match rng.below(7) {
        0 => (1, 2),
        1 => (2, 2),
        2 => (1, 1),
        3 => (2, 1),
        _ => (4 + rng.below(5) as u32, 1),
    };
    let mode = rng.below(4) as u32
        | (rng.below(3) as u32) << 2
        | (rng.below(3) as u32) << 4
        | (rng.below(2) as u32) << 6
        | (rng.below(6) as u32) << 7
        | (rng.below(9) as u32) << 10
        | (rng.below(11) as u32) << 14
        | depth << 18
        | typ << 20
        | (rng.below(2) as u32) << 24;
    set(r, TEX_MODE, mode);
    let (uw, vw) = (rng.below(9) as u32, rng.below(9) as u32);
    set(r, TEX_FORMAT, uw << 4 | vw);
    set(r, TEX_COORD_SCALE, rng.below(4) as u32);
    set(r, TEX_ENV_COLOR, rng.next() as u32);
    // q about 2^27..2^30, or none at all, or below the divider's 12 bits.
    // Or small, so s / q and t / q pass 2^50 (the kernels' exact division).
    let q0: i64 = match rng.below(13) {
        0 => 0,
        1 => rng.range(-4096, 4096),
        2 => rng.range(4096, 1 << 16),
        3 => -rng.range(1 << 27, 1 << 30),
        _ => rng.range(1 << 27, 1 << 30),
    };
    let dq = |rng: &mut Rng| if rng.chance(1, 3) { 0 } else { rng.range(-(1 << 22), 1 << 22) };
    let (dqx, dqy) = (dq(rng), dq(rng));
    set(r, TEX_Q0, q0 as u32);
    set(r, TEX_DQDX, dqx as u32);
    set(r, TEX_DQDY, dqy as u32);
    // s and t in 2^-30 of the map (1.0 to 2.0 is the map), and their steps
    // a pixel from 1/8 to 64 texels.
    for (c0, cdx, cdy, wl) in [(TEX_SQ0, TEX_DSQDX, TEX_DSQDY, uw), (TEX_TQ0, TEX_DTQDX, TEX_DTQDY, vw)] {
        // Mostly on the map (1.0 to 2.0), some of either sign far off it.
        let c = if rng.chance(1, 4) { rng.range(-(3 << 30), 3 << 30) } else { rng.range(1 << 29, 3 << 30) };
        let step = |rng: &mut Rng| {
            let mag = 30 - wl as i64 + rng.range(-3, 7);
            let v = rng.range(0, 1 << mag.clamp(1, 40));
            if rng.chance(1, 2) { -v } else { v }
        };
        let q = if q0.abs() < 1 << 16 { 1 << 20 } else { q0 };
        set64(r, c0, ((c as i128 * q as i128) >> 16) as i64);
        set64(r, cdx, ((step(rng) as i128 * q as i128) >> 16) as i64);
        set64(r, cdy, ((step(rng) as i128 * q as i128) >> 16) as i64);
    }
}

/// Random registers for a GL triangle, line or register-colour primitive
/// into buffer 0.
fn random_regs(rng: &mut Rng, textured: bool) -> Vec<u32> {
    let mut r = vec![0u32; RE_WORDS];
    // TLB A entry 0 and TLB C entry 0.
    set(&mut r, TLB_A, (0x8000 | COLOUR_TILE) << 16);
    set(&mut r, TLB_A + 0x400, (0x8000 | DEPTH_TILE) << 16);
    // Pixel depth 1, 2 or 4 bytes, type 0-3, the 3:2 field, double-pix and
    // its half.
    let depth = rng.below(3) as u32;
    let ptype = rng.below(4) as u32;
    let mode = depth << 8 | ptype << 4 | (rng.below(2) as u32) << 2 | (rng.below(4) as u32);
    set(&mut r, BUFMODE_DST, mode);
    let lanes = if rng.chance(1, 4) { rng.below(16) as u32 } else { 0xf };
    let mut dm = draw::GL | lanes << 3;
    for bit in [
        draw::SHADE,
        draw::DITHER,
        draw::FOG,
        draw::ALPHA_TEST,
        draw::BLEND,
        draw::DEPTH_TEST,
        draw::DEPTH_MASK,
        draw::STENCIL_TEST,
        draw::LOGIC_OP,
        draw::PLANE_MASK,
        draw::ANTIALIAS_LINE,
    ] {
        if rng.chance(2, 5) {
            dm |= bit;
        }
    }
    if textured {
        dm |= draw::TEXTURE;
        random_texture(&mut r, rng);
    }
    set(&mut r, DRAWMODE, dm);
    set(&mut r, PRIMITIVE, 2 << 24 | (rng.below(4) as u32) << 16 | rng.below(0x80) as u32);
    for k in 0..4 {
        set(&mut r, SHADE_R + 4 * k, rng.range(-20 << 12, 300 << 12) as u32);
    }
    let flat_shade = rng.chance(1, 5);
    for k in 0..8 {
        let g = if flat_shade { 0 } else { rng.range(-24 << 12, 24 << 12) };
        set(&mut r, SHADE_GRAD + 4 * k, g as u32);
    }
    set(&mut r, FG, rng.next() as u32);
    set(&mut r, BG, rng.next() as u32);
    set64(&mut r, DEPTH_Z0, rng.range(-(1 << 34), 1 << 37));
    set64(&mut r, DEPTH_DZDX, rng.range(-(1 << 32), 1 << 32));
    set64(&mut r, DEPTH_DZDY, rng.range(-(1 << 32), 1 << 32));
    set(&mut r, DEPTH_FUNC, (rng.below(8) as u32) << 25);
    set(&mut r, STENCIL_MODE, rng.next() as u32);
    set(&mut r, STENCIL_MASK, rng.next() as u32);
    set(&mut r, FOG_COLOR, rng.next() as u32);
    set(&mut r, FOG_FS, rng.range(-40 << 12, 300 << 12) as u32);
    set(&mut r, FOG_DFDX, rng.range(-30 << 12, 30 << 12) as u32);
    set(&mut r, FOG_DFDY, rng.range(-30 << 12, 30 << 12) as u32);
    set(&mut r, ALPHA_TEST, rng.below(0x800) as u32);
    set(&mut r, BLEND_FUNC, rng.below(0x1000) as u32);
    set(&mut r, BLEND_CONST, rng.next() as u32);
    set(&mut r, LOGIC_OP, rng.below(16) as u32);
    set(&mut r, COLOR_MASK, rng.next() as u32);
    set(&mut r, AA_LINE, rng.next() as u32);
    // Each end's coverage in 1/64, at most whole.
    set(&mut r, AA_COV, (rng.below(65) as u32) << 8 | rng.below(65) as u32);
    r
}

/// The memory both runs share: colour and depth tiles, and the texture
/// tiles filled with random texels.
struct Bench<const PLAIN: bool> {
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    ram: Arc<TestHost<PLAIN>>,
    re: Engine<TestHost<PLAIN>>,
    win: Window<PLAIN>,
    cbase: usize,
    zbase: usize,
    rng: Rng,
    /// Blocks compared, and how many of them changed colour / depth.
    compared: usize,
    changed: (usize, usize),
    keys: std::collections::HashSet<Key>,
}

impl<const PLAIN: bool> Bench<PLAIN> {
    fn new(seed: u64) -> Self {
        let ram = Arc::new(TestHost::<PLAIN>::from_kits(&[128, 128]).unwrap());
        ram.set_ctrl(0, 0x100);
        ram.set_ctrl(2, 0x100 | 4);
        let re = Engine::new(ram.clone()).unwrap();
        let mut win = ram.window();
        win.begin();
        let cbase = win.translate_one(COLOUR_TILE << 16).unwrap();
        let zbase = win.translate_one(DEPTH_TILE << 16).unwrap();
        let mut rng = Rng(seed);
        for t in 0..16 {
            let o = win.translate_one((TEX_TILE0 + t) << 16).expect("texture tile mapped");
            let fill: Vec<u8> = (0..0x10000).map(|_| rng.next() as u8).collect();
            win.write(o, &fill);
        }
        Bench { ram, re, win, cbase, zbase, rng, compared: 0, changed: (0, 0), keys: Default::default() }
    }

    /// Draw block `b` through the interpreter (`interp`) and the kernel `j`
    /// from the same random memory, and compare.
    fn compare(&mut self, what: &str, j: &Compiled, b: &Block8, co: usize, zo: usize, extra: u64, interp: &mut dyn FnMut(&mut Window<PLAIN>)) {
        let rows = |t: usize| t + b.y as usize * 512;
        let fill: Vec<u8> = (0..2 * 8 * 512).map(|_| self.rng.next() as u8).collect();
        let (cb, zb) = (self.cbase, self.zbase);
        let put = |win: &mut Window<PLAIN>| {
            win.write(rows(cb), &fill[..4096]);
            win.write(rows(zb), &fill[4096..]);
        };
        let take = |win: &Window<PLAIN>| (win.bytes(rows(cb), 4096), win.bytes(rows(zb), 4096));
        put(&mut self.win);
        interp(&mut self.win);
        let want = take(&self.win);
        if want.0 != fill[..4096] {
            self.changed.0 += 1;
        }
        if want.1 != fill[4096..] {
            self.changed.1 += 1;
        }
        put(&mut self.win);
        j.run(&mut self.win, co, zo, b.x, b.y, b.mask, extra);
        let got = take(&self.win);
        if got != want {
            let at = |a: &[u8], b: &[u8]| a.iter().zip(b).position(|(x, y)| x != y);
            panic!(
                "{what}: block {},{} mask {:#018x}\ncolour first differs at {:?}, depth at {:?}",
                b.x,
                b.y,
                b.mask,
                at(&got.0, &want.0),
                at(&got.1, &want.1)
            );
        }
        self.compared += 1;
    }

    fn random_block(&mut self) -> Block8 {
        let (bx, by) = (8 * self.rng.below(16) as u32, 8 * self.rng.below(16) as u32);
        let mask = match self.rng.below(4) {
            0 => !0,
            _ => self.rng.next() & self.rng.next() | self.rng.next() & 1 << self.rng.below(64),
        };
        Block8 { x: bx, y: by, mask, fg: self.rng.next() & mask }
    }

    fn report(&self, what: &str, extra: &str) {
        eprintln!("{what}: {} blocks compared over {} keys, colour written in {}, depth in {}{extra}", self.compared, self.keys.len(), self.changed.0, self.changed.1);
    }
}

fn cases(default: usize) -> usize {
    std::env::var("CRM_JIT_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

// The key the run-time Rust kernel (`dyn_kernel`) draws with.
std::thread_local! {
    static DYN_KEY: std::cell::Cell<Option<(Layout, Key)>> = const { std::cell::Cell::new(None) };
}

/// `native::any_dyn` with this thread's `DYN_KEY`, as a kernel.
unsafe extern "C" fn dyn_kernel(s: *const super::SCtx, c: *const super::Ctx, base: *mut u8, co: u64, zo: u64, bx: u64, by: u64, mask: u64, extra: u64) {
    // SAFETY: the kernel ABI.
    unsafe {
        let (layout, key) = DYN_KEY.get().unwrap();
        super::native::any_dyn(layout, key, &*s, &*c, base, co, zo, bx, by, mask, extra)
    }
}

/// The kernel a sweep checks for `key`.
fn kernel_for<const PLAIN: bool>(kind: Kind, key: Key, sctx: super::SCtx, ctx: super::Ctx) -> Compiled {
    let layout = if PLAIN { Layout::Plain } else { Layout::WordSwapped };
    match kind {
        Kind::Native => {
            DYN_KEY.set(Some((layout, key)));
            Compiled::with(dyn_kernel, key, sctx, ctx)
        }
        Kind::Cranelift => Compiled::sync(key, layout, sctx, ctx).unwrap_or_else(|| panic!("no kernel for {key:?}")),
    }
}

/// Which kernels a sweep checks.
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
enum Kind {
    Cranelift,
    /// The Rust kernels, the key read at run time.
    Native,
}

#[cfg(feature = "jit")]
fn triangles(textured: bool, seed: u64) {
    triangles_with::<false>(textured, seed, Kind::Cranelift);
    triangles_with::<true>(textured, seed, Kind::Cranelift)
}

fn triangles_with<const PLAIN: bool>(textured: bool, seed: u64, kind: Kind) {
    let mut t = Bench::<PLAIN>::new(seed);
    let n = cases(3000);
    let mut textured_drawn = 0;
    for case in 0..n {
        let regs = random_regs(&mut t.rng, textured);
        let p = PipeRegs::new(&regs, Arc::new(Tiles::build(&regs, &t.win)));
        let Some(dst) = t.re.buf(&p, p[(BUFMODE_DST / 4) as usize], "dst") else { continue };
        // Vertices anywhere in the tile's first 128 x 128 pixels, in 1/64.
        let v: [(i64, i64); 3] = std::array::from_fn(|_| (t.rng.range(0, 128 * 64), t.rng.range(0, 128 * 64)));
        let f = t.re.tri_frag(&p, dst, v);
        let mut ctx = super::Ctx::default();
        let key = f.jit_parts(&p, &mut ctx).unwrap();
        let mut sctx = super::SCtx::default();
        super::fill_sctx(&p, &mut sctx);
        let j = kernel_for::<PLAIN>(kind, key, sctx, ctx);
        t.keys.insert(key);
        for _ in 0..4 {
            let b = t.random_block();
            let co = block_base(&p, &t.win, dst, &b).unwrap();
            let zo = block_base(&p, &t.win, ZBUF, &b).unwrap();
            let before = t.changed.0;
            t.compare(&format!("case {case}: {key:?}\nctx {ctx:?}"), &j, &b, co, zo, 0, &mut |win| f.block(&p, win, &b));
            if matches!(key, Key::Tri(k) if k.tex.is_some()) && t.changed.0 > before {
                textured_drawn += 1;
            }
        }
    }
    t.report(if textured { "textured triangles" } else { "triangles" }, &format!(", {textured_drawn} of them textured"));
    assert!(t.keys.len() > n / 4, "too few distinct keys: {}", t.keys.len());
    assert!(t.changed.0 > t.compared / 4 && t.changed.1 > t.compared / 8, "too few blocks drew: {:?} of {}", t.changed, t.compared);
    if textured {
        assert!(textured_drawn > t.compared / 4, "too few textured blocks drew: {textured_drawn}");
    }
}

#[cfg(feature = "jit")]
#[test]
fn compiled_triangle_kernels_match_the_interpreter() {
    triangles(false, 0x9e37_79b9_7f4a_7c15);
}

#[cfg(feature = "jit")]
#[test]
fn compiled_textured_triangle_kernels_match_the_interpreter() {
    triangles(true, 0x2545_f491_4f6c_dd1d);
}

#[test]
fn native_triangle_kernels_match_the_interpreter() {
    triangles_with::<false>(false, 0x9e37_79b9_7f4a_7c15, Kind::Native);
    triangles_with::<true>(false, 0x9e37_79b9_7f4a_7c15, Kind::Native);
}

#[test]
fn native_textured_triangle_kernels_match_the_interpreter() {
    triangles_with::<false>(true, 0x2545_f491_4f6c_dd1d, Kind::Native);
    triangles_with::<true>(true, 0x2545_f491_4f6c_dd1d, Kind::Native);
}

#[cfg(feature = "jit")]
#[test]
fn compiled_line_kernels_match_the_interpreter() {
    lines::<false>(Kind::Cranelift);
    lines::<true>(Kind::Cranelift);
}

#[test]
fn native_line_kernels_match_the_interpreter() {
    lines::<false>(Kind::Native);
    lines::<true>(Kind::Native);
}

fn lines<const PLAIN: bool>(kind: Kind) {
    let mut t = Bench::<PLAIN>::new(0x1234_5678_9abc_def1);
    let n = cases(3000);
    for case in 0..n {
        let textured = t.rng.chance(1, 3);
        let mut regs = random_regs(&mut t.rng, textured);
        let point = t.rng.chance(1, 6);
        if point {
            regs[(PRIMITIVE / 4) as usize] = 0;
        } else {
            regs[(PRIMITIVE / 4) as usize] = 1 << 24 | (t.rng.below(2) as u32) << 18 | t.rng.below(0x80) as u32;
        }
        if t.rng.chance(1, 4) {
            regs[(DRAWMODE / 4) as usize] |= draw::LINE_STIPPLE;
            regs[(STIPPLE_MODE / 4) as usize] = t.rng.next() as u32 & 0x1f1f_0303;
            regs[(STIPPLE_PATTERN / 4) as usize] = t.rng.next() as u32;
        }
        for k in 0..4 {
            regs[(TRI_V0 / 4) as usize + k] = t.rng.range(2 * 64, 126 * 64) as u32;
        }
        let p = PipeRegs::new(&regs, Arc::new(Tiles::build(&regs, &t.win)));
        let Some(dst) = t.re.buf(&p, p[(BUFMODE_DST / 4) as usize], "dst") else { continue };
        let skip_last = regs[(PRIMITIVE / 4) as usize] & (1 << 18) != 0;
        let (f, acc) = Re::gl_line(&p, dst, 0, 0, skip_last, point, &std::cell::Cell::new(None), block::BlockAcc::reserve());
        let mut ctx = super::Ctx::default();
        let key = f.jit_parts(&p, &mut ctx).unwrap();
        let mut sctx = super::SCtx::default();
        super::fill_sctx(&p, &mut sctx);
        let j = kernel_for::<PLAIN>(kind, key, sctx, ctx);
        t.keys.insert(key);
        for (b, cov) in &acc.blocks {
            let (Some(co), Some(zo)) = (block_base(&p, &t.win, dst, b), block_base(&p, &t.win, ZBUF, b)) else { continue };
            t.compare(&format!("case {case}: {key:?}\nctx {ctx:?}"), &j, b, co, zo, cov.as_ptr() as u64, &mut |win| f.block(&p, win, b, cov));
        }
    }
    t.report("lines", "");
    assert!(t.keys.len() > n / 4, "too few distinct keys: {}", t.keys.len());
    assert!(t.changed.0 > t.compared / 4 && t.changed.1 > t.compared / 20, "too few blocks drew: {:?} of {}", t.changed, t.compared);
}

#[cfg(feature = "jit")]
#[test]
fn compiled_register_colour_kernels_match_the_interpreter() {
    paints::<false>(Kind::Cranelift);
    paints::<true>(Kind::Cranelift);
}

#[test]
fn native_register_colour_kernels_match_the_interpreter() {
    paints::<false>(Kind::Native);
    paints::<true>(Kind::Native);
}

fn paints<const PLAIN: bool>(kind: Kind) {
    let mut t = Bench::<PLAIN>::new(0x0bad_cafe_dead_beef);
    let n = cases(2000);
    for case in 0..n {
        let mut regs = random_regs(&mut t.rng, false);
        regs[(DRAWMODE / 4) as usize] &= !draw::GL;
        let p = PipeRegs::new(&regs, Arc::new(Tiles::build(&regs, &t.win)));
        let Some(dst) = t.re.buf(&p, p[(BUFMODE_DST / 4) as usize], "dst") else { continue };
        let f = line::PaintFrag::new(&p, dst);
        let mut ctx = super::Ctx::default();
        let key = f.jit_parts(&p, &mut ctx).unwrap();
        let mut sctx = super::SCtx::default();
        super::fill_sctx(&p, &mut sctx);
        let j = kernel_for::<PLAIN>(kind, key, sctx, ctx);
        t.keys.insert(key);
        for _ in 0..4 {
            let b = t.random_block();
            let co = block_base(&p, &t.win, dst, &b).unwrap();
            t.compare(&format!("case {case}: {key:?}\nctx {ctx:?}"), &j, &b, co, 0, b.fg, &mut |win| f.block(&p, win, &b));
        }
    }
    t.report("register colours", "");
    assert!(t.keys.len() > 100, "too few distinct keys: {}", t.keys.len());
    assert!(t.changed.0 > t.compared / 2, "too few blocks drew: {:?} of {}", t.changed, t.compared);
}

/// One kernel compiled and run, for a signed hardened-runtime binary that may
/// execute only `MAP_JIT` memory: the first call kills the process otherwise.
#[cfg(feature = "jit")]
#[test]
fn one_compiled_kernel_runs() {
    let mut t = Bench::<false>::new(1);
    while t.compared == 0 {
        let mut regs = random_regs(&mut t.rng, false);
        regs[(DRAWMODE / 4) as usize] &= !draw::GL;
        let p = PipeRegs::new(&regs, Arc::new(Tiles::build(&regs, &t.win)));
        let Some(dst) = t.re.buf(&p, p[(BUFMODE_DST / 4) as usize], "dst") else { continue };
        let f = line::PaintFrag::new(&p, dst);
        let mut ctx = super::Ctx::default();
        let key = f.jit_parts(&p, &mut ctx).unwrap();
        let mut sctx = super::SCtx::default();
        super::fill_sctx(&p, &mut sctx);
        let j = kernel_for::<false>(Kind::Cranelift, key, sctx, ctx);
        let b = t.random_block();
        let co = block_base(&p, &t.win, dst, &b).unwrap();
        t.compare(&format!("{key:?}"), &j, &b, co, 0, b.fg, &mut |win| f.block(&p, win, &b));
    }
    assert!(super::store().summary().0 > 0, "the kernel was not compiled");
}

/// Interpreter and kernel on full blocks for a few common pipelines:
/// `cargo test --release --features crm-jit kernel_speed -- --ignored --nocapture`.
#[cfg(feature = "jit")]
#[test]
#[ignore]
fn kernel_speed() {
    let t = Bench::<false>::new(7);
    let mut rng = Rng(7);
    // (name, draw mode bits, BufMode, texture mode)
    let cases: [(&str, u32, u32, u32); 7] = [
        ("flat 32-bit", 0, 0x220, 0),
        ("gouraud 32-bit", draw::SHADE, 0x220, 0),
        ("gouraud + depth 32-bit", draw::SHADE | draw::DEPTH_TEST | draw::DEPTH_MASK, 0x220, 0),
        ("gouraud + depth + blend, dithered 5,5,5", draw::SHADE | draw::DEPTH_TEST | draw::DEPTH_MASK | draw::BLEND | draw::DITHER, 0x226, 0),
        // RGBA8, repeat, bilinear both ways, modulate.
        ("textured bilinear + depth 32-bit", draw::SHADE | draw::DEPTH_TEST | draw::DEPTH_MASK | draw::TEXTURE, 0x220, 2 << 20 | 2 << 18 | 1 << 24 | 1 << 7 | 1 << 6 | 1 << 4 | 1 << 2),
        // The same, mipmapped (LINEAR_MIPMAP_NEAREST).
        ("textured mipmapped + depth 32-bit", draw::SHADE | draw::DEPTH_TEST | draw::DEPTH_MASK | draw::TEXTURE, 0x220, 2 << 20 | 2 << 18 | 1 << 24 | 3 << 7 | 4 << 10 | 2 << 14 | 1 << 6 | 1 << 4 | 1 << 2),
        // Trilinear into 5,5,5, dithered.
        ("textured trilinear + depth, dithered 5,5,5", draw::SHADE | draw::DEPTH_TEST | draw::DEPTH_MASK | draw::TEXTURE | draw::DITHER, 0x226, 2 << 20 | 2 << 18 | 1 << 24 | 5 << 7 | 4 << 10 | 2 << 14 | 1 << 6 | 1 << 4 | 1 << 2),
    ];
    for (name, bits, mode, tmode) in cases {
        let mut regs = random_regs(&mut rng, tmode != 0);
        regs[(DRAWMODE / 4) as usize] = draw::GL | 0xf << 3 | bits;
        regs[(BUFMODE_DST / 4) as usize] = mode;
        regs[(DEPTH_FUNC / 4) as usize] = 7 << 25;
        regs[(BLEND_FUNC / 4) as usize] = 0x045;
        if tmode != 0 {
            regs[(TEX_MODE / 4) as usize] = tmode;
            regs[(TEX_FORMAT / 4) as usize] = 7 << 4 | 7;
            regs[(TEX_COORD_SCALE / 4) as usize] = 0;
            for e in 0..112 {
                set_tlb(&mut regs, TLB_TEX, e, 0x8000 | (TEX_TILE0 + e % 16) as u16);
            }
            // q 2^28 with a little perspective; s and t about 1.2 texels a pixel.
            let q0 = 1i64 << 28;
            set(&mut regs, TEX_Q0, q0 as u32);
            set(&mut regs, TEX_DQDX, 1 << 16);
            set(&mut regs, TEX_DQDY, 1 << 15);
            set64(&mut regs, TEX_SQ0, ((5i64 << 29) * q0) >> 16);
            set64(&mut regs, TEX_DSQDX, ((1i64 << 23) * 12 / 10 * q0) >> 16);
            set64(&mut regs, TEX_DSQDY, ((1i64 << 21) * q0) >> 16);
            set64(&mut regs, TEX_TQ0, ((5i64 << 29) * q0) >> 16);
            set64(&mut regs, TEX_DTQDX, ((1i64 << 21) * q0) >> 16);
            set64(&mut regs, TEX_DTQDY, ((1i64 << 23) * 12 / 10 * q0) >> 16);
        }
        let p = PipeRegs::new(&regs, Arc::new(Tiles::build(&regs, &t.win)));
        let dst = t.re.buf(&p, mode, "dst").unwrap();
        let f = t.re.tri_frag(&p, dst, [(0, 0), (128 * 64, 0), (0, 128 * 64)]);
        let mut ctx = super::Ctx::default();
        let key = f.jit_parts(&p, &mut ctx).unwrap();
        let mut sctx = super::SCtx::default();
        super::fill_sctx(&p, &mut sctx);
        let j = Compiled::sync(key, Layout::WordSwapped, sctx, ctx).unwrap();
        let blocks: Vec<Block8> = (0..256u32).map(|n| Block8 { x: 8 * (n % 16), y: 8 * (n / 16), mask: !0, fg: !0 }).collect();
        let reps = if tmode != 0 { 40 } else { 200 };
        let time = |run: &mut dyn FnMut(&mut Window<false>, &Block8)| {
            let mut win = t.ram.window();
            win.begin();
            let mut best = f64::MAX;
            for _ in 0..3 {
                let t0 = std::time::Instant::now();
                for _ in 0..reps {
                    for b in &blocks {
                        run(&mut win, b);
                    }
                    win.end();
                }
                best = best.min(t0.elapsed().as_secs_f64());
            }
            best * 1e9 / (reps * blocks.len() * 64) as f64
        };
        let interp = time(&mut |win, b| f.block(&p, win, b));
        let kernel = time(&mut |win, b| {
            let co = block_base(&p, win, dst, b).unwrap();
            let zo = block_base(&p, win, ZBUF, b).unwrap();
            j.run(win, co, zo, b.x, b.y, b.mask, 0)
        });
        eprintln!("{name:44} interpreter {interp:6.2} ns/pixel, kernel {kernel:6.2} ns/pixel, x{:.1}", interp / kernel);
    }
}

/// The kernels' texture coordinate division (`tex.rs` `tex_st`: a
/// reciprocal estimate corrected in integers, exact past 2^50) against
/// `tex_coord` for numerators and divisors of every sign and size; pixel
/// comparisons rarely see a coordinate one 2^-30 out.
#[cfg(feature = "jit")]
#[test]
fn compiled_texture_coordinates_match_tex_coord() {
    let j = Compiled::sync(Key::StProbe, Layout::WordSwapped, Default::default(), Default::default()).unwrap();
    let mut rng = Rng(0x5eed_0f_d1d1);
    let n = cases(3000) * 300;
    let mut out = [0i64; 2];
    let (mut big, mut neg) = (0, 0);
    for i in 0..n {
        // Values of 2^0 to 2^62, either sign; q of 2^0 to 2^40.
        let wide = |rng: &mut Rng, bits: u64| {
            let v = (rng.next() >> 1 >> (63 - 1 - rng.below(bits))) as i64;
            if rng.chance(1, 2) { -v } else { v }
        };
        let (sv, tv) = (wide(&mut rng, 62), wide(&mut rng, 62));
        let qv = wide(&mut rng, 40);
        let (ks, kt) = (4 * rng.below(2) as i64, 4 * rng.below(2) as i64);
        let reference = |v: i64, k: i64| -> Option<i64> {
            let d = qv >> 12;
            if d == 0 {
                return Some(0);
            }
            let n = (v >> 12).wrapping_mul(1 << k).wrapping_shl(16);
            // Rust's i64::MIN / -1 overflows; -MIN is MIN.
            if n == i64::MIN {
                return None;
            }
            Some(texture::tex_coord_wrapping(n, d))
        };
        let (Some(rs), Some(rt)) = (reference(sv, ks), reference(tv, kt)) else { continue };
        let ctx = super::Ctx {
            sqp: super::CtxPlane { v0: sv, ..Default::default() },
            tqp: super::CtxPlane { v0: tv, ..Default::default() },
            qp: super::CtxPlane { v0: qv, ..Default::default() },
            ks,
            kt,
            ..Default::default()
        };
        // SAFETY: the probe writes 16 bytes at base + co.
        unsafe { (j.f)(&super::SCtx::default(), &ctx, out.as_mut_ptr() as *mut u8, 0, 0, 0, 0, 0, 0) };
        assert_eq!(out, [rs, rt], "case {i}: s {sv:#x} t {tv:#x} q {qv:#x} ks {ks} kt {kt}");
        big += [rs, rt].iter().filter(|v| v.unsigned_abs() >= 1 << 50).count();
        neg += [rs, rt].iter().filter(|v| **v < 0).count();
    }
    eprintln!("{n} coordinate pairs, {big} quotients past 2^50, {neg} negative");
    assert!(big > n / 20 && neg > n / 4);
}

/// Every table key has a kernel in each layout the crate is built for.
#[test]
fn every_built_in_key_has_a_kernel_in_each_built_layout() {
    let layouts = cfg!(feature = "word-swapped") as usize + cfg!(feature = "plain") as usize;
    let (.., native) = super::store().summary();
    assert_eq!(native, super::shapes::KERNELS.len() * layouts);
    assert!(super::shapes::KERNELS.len() > 250);
    #[cfg(feature = "plain")]
    for (key, _) in super::shapes::KERNELS {
        assert!(super::store().get(*key, Layout::Plain, false).is_some(), "{key:?}");
    }
}

/// Contexts for each kind of kernel, from the sweeps' generators: without a texture, then with one.
/// Each keeps the tile tables its state points into.
fn context_pool<const PLAIN: bool>(t: &mut Bench<PLAIN>) -> [Vec<(super::SCtx, super::Ctx, Arc<Tiles>)>; 6] {
    let mut pool: [Vec<(super::SCtx, super::Ctx, Arc<Tiles>)>; 6] = Default::default();
    for _ in 0..4000 {
        if pool.iter().take(5).all(|v| v.len() >= 3) {
            break;
        }
        let textured = t.rng.chance(1, 2);
        let mut regs = random_regs(&mut t.rng, textured);
        let kind = t.rng.below(3) as usize;
        match kind {
            1 => {
                regs[(PRIMITIVE / 4) as usize] = 1 << 24;
                for k in 0..4 {
                    regs[(TRI_V0 / 4) as usize + k] = t.rng.range(2 * 64, 126 * 64) as u32;
                }
            }
            2 => regs[(DRAWMODE / 4) as usize] &= !draw::GL,
            _ => {}
        }
        let tiles = Arc::new(Tiles::build(&regs, &t.win));
        let p = PipeRegs::new(&regs, tiles.clone());
        let Some(dst) = t.re.buf(&p, p[(BUFMODE_DST / 4) as usize], "dst") else { continue };
        let mut ctx = super::Ctx::default();
        let key = match kind {
            0 => {
                let v: [(i64, i64); 3] = std::array::from_fn(|_| (t.rng.range(0, 128 * 64), t.rng.range(0, 128 * 64)));
                t.re.tri_frag(&p, dst, v).jit_parts(&p, &mut ctx)
            }
            1 => Re::gl_line(&p, dst, 0, 0, false, false, &std::cell::Cell::new(None), block::BlockAcc::reserve()).0.jit_parts(&p, &mut ctx),
            _ => line::PaintFrag::new(&p, dst).jit_parts(&p, &mut ctx),
        };
        let Some(key) = key else { continue };
        let mut sctx = super::SCtx::default();
        super::fill_sctx(&p, &mut sctx);
        let slot = &mut pool[kind * 2 + matches!(key, Key::Tri(super::TriKey { tex: Some(_), .. }) | Key::Line(super::LineKey { tex: Some(_), .. })) as usize];
        slot.push((sctx, ctx, tiles));
    }
    pool
}

/// The built-in kernel of `ks` in `layout`, if this build has it.
#[allow(unused_variables)]
fn built_in(ks: &super::Kernels, layout: Layout) -> Option<super::KernelFn> {
    match layout {
        #[cfg(feature = "word-swapped")]
        Layout::WordSwapped => Some(ks.word_swapped),
        #[cfg(feature = "plain")]
        Layout::Plain => Some(ks.plain),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// Each of the table's kernels draws what the run-time instance of the same code draws,
/// from random memory and contexts of its kind.
fn table_matches_the_generic_kernels<const PLAIN: bool>() {
    let layout = if PLAIN { Layout::Plain } else { Layout::WordSwapped };
    let mut t = Bench::<PLAIN>::new(0x7ab1_e000_5eed_0001);
    let pool = context_pool(&mut t);
    let (mut checked, mut drew) = (0, 0);
    for (key, ks) in super::shapes::KERNELS {
        let Some(table) = built_in(ks, layout) else { continue };
        let (kind, tex) = match key {
            Key::Tri(k) => (0, k.tex.is_some()),
            Key::Line(k) => (1, k.tex.is_some()),
            _ => (2, false),
        };
        let ctxs = &pool[kind * 2 + tex as usize];
        assert!(!ctxs.is_empty(), "no context for {key:?}");
        for &(sctx, ctx, _) in ctxs.iter().take(2) {
            DYN_KEY.set(Some((layout, *key)));
            let reference = Compiled::with(dyn_kernel, *key, sctx, ctx);
            let built = Compiled::with(table, *key, sctx, ctx);
            let b = t.random_block();
            let cov: Vec<u8> = (0..64).map(|_| t.rng.next() as u8).collect();
            let extra = if kind == 1 { cov.as_ptr() as u64 } else { b.fg };
            let (co, zo) = (t.cbase + b.y as usize * 512 + b.x as usize * 4, t.zbase + b.y as usize * 512 + b.x as usize * 4);
            let before = t.changed.0;
            t.compare(&format!("table kernel for {key:?}"), &reference, &b, co, zo, extra, &mut |win| built.run(win, co, zo, b.x, b.y, b.mask, extra));
            drew += (t.changed.0 > before) as usize;
            checked += 1;
        }
    }
    assert!(checked >= 2 * (super::shapes::KERNELS.len() - 3), "{checked} comparisons");
    assert!(drew > checked / 3, "too few kernels drew: {drew} of {checked}");
}

#[test]
fn every_built_in_kernel_matches_the_generic_one_in_each_built_layout() {
    if cfg!(feature = "word-swapped") {
        table_matches_the_generic_kernels::<false>();
    }
    if cfg!(feature = "plain") {
        table_matches_the_generic_kernels::<true>();
    }
}
