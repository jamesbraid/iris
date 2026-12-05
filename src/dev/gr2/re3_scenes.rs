//! The RE3 parity rig: random scenes as the FIFO entries `Gr2::re3_loop` takes, fed to two RE3s that must end alike.
//! The JIT and a GPU back end are checked against the interpreter with it.

use super::re3::*;

pub(super) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn u32(&mut self) -> u32 {
        (self.next() >> 32) as u32
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    pub fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }

    pub fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }
}

/// One FIFO entry: the register index or private operation, and its value.
pub(super) type Entry = (u32, u64);

pub(super) fn new_re3() -> Box<Re3> {
    // SAFETY: Re3 is plain data and valid when zeroed.
    unsafe { Box::<Re3>::new_zeroed().assume_init() }
}

/// Apply `entry` to `re3` as `Gr2::re3_loop` does. `copy_a` holds RE3_OP_COPY_A's value for COPY_B.
pub(super) fn apply(re3: &mut Re3, copy_a: &mut u64, (addr, val): Entry) {
    match addr {
        a if ((a & !RE3_SRC_HQ) as usize) < RE3_REG_END => {
            re3.write_reg((a & !RE3_SRC_HQ) as usize, val as u32);
        }
        RE3_OP_COPY_A => *copy_a = val,
        RE3_OP_COPY_B => {
            let a = *copy_a;
            let f = |v: u64, s: u32| (v >> s) as u16 as i16 as i32;
            let mode = (val >> 32) as u32;
            if mode == 0 {
                re3.copy_rect(f(a, 0), f(a, 16), f(a, 32), f(a, 48), f(val, 0), f(val, 16));
            } else {
                re3.copy_rect_gl(f(a, 0), f(a, 16), f(a, 32), f(a, 48), f(val, 0), f(val, 16), mode);
            }
        }
        RE3_OP_READ_ADVANCE => re3.read_buffer(),
        RE3_OP_PIXFMT => re3.set_pixfmt(val as u32),
        RE3_OP_ZCTL => re3.set_zctl(val as u32),
        RE3_OP_STENCIL => re3.set_stencil(val),
        RE3_OP_SET_BLENDER => re3.set_blend(val as u32),
        RE3_OP_SET_ALPHA => {
            re3.ctx.a = (val as u32) as i64;
            re3.ctx.da = (val >> 32) as u32 as i32 as i64;
        }
        RE3_OP_ZFILL_A => re3.ctx.zfill_rect = val,
        RE3_OP_ZFILL_B => {
            let rect = re3.ctx.zfill_rect;
            re3.zfill(rect, val);
        }
        _ => {}
    }
}

/// How a run of spans is shaped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpanClass {
    /// Any instruction, mostly horizontal one-pixel steps, positions mostly on screen.
    Mixed,
    /// SMOOTH steps below 1/16 pixel, so consecutive indices land on one pixel.
    Revisit,
    /// Starts at or beyond the right or top edge and walks in or stays out, or a flat span runs off the edge.
    OffScreen,
    /// SPAN_LEN 0.
    ZeroLength,
}

impl SpanClass {
    pub const ALL: [SpanClass; 4] = [SpanClass::Mixed, SpanClass::Revisit, SpanClass::OffScreen, SpanClass::ZeroLength];
}

/// Random scenes, each a list of entries.
pub(super) struct Scene {
    pub rng: Rng,
}

impl Scene {
    pub fn new(seed: u64) -> Scene {
        Scene { rng: Rng::new(seed) }
    }

    /// A random pipeline configuration, every key field uniform.
    pub fn configure(&mut self) -> Vec<Entry> {
        let rng = &mut self.rng;
        let mut regs: Vec<(usize, u32)> = vec![
            (RE3_LOGIC_OP, rng.below(16) as u32),
            (RE3_COLOR_PLANE_MASK, if rng.chance(0.5) { 0x00ff_ffff } else { rng.u32() }),
            (RE3_AUX_PLANE_MASK, rng.u32()),
            (RE3_SKIP_POPUP, rng.below(2) as u32),
            (RE3_AUX_VALUE, rng.u32()),
            (RE3_WID_VALUE, rng.u32()),
            (RE3_POPUP_VALUE, rng.u32()),
            (RE3_PATTERN_ON, rng.below(2) as u32),
            (RE3_PATTERN_ANCHOR, rng.below(2) as u32),
            (RE3_DITHER_ON, rng.below(2) as u32),
            (RE3_WID_TEST_ON, rng.below(2) as u32),
            (RE3_WINDOW_ID, rng.u32()),
            (RE3_FB_OPTIONS, rng.u32()),
            (RE3_Z_COMPARE, rng.u32()),
        ];
        // Scissor: mostly the screen, sometimes a window, sometimes empty.
        let (xmin, xmax, ymin, ymax) = match rng.below(3) {
            0 => (0, FB_W as u32 - 1, 0, FB_H as u32 - 1),
            1 => {
                let x0 = rng.below(1300) as u32;
                let y0 = rng.below(1050) as u32;
                (x0, x0 + rng.below(400) as u32, y0, y0 + rng.below(300) as u32)
            }
            _ => (rng.u32(), rng.u32(), rng.u32(), rng.u32()),
        };
        regs.extend([(RE3_CLIP_X_LO, xmin), (RE3_CLIP_X_HI, xmax), (RE3_CLIP_Y_LO, ymin), (RE3_CLIP_Y_HI, ymax)]);
        let pixfmt = rng.below(8) as u32;
        // zctl: enable, func, Z write mask (often all, sometimes partial).
        let zm = if rng.chance(0.6) { 0x00ff_ffff } else { rng.u32() & 0x00ff_ffff };
        let zctl = rng.below(2) as u32 | (rng.below(8) as u32) << 1 | zm << 8;
        let mut st = rng.next();
        st &= !(0xffff_f << 28);
        st |= (rng.below(16) << 28) | (rng.below(16) << 32) | (rng.below(16) << 36);
        let blend = rng.below(2) as u32 | (rng.below(8) as u32) << 1 | (rng.below(8) as u32) << 4;
        // Blending runs only with COPY, so give it that logic op most of the time.
        if blend & 1 != 0 && rng.chance(0.75) {
            regs[0] = (RE3_LOGIC_OP, ROP_COPY);
        }
        let (a, da) = (rng.below(0x8_0000), rng.range(-0x2000, 0x2000));
        let mut out: Vec<Entry> = regs.into_iter().map(|(r, v)| (r as u32, v as u64)).collect();
        out.extend([
            (RE3_OP_PIXFMT, pixfmt as u64),
            (RE3_OP_ZCTL, zctl as u64),
            (RE3_OP_STENCIL, st),
            (RE3_OP_SET_BLENDER, blend as u64),
            (RE3_OP_SET_ALPHA, (a as u32 as u64) | (da as i32 as u32 as u64) << 32),
        ]);
        out
    }

    /// `configure`, with the pixel format `fmt`.
    pub fn configure_pixfmt(&mut self, fmt: u32) -> Vec<Entry> {
        let mut e = self.configure();
        e.iter_mut().filter(|x| x.0 == RE3_OP_PIXFMT).for_each(|x| x.1 = fmt as u64);
        e
    }

    /// One span of class `class`: its registers, then the trigger as the last entry.
    pub fn span(&mut self, class: SpanClass) -> Vec<Entry> {
        let rng = &mut self.rng;
        let mut draw_op = [DRAW_SMOOTH, DRAW_FLAT_5, DRAW_FLAT_20][rng.below(3) as usize];
        let horizontal = rng.chance(0.7);
        let (dx, dy) = if horizontal {
            (1u32 << 14, 0)
        } else {
            (rng.range(-0x6000, 0x6000) as i32 as u32, rng.range(-0x6000, 0x6000) as i32 as u32)
        };
        let n = if rng.chance(0.1) { rng.below(0x800) } else { rng.below(90) } as u32;
        let pos = |rng: &mut Rng, max: u64| {
            if rng.chance(0.8) { rng.below(max) as u32 } else { rng.u32() }
        };
        let x = pos(rng, 1340);
        let y = pos(rng, 1060);
        let mut regs = [
            (RE3_PATTERN_LO, rng.u32()),
            (RE3_PATTERN_HI, rng.u32()),
            (RE3_SUBPIXEL, rng.u32()),
            (RE3_X_STEP, dx),
            (RE3_Y_STEP, dy),
            (RE3_RED_START, rng.u32()),
            (RE3_GREEN_START, rng.u32()),
            (RE3_BLUE_START, rng.u32()),
            (RE3_RED_STEP, rng.range(-0x4000, 0x4000) as i32 as u32),
            (RE3_GREEN_STEP, rng.range(-0x4000, 0x4000) as i32 as u32),
            (RE3_BLUE_STEP, if rng.chance(0.2) { rng.u32() } else { rng.range(-0x4000, 0x4000) as i32 as u32 }),
            (RE3_Z_START, rng.u32()),
            (RE3_Z_STEP_INT, rng.range(-0x40, 0x40) as i32 as u32),
            (RE3_Z_STEP_FRAC, rng.u32()),
            (RE3_CUR_X, x),
            (RE3_CUR_Y, y),
            (RE3_SPAN_LEN, n),
        ];
        let mut set = |reg: usize, v: u32| regs.iter_mut().filter(|r| r.0 == reg).for_each(|r| r.1 = v);
        match class {
            SpanClass::Mixed => {}
            SpanClass::Revisit => {
                draw_op = DRAW_SMOOTH;
                let still = rng.chance(0.25);
                let mut step = || if still { 0 } else { rng.range(-0x3ff, 0x3ff) as i32 as u32 };
                let (sx, sy) = (step(), step());
                set(RE3_X_STEP, sx);
                set(RE3_Y_STEP, sy);
                set(RE3_CUR_X, rng.below(1300) as u32);
                set(RE3_CUR_Y, rng.below(1020) as u32);
                set(RE3_SPAN_LEN, if rng.chance(0.1) { rng.range(8, 0x7ff) } else { rng.range(8, 120) } as u32);
            }
            SpanClass::OffScreen => {
                let beyond = |rng: &mut Rng, edge: usize| (edge as u64 + rng.below(300)) as u32;
                match rng.below(4) {
                    // Starts right of the screen and walks in.
                    0 | 1 => {
                        draw_op = DRAW_SMOOTH;
                        set(RE3_X_STEP, (-(1i32 << 14)) as u32);
                        set(RE3_Y_STEP, 0);
                        set(RE3_CUR_X, beyond(rng, FB_W));
                        set(RE3_CUR_Y, rng.below(FB_H as u64) as u32);
                        set(RE3_SPAN_LEN, rng.range(1, 600) as u32);
                    }
                    // Starts above the top row, walks down in, or stays out.
                    2 => {
                        draw_op = DRAW_SMOOTH;
                        let dy = if rng.chance(0.7) { -(1i32 << 14) } else { 1 << 14 };
                        set(RE3_X_STEP, 0);
                        set(RE3_Y_STEP, dy as u32);
                        set(RE3_CUR_X, rng.below(FB_W as u64) as u32);
                        set(RE3_CUR_Y, beyond(rng, FB_H).min(0x7ff));
                        set(RE3_SPAN_LEN, rng.range(1, 600) as u32);
                    }
                    // A flat span that runs off the right edge.
                    _ => {
                        draw_op = [DRAW_FLAT_5, DRAW_FLAT_20][rng.below(2) as usize];
                        set(RE3_CUR_X, (FB_W as u64 - rng.below(20)) as u32);
                        set(RE3_CUR_Y, rng.below(FB_H as u64) as u32);
                        set(RE3_SPAN_LEN, rng.range(1, 60) as u32);
                    }
                }
            }
            SpanClass::ZeroLength => {
                set(RE3_CUR_X, rng.below(FB_W as u64) as u32);
                set(RE3_CUR_Y, rng.below(FB_H as u64) as u32);
                set(RE3_SPAN_LEN, 0);
            }
        }
        let mut out: Vec<Entry> = regs.iter().map(|&(r, v)| (r as u32, v as u64)).collect();
        out.push((RE3_DRAW_TRIGGER as u32, draw_op as u64));
        out
    }

    /// A coordinate for a copy or fill: mostly on the screen, sometimes beyond an edge or negative.
    fn coord(&mut self, extent: usize) -> i32 {
        let rng = &mut self.rng;
        if rng.chance(0.85) { rng.below(extent as u64) as i32 } else { rng.range(-300, extent as i64 + 300) as i32 }
    }

    /// A screen-to-screen copy, plain or GL (zoom, bank and depth), overlapping its source about half the time.
    pub fn copy(&mut self) -> Vec<Entry> {
        let pack = |a: i32, b: i32, c: i32, d: i32| (a as u16 as u64) | (b as u16 as u64) << 16 | (c as u16 as u64) << 32 | (d as u16 as u64) << 48;
        let (sx, sy) = (self.coord(FB_W), self.coord(FB_H));
        let rng = &mut self.rng;
        let big = rng.chance(0.05);
        let (w, h) = if big { (rng.range(1, 3000) as i32, rng.range(1, 2500) as i32) } else { (rng.range(-2, 70) as i32, rng.range(-2, 70) as i32) };
        let (dx, dy) = if rng.chance(0.5) {
            (sx + rng.range(-w as i64 - 3, w as i64 + 3) as i32, sy + rng.range(-h as i64 - 3, h as i64 + 3) as i32)
        } else {
            (self.coord(FB_W), self.coord(FB_H))
        };
        let rng = &mut self.rng;
        let mode = if rng.chance(0.5) {
            0
        } else {
            let zoom = |rng: &mut Rng| if rng.chance(0.8) { rng.range(0, 4) } else { rng.range(0, 255) } as u32;
            let (zx, zy) = (zoom(rng), zoom(rng));
            copy_mode(zx, zy, rng.below(4) as u32 * 4, rng.below(2) as u32)
        };
        vec![(RE3_OP_COPY_A, pack(sx, sy, w, h)), (RE3_OP_COPY_B, (dx as u16 as u64) | (dy as u16 as u64) << 16 | (mode as u64) << 32)]
    }

    /// A Z and stencil rectangle fill, whole-word or masked.
    pub fn zfill(&mut self) -> Vec<Entry> {
        let (x0, y0) = (self.coord(FB_W).max(0), self.coord(FB_H).max(0));
        let rng = &mut self.rng;
        // The field is 16 bits wide, so a fill can start far past the edge.
        let x0 = if rng.chance(0.05) { rng.range(FB_W as i64, 0xffff) as i32 } else { x0 };
        let (w, h) = if rng.chance(0.1) { (rng.range(0, 2000), rng.range(0, 1500)) } else { (rng.range(0, 80), rng.range(0, 80)) };
        let rect = (x0 as u64) | (y0 as u64) << 16 | ((x0 as i64 + w) as u64 & 0xffff) << 32 | ((y0 as i64 + h) as u64 & 0xffff) << 48;
        let mask = if rng.chance(0.4) { 0x0fff_ffff } else { rng.u32() };
        vec![(RE3_OP_ZFILL_A, rect), (RE3_OP_ZFILL_B, rng.u32() as u64 | (mask as u64) << 32)]
    }

    /// A host write: plane, unpack mode and position, the trigger, then enough HOST_DATA words.
    pub fn host_write(&mut self) -> Vec<Entry> {
        let mut out = self.host_setup();
        let mode = out.iter().find(|e| e.0 == RE3_UNPACK_MODE as u32).map_or(0, |e| e.1 as u32);
        let n = out.iter().find(|e| e.0 == RE3_SPAN_LEN as u32).map_or(0, |e| e.1 as u32);
        out.push((RE3_DRAW_TRIGGER as u32, DRAW_HOST_WRITE as u64));
        // A word or two more than the span takes: the extra words must change nothing.
        let words = n.div_ceil(mode + 1) + self.rng.below(3) as u32;
        out.extend((0..words).map(|_| (RE3_HOST_DATA as u32, self.rng.u32() as u64)));
        out
    }

    /// A host read: the trigger latches the first pixel, then one advance per pixel the CPU consumes.
    pub fn host_read(&mut self) -> Vec<Entry> {
        let mut out = self.host_setup();
        let n = out.iter().find(|e| e.0 == RE3_SPAN_LEN as u32).map_or(0, |e| e.1 as u32);
        out.push((RE3_DRAW_TRIGGER as u32, DRAW_HOST_READ as u64));
        out.extend((0..n).map(|_| (RE3_OP_READ_ADVANCE, 0)));
        out
    }

    fn host_setup(&mut self) -> Vec<Entry> {
        let rng = &mut self.rng;
        let plane = [HPLANE_COLOR, HPLANE_POPUP, HPLANE_AUX, HPLANE_Z, HPLANE_WID, HPLANE_COLOR_RAW, HPLANE_Z_RAW][rng.below(7) as usize];
        let mode = [0, 1, 3][rng.below(3) as usize];
        let (dx, dy) = match rng.below(4) {
            0 => (1i32 << 14, 0),
            1 => (-(1i32 << 14), 0),
            2 => (0, 1 << 14),
            _ => (rng.range(-0x5000, 0x5000) as i32, rng.range(-0x5000, 0x5000) as i32),
        };
        let max = if rng.chance(0.1) { 400 } else { 60 };
        let n = rng.range(0, max) as u32;
        let (x, y) = (rng.below(FB_W as u64 + 40) as u32, rng.below(FB_H as u64 + 40) as u32);
        vec![
            (RE3_HOST_PLANE as u32, plane as u64),
            (RE3_UNPACK_MODE as u32, mode as u64),
            (RE3_X_STEP as u32, dx as u32 as u64),
            (RE3_Y_STEP as u32, dy as u32 as u64),
            (RE3_CUR_X as u32, x as u64),
            (RE3_CUR_Y as u32, y as u64),
            (RE3_SPAN_LEN as u32, n as u64),
        ]
    }
}

/// The first place `a` and `b` differ, or None: VRAM, Z, then `state_difference`.
pub(super) fn first_difference(a: &Re3, b: &Re3) -> Option<String> {
    let word = |name: &str, p: &[u32], q: &[u32]| {
        if p == q {
            return None;
        }
        let i = p.iter().zip(q).position(|(x, y)| x != y)?;
        Some(format!("{name} differs at ({}, {}): {:#010x} against {:#010x}", i % FB_W, i / FB_W, p[i], q[i]))
    };
    word("VRAM", &a.vram[..], &b.vram[..]).or_else(|| word("Z", &a.zbuf[..], &b.zbuf[..])).or_else(|| state_difference(a, b))
}

/// The iterators and stream state, the register file, and the rows marked.
pub(super) fn state_difference(a: &Re3, b: &Re3) -> Option<String> {
    let it = |c: &Re3Context| (c.x, c.y, c.z, c.r, c.g, c.b, c.a, c.numpix, c.stream);
    if it(&a.ctx) != it(&b.ctx) {
        return Some(format!("iterators (x, y, z, r, g, b, a, numpix, stream) differ: {:?} against {:?}", it(&a.ctx), it(&b.ctx)));
    }
    if let Some(i) = a.ctx.reg.iter().zip(&b.ctx.reg).position(|(x, y)| x != y) {
        return Some(format!("register {} differs: {:#x} against {:#x}", reg_name(i), a.ctx.reg[i], b.ctx.reg[i]));
    }
    (a.rows != b.rows).then(|| "rows marked differ".to_string())
}

/// What a step changed, to show a scene class draws something.
#[derive(Default, Debug)]
pub(super) struct Effects {
    pub vram_steps: u64,
    pub z_steps: u64,
}

/// Two RE3s that start alike and are fed the same entries.
pub(super) struct Twin {
    pub reference: Box<Re3>,
    pub subject: Box<Re3>,
    pub scene: Scene,
    pub effects: Effects,
    vram_before: Vec<u32>,
    z_before: Vec<u32>,
    copy_a: [u64; 2],
}

impl Twin {
    /// Both start with the same random VRAM and Z words.
    pub fn new(seed: u64) -> Twin {
        let (mut reference, mut subject) = (new_re3(), new_re3());
        let mut scene = Scene::new(seed);
        for (a, b) in reference.vram.iter_mut().zip(subject.vram.iter_mut()) {
            *a = scene.rng.u32();
            *b = *a;
        }
        for (a, b) in reference.zbuf.iter_mut().zip(subject.zbuf.iter_mut()) {
            *a = scene.rng.u32();
            *b = *a;
        }
        let (vram_before, z_before) = (reference.vram.to_vec(), reference.zbuf.to_vec());
        Twin { reference, subject, scene, effects: Effects::default(), vram_before, z_before, copy_a: [0; 2] }
    }

    pub fn apply(&mut self, e: Entry) {
        apply(&mut self.reference, &mut self.copy_a[0], e);
        apply(&mut self.subject, &mut self.copy_a[1], e);
    }

    /// Feed `entries`; with `each`, compare the registers after every one (a read stream shows its words one at a time).
    pub fn feed(&mut self, what: &str, entries: &[Entry], each: bool) {
        for (i, &e) in entries.iter().enumerate() {
            self.apply(e);
            if let Some(d) = each.then(|| state_difference(&self.reference, &self.subject)).flatten() {
                panic!("{what}, entry {i} of {}: {d}", entries.len());
            }
        }
    }

    pub fn assert_same(&self, what: &str) {
        if let Some(d) = first_difference(&self.reference, &self.subject) {
            panic!("{what}: {d}");
        }
    }

    /// Every row a step changed is marked in both, and the next step starts with none marked.
    pub fn assert_marked(&mut self, what: &str) {
        let (mut vram, mut z) = (false, false);
        for (y, (now, was)) in self.reference.vram.chunks(FB_W).zip(self.vram_before.chunks_mut(FB_W)).enumerate() {
            if now != was {
                assert!(self.reference.rows.has(y) && self.subject.rows.has(y), "{what}: row {y} changed and is not marked");
                was.copy_from_slice(now);
                vram = true;
            }
        }
        z |= self.reference.zbuf[..] != self.z_before[..];
        self.z_before.copy_from_slice(&self.reference.zbuf[..]);
        self.effects.vram_steps += vram as u64;
        self.effects.z_steps += z as u64;
        self.reference.rows = Default::default();
        self.subject.rows = Default::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::gr2::re3_tests::live_gr2;
    use crate::dev::gr2::Gr2Variant;

    /// Each class runs `steps` times: a configuration, then a scene, compared and its rows checked.
    fn run(seed: u64, steps: usize, what: &str, mut scene: impl FnMut(&mut Scene) -> Vec<Entry>, each: bool) -> Effects {
        let mut t = Twin::new(seed);
        for step in 0..steps {
            let cfg = t.scene.configure();
            t.feed(&format!("{what} {step} configure"), &cfg, false);
            let entries = scene(&mut t.scene);
            t.feed(&format!("{what} {step}"), &entries, each);
            t.assert_same(&format!("{what} {step}"));
            t.assert_marked(&format!("{what} {step}"));
        }
        t.effects
    }

    #[test]
    fn every_scene_class_draws_and_matches_a_second_interpreter() {
        for (i, class) in SpanClass::ALL.into_iter().enumerate() {
            let fx = run(10 + i as u64, 120, &format!("{class:?} spans"), |s| s.span(class), false);
            // A zero length span draws nothing.
            assert_eq!(fx.vram_steps > 0, class != SpanClass::ZeroLength, "{class:?}: {fx:?}");
        }
        for fmt in 0..8 {
            let mut t = Twin::new(20 + fmt as u64);
            for step in 0..60 {
                let cfg = t.scene.configure_pixfmt(fmt);
                t.feed("pixel format", &cfg, false);
                let span = t.scene.span(SpanClass::Mixed);
                t.feed(&format!("pixel format {fmt} step {step}"), &span, false);
                t.assert_same(&format!("pixel format {fmt} step {step}"));
                t.assert_marked(&format!("pixel format {fmt} step {step}"));
            }
            assert!(t.effects.vram_steps > 0, "pixel format {fmt} drew nothing");
        }
        let fx = run(30, 150, "copies", |s| s.copy(), false);
        assert!(fx.vram_steps > 20, "{fx:?}");
        let fx = run(31, 150, "Z fills", |s| s.zfill(), false);
        assert!(fx.z_steps > 20, "{fx:?}");
        let fx = run(32, 150, "host writes", |s| s.host_write(), false);
        assert!(fx.vram_steps > 10 && fx.z_steps > 5, "{fx:?}");
        run(33, 100, "host reads", |s| s.host_read(), true);
    }

    #[test]
    fn a_host_read_returns_the_pixels_it_was_pointed_at() {
        let mut t = Twin::new(40);
        let words: Vec<u32> = {
            let mut e = vec![(RE3_HOST_PLANE as u32, HPLANE_COLOR_RAW as u64), (RE3_X_STEP as u32, 1 << 14), (RE3_Y_STEP as u32, 0)];
            e.extend([(RE3_CUR_X as u32, 100), (RE3_CUR_Y as u32, 7), (RE3_SPAN_LEN as u32, 4), (RE3_DRAW_TRIGGER as u32, DRAW_HOST_READ as u64)]);
            let mut got = vec![];
            t.feed("setup", &e, true);
            for _ in 0..4 {
                got.push(t.reference.ctx.reg[RE3_HOST_DATA]);
                t.apply((RE3_OP_READ_ADVANCE, 0));
            }
            got
        };
        let want: Vec<u32> = (100..104).map(|x| t.reference.vram[7 * FB_W + x]).collect();
        assert_eq!(words, want);
    }

    #[test]
    fn a_difference_is_reported_where_it_first_appears() {
        let mut t = Twin::new(50);
        assert_eq!(first_difference(&t.reference, &t.subject), None);
        t.subject.vram[3 * FB_W + 9] ^= 1;
        let d = first_difference(&t.reference, &t.subject).unwrap();
        assert!(d.starts_with("VRAM differs at (9, 3)"), "{d}");
        t.subject.vram[3 * FB_W + 9] ^= 1;
        t.subject.zbuf[FB_W * FB_H - 1] ^= 0x100;
        let d = first_difference(&t.reference, &t.subject).unwrap();
        assert!(d.starts_with(&format!("Z differs at ({}, {})", FB_W - 1, FB_H - 1)), "{d}");
        t.subject.zbuf[FB_W * FB_H - 1] ^= 0x100;
        t.subject.ctx.numpix += 1;
        assert!(first_difference(&t.reference, &t.subject).unwrap().starts_with("iterators"));
        t.subject.ctx.numpix -= 1;
        t.subject.ctx.reg[RE3_HOST_DATA] ^= 4;
        assert!(first_difference(&t.reference, &t.subject).unwrap().starts_with("register HOST_DATA"));
        t.subject.ctx.reg[RE3_HOST_DATA] ^= 4;
        t.subject.rows.mark(5, 5);
        assert_eq!(first_difference(&t.reference, &t.subject).as_deref(), Some("rows marked differ"));
    }

    #[test]
    #[should_panic(expected = "VRAM differs")]
    fn a_subject_that_draws_one_pixel_differently_fails_the_run() {
        let mut t = Twin::new(51);
        let cfg = t.scene.configure();
        t.feed("configure", &cfg, false);
        let span = t.scene.span(SpanClass::Revisit);
        t.feed("span", &span, false);
        let hit = (0..FB_W * FB_H).find(|&i| t.reference.vram[i] != t.vram_before[i]).unwrap_or(0);
        t.subject.vram[hit] = !t.subject.vram[hit];
        t.assert_same("perturbed");
    }

    /// The rig's `apply` is the board's FIFO dispatch: the same entries through a live board's RE3
    /// thread leave the same VRAM and Z as the rig does from the same random start.
    #[test]
    fn the_rig_applies_entries_as_the_board_does() {
        let g = &live_gr2(Gr2Variant::Xz);
        let mut re3 = new_re3();
        let mut copy_a = 0;
        let mut scene = Scene::new(60);
        // Random words, so a copy moves something.
        // SAFETY: the board is idle, so the RE3 thread is not writing.
        let live = unsafe { &mut *g.re3.get() };
        for (a, b) in live.vram.iter_mut().zip(re3.vram.iter_mut()) {
            *a = scene.rng.u32();
            *b = *a;
        }
        for (a, b) in live.zbuf.iter_mut().zip(re3.zbuf.iter_mut()) {
            *a = scene.rng.u32();
            *b = *a;
        }
        for step in 0..40 {
            let mut entries = scene.configure();
            entries.extend(match step % 6 {
                0 => scene.span(SpanClass::Mixed),
                1 => scene.span(SpanClass::Revisit),
                2 => scene.copy(),
                3 => scene.zfill(),
                4 => scene.host_write(),
                _ => scene.host_read(),
            });
            for e in entries {
                apply(&mut re3, &mut copy_a, e);
                while !g.re3_fifo.try_push(e.0, e.1) {
                    std::hint::spin_loop();
                }
            }
            g.wake_re3();
            g.wait_idle();
            // SAFETY: the board is idle, so the RE3 thread is not writing.
            let live = unsafe { &*g.re3.get() };
            if let Some(d) = first_difference(live, &re3) {
                if !d.starts_with("rows marked") {
                    panic!("step {step}: {d}");
                }
            }
        }
        assert!(re3.vram.iter().any(|&w| w != 0));
    }
}
