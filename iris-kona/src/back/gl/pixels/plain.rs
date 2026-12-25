//! `glDrawPixels` of RGBA or RGB bytes at zoom 1 with nothing to do on the way but a blend by source alpha. The
//! conversions are tables made by the general path's own functions. Any other draw is the general path's.

use super::*;
use crate::back::raster::ops::{blend_add, to8, unpack_colour, BlendEq, BlendFactor, FULL};
use std::ops::Range;
use std::sync::OnceLock;

/// The general path's conversions, each entry made by its own functions.
struct Tables {
    /// A source byte as a fragment's 13-bit component, and as the byte stored for it.
    source: [u32; 256],
    stored: [u32; 256],
    /// What a 12-bit window keeps for it beside that byte.
    low: [u32; 256],
    /// A stored byte as the 13-bit component a blend reads.
    read: [u32; 256],
    /// A 13-bit component as the byte stored for it.
    narrow: [u8; FULL as usize + 1],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let source = std::array::from_fn(|b| colour13(b as f32 / 255.0) as u32);
        Tables { source, stored: source.map(to8), low: source.map(|c| deep::split13([0, 0, c, 0]).1), read: std::array::from_fn(|b| unpack_colour(b as u32)[2]), narrow: std::array::from_fn(|c| to8(c as u32) as u8) }
    })
}

/// A draw that needs no fragment operation but the blend: where its rows are in the bytes and which window pixels they reach.
struct Plan<'a> {
    /// Bytes a pixel, 4 or 3.
    pixel: usize,
    rows: Vec<usize>,
    /// The window pixel of the image's first.
    origin: (i64, i64),
    /// The window pixels inside the clip rectangle.
    x: Range<i64>,
    y: Range<i64>,
    /// Each buffer's colour word, and what a 12-bit window keeps beside it.
    colour: Vec<(WordArray<'a>, Option<WordArray<'a>>)>,
    /// Blend over the stored pixels by source alpha.
    over: bool,
}

/// Draw `bytes` and return the pixels that landed, or None, with nothing drawn, for a draw the general path must take.
pub fn draw(gl: &Gl, env: &Env<'_>, h: &Header, rec: &Record, bytes: &[u8]) -> Option<u64> {
    plan(gl, env, h, rec, bytes).map(|p| store(&p, env, bytes))
}

/// None for whatever the general path would refuse or do otherwise.
fn plan<'a>(gl: &Gl, env: &Env<'a>, h: &Header, rec: &Record, bytes: &[u8]) -> Option<Plan<'a>> {
    let (p, ds) = (&gl.pix, &env.ds);
    let pixel = match (h.format, h.ty) {
        (FORMAT_RGBA, TYPE_UNSIGNED_BYTE) => 4,
        (FORMAT_RGB, TYPE_UNSIGNED_BYTE) => 3,
        _ => return None,
    };
    let b = &ds.blend;
    let over = b.enabled && (b.src, b.dst, b.eq) == (BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha, BlendEq::Add);
    let fragment_ops = ds.ownership.is_some()
        || ds.samples.is_some()
        || ds.alpha.enabled
        || (ds.stencil.enabled && ds.stencil_bits != 0)
        || ds.depth_test
        || (b.enabled && !over)
        || ds.logic.is_some()
        || ds.colour_mask != [true; 4];
    let transfer = !p.suspended && (p.map_colour || p.scale != [1.0; 4] || p.bias != [0.0; 4]);
    if fragment_ops || transfer || p.zoom != [1.0; 2] || !p.pos.valid {
        return None;
    }
    // Every position and size here is a whole number an f32 holds, so the general path's spans are the same pixels.
    let (px, py) = (p.pos.x + h.column as f32, p.pos.y);
    if !(px.abs() < 1048576.0 && py.abs() < 1048576.0 && h.w <= 1 << 22 && h.h <= 1 << 22) {
        return None;
    }
    let g = h.geometry(rec)?;
    let (w, ht) = image_size(h, bytes.len())?;
    let rows = row_starts(&g, h.row_mode, ht);
    if rows.last()? + w * pixel > bytes.len() {
        return None;
    }
    let (rx, ry) = (px.floor() as i64, py.floor() as i64);
    let ([ox, oy], c) = (ds.origin.map(i64::from), &ds.clip);
    let buffer = |(&w, &low): (&u32, &u32)| Some((env.store.array(w as usize)?, if low == 0 { None } else { Some(env.store.array(low as usize)?) }));
    let colour = ds.colour[..ds.colours as usize].iter().zip(&ds.low).map(buffer).collect::<Option<_>>()?;
    let x = rx.max(c.x0 as i64 - ox)..(rx + w as i64).min(c.x1 as i64 - ox);
    let y = ry.max(c.y0 as i64 - oy)..(ry + ht as i64).min(c.y1 as i64 - oy);
    Some(Plan { pixel, rows, origin: (rx, ry), x, y, colour, over })
}

fn store(p: &Plan<'_>, env: &Env<'_>, bytes: &[u8]) -> u64 {
    if p.x.is_empty() || p.y.is_empty() {
        return 0;
    }
    let n = (p.x.end - p.x.start) as usize;
    let [ox, oy] = env.ds.origin.map(i64::from);
    for y in p.y.clone() {
        let from = p.rows[(y - p.origin.1) as usize] + (p.x.start - p.origin.0) as usize * p.pixel;
        let src = &bytes[from..from + n * p.pixel];
        let at = (oy + y) as usize * env.store.width() as usize + (ox + p.x.start) as usize;
        let t = tables();
        for (a, low) in &p.colour {
            match (p.pixel, p.over, low) {
                (4, true, None) => row_over::<4>(a, at, src),
                (_, true, None) => row_over::<3>(a, at, src),
                (4, true, Some(l)) => row_over_deep::<4>(a, l, at, src),
                (_, true, Some(l)) => row_over_deep::<3>(a, l, at, src),
                (n, false, _) => {
                    for (a, t) in [(a, &t.stored)].into_iter().chain(low.iter().map(|l| (l, &t.low))) {
                        if n == 4 { row::<4>(a, t, at, src) } else { row::<3>(a, t, at, src) }
                    }
                }
            }
        }
    }
    n as u64 * (p.y.end - p.y.start) as u64
}

fn row<const N: usize>(a: &WordArray<'_>, t: &[u32; 256], at: usize, src: &[u8]) {
    for (k, q) in src.as_chunks::<N>().0.iter().enumerate() {
        let alpha = if N == 4 { t[q[3] as usize] } else { t[255] };
        let word = alpha << 24 | t[q[0] as usize] << 16 | t[q[1] as usize] << 8 | t[q[2] as usize];
        // SAFETY: the pixel is inside the clip rectangle, which is inside the screen.
        unsafe { a.store(at + k, word) };
    }
}

fn row_over<const N: usize>(a: &WordArray<'_>, at: usize, src: &[u8]) {
    let t = tables();
    for (k, q) in src.as_chunks::<N>().0.iter().enumerate() {
        let s = [q[0], q[1], q[2], if N == 4 { q[3] } else { 255 }].map(|b| t.source[b as usize]);
        // SAFETY: the pixel is inside the clip rectangle, which is inside the screen.
        let [da, dr, dg, db] = unsafe { a.load(at + k) }.to_be_bytes();
        let d = [dr, dg, db, da].map(|b| t.read[b as usize]);
        let [r, g, b, alpha] = blend_add(s, d, BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha, [0; 4]).map(|c| t.narrow[c as usize]);
        // SAFETY: as above.
        unsafe { a.store(at + k, u32::from_be_bytes([alpha, r, g, b])) };
    }
}

/// `row_over` in a 12-bit window.
fn row_over_deep<const N: usize>(a: &WordArray<'_>, low: &WordArray<'_>, at: usize, src: &[u8]) {
    let t = tables();
    for (k, q) in src.as_chunks::<N>().0.iter().enumerate() {
        let s = [q[0], q[1], q[2], if N == 4 { q[3] } else { 255 }].map(|b| t.source[b as usize]);
        // SAFETY: the pixel is inside the clip rectangle, which is inside the screen.
        let d = deep::each(unsafe { deep::join(a.load(at + k), low.load(at + k)) }, deep::to13);
        let out = blend_add(s, d, BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha, [0; 4]);
        let (word, rest) = deep::split13(out);
        // SAFETY: as above.
        unsafe {
            a.store(at + k, word);
            low.store(at + k, rest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::back::raster::multisample::Samples;
    use crate::back::raster::ops::{Compare, LogicOp, Ownership};
    use crate::back::raster::{BlendState, Rect};
    use crate::back::store::DEEP_PLANES;

    /// The benchmark's images: format, type, and whether they blend by source alpha.
    const SCENES: [(&str, u32, u32, bool); 4] = [
        ("RGBA bytes", FORMAT_RGBA, TYPE_UNSIGNED_BYTE, false),
        ("RGB bytes", FORMAT_RGB, TYPE_UNSIGNED_BYTE, false),
        ("RGBA over", FORMAT_RGBA, TYPE_UNSIGNED_BYTE, true),
        ("RGBA shorts", FORMAT_RGBA, TYPE_UNSIGNED_SHORT, false),
    ];

    const OVER: BlendState = BlendState { enabled: true, src: BlendFactor::SrcAlpha, dst: BlendFactor::OneMinusSrcAlpha, eq: BlendEq::Add, constant: [1, 2, 3, 4] };

    const W: u32 = 64;
    const H: u32 = 48;

    fn random(mut seed: u32) -> impl FnMut(u32) -> u32 {
        move |n| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        }
    }

    /// A draw over planes filled from `seed`: what it leaves in them and what it counts.
    fn run(general: bool, gl: &Gl, ds: DrawState, h: &Header, bytes: &[u8], seed: u32) -> (u64, String) {
        let store = PixelStore::new(W, H);
        let mut rnd = random(seed);
        for w in (2..=8).chain([DID_PLANE, DEEP_PLANES, DEEP_PLANES + 1]) {
            store.ensure(w);
            (0..W * H).for_each(|i| assert!(store.write(i % W, i / W, w, rnd(1 << 24) << 8 | rnd(256))));
        }
        let (mut gl, env, mut c) = (gl.clone(), Env { store: &store, ds }, Counts::default());
        if general {
            c.draws += 1;
            let rec = gl.pix.unpack_in_force();
            draw_general(&mut gl, &mut c, &env, h, &rec, bytes);
        } else {
            super::super::draw(&mut gl, &mut c, &env, &[h.w, h.h, h.format, h.ty, h.offset, h.dma as u32, h.row_mode, h.column], bytes);
        }
        (store.checksum(), format!("{c:?}"))
    }

    fn taken(gl: &Gl, ds: DrawState, h: &Header, bytes: &[u8]) -> bool {
        let store = PixelStore::new(W, H);
        [2, 3, DEEP_PLANES, DEEP_PLANES + 1].into_iter().for_each(|w| store.ensure(w));
        plan(gl, &Env { store: &store, ds }, h, &gl.pix.unpack_in_force(), bytes).is_some()
    }

    /// Random draws leave the same planes and counts by either path, and this one takes every whole draw that has
    /// no operation but that blend, no transfer stage and no zoom, and no other.
    #[test]
    fn a_plain_byte_draw_stores_what_the_general_path_stores() {
        let mut rnd = random(0x9e37_79b9);
        let mut seen = [0; 2];
        for case in 0..900 {
            let (w, h) = (1 + rnd(40), 1 + rnd(24));
            let (x0, y0) = (rnd(40) as i32, rnd(30) as i32);
            let clip = Rect { x0, y0, x1: (x0 + 1 + rnd(40) as i32).min(W as i32), y1: (y0 + 1 + rnd(30) as i32).min(H as i32) };
            let mut ds = DrawState { origin: [rnd(12) as i32, rnd(12) as i32], clip, colour: [2, 3], colours: rnd(3) as u8, ..DrawState::default() };
            if rnd(2) == 0 {
                ds.low = [DEEP_PLANES as u32, DEEP_PLANES as u32 + 1];
            }
            let op = rnd(16);
            match op {
                1 => (ds.alpha.enabled, ds.alpha.func, ds.alpha.reference) = (true, Compare::Less, 4000),
                2 => (ds.stencil_bits, ds.stencil_word, ds.stencil.enabled, ds.stencil.func, ds.stencil.reference) = (8, 5, true, Compare::Notequal, 7),
                3 => (ds.depth_bits, ds.depth_word, ds.depth_test, ds.depth_func) = (24, 4, true, Compare::Less),
                4 => ds.blend.enabled = true,
                5 => ds.logic = Some(LogicOp::Xor),
                6 => ds.colour_mask = [true, false, true, true],
                7 => ds.ownership = Some(Ownership { reference: 1, mask: 3 }),
                8 => ds.samples = Some(Samples { count: 4, at: [[2, 2]; 8], cover: !0, alpha_to_mask: false, alpha_to_one: false, colour: (6, 3), depth: (0, 0), stencil: (0, 0) }),
                // Stencil and depth planes with their tests off change nothing.
                9 => (ds.stencil_bits, ds.stencil_word, ds.depth_bits, ds.depth_word) = (8, 5, 24, 4),
                10..=12 => ds.blend = OVER,
                _ => {}
            }
            let mut gl = Gl::default();
            gl.pix.zoom = [[1.0, 1.0], [1.0, 1.0], [2.0, 1.0], [1.0, 0.5]][rnd(4) as usize];
            gl.pix.pos.valid = rnd(8) != 0;
            (gl.pix.pos.x, gl.pix.pos.y) = (rnd(140) as f32 / 2.0 - 3.0, rnd(100) as f32 / 2.0 - 3.0);
            gl.pix.bias[1] = [0.0, 0.0, 0.0, 0.125][rnd(4) as usize];
            gl.pix.suspended = rnd(6) == 0;
            gl.pix.unpack = Record { swap_bytes: rnd(2) == 0, lsb_first: rnd(2) == 0, alignment: [1, 2, 4, 8][rnd(4) as usize], row_length: [0, 0, w + rnd(5)][rnd(3) as usize], skip_rows: rnd(2), skip_pixels: rnd(3), ..Record::default() };
            let format = [FORMAT_RGBA, FORMAT_RGB][rnd(2) as usize];
            let hdr = Header { w, h, format, ty: TYPE_UNSIGNED_BYTE, offset: rnd(4), dma: false, row_mode: rnd(2), column: [0, 0, 5][rnd(3) as usize] };
            let mut bytes: Vec<u8> = (0..hdr.image_words(&gl.pix.unpack).unwrap() * 4).map(|_| [0, 1, 254, 255, rnd(256) as u8, rnd(256) as u8][rnd(6) as usize]).collect();
            if rnd(8) == 0 {
                bytes.truncate(bytes.len() - 1 - rnd(bytes.len() as u32 / 2) as usize);
            }
            let whole = unpack(&hdr, &gl.pix.unpack_in_force(), &bytes).is_some();
            assert_eq!(run(false, &gl, ds, &hdr, &bytes, case), run(true, &gl, ds, &hdr, &bytes, case), "case {case}: operation {op}, {hdr:?}");
            let plain = !matches!(op, 1..=8) && (gl.pix.bias[1] == 0.0 || gl.pix.suspended) && gl.pix.zoom == [1.0; 2] && gl.pix.pos.valid && whole;
            assert_eq!(taken(&gl, ds, &hdr, &bytes), plain, "case {case}: operation {op}, {hdr:?}");
            seen[plain as usize] += 1;
        }
        assert!(seen.iter().all(|&n| n > 100), "{seen:?}");
    }

    /// Of every blend, only the one by source alpha is taken.
    #[test]
    fn only_a_blend_by_source_alpha_is_plain() {
        use BlendFactor::*;
        let factors = [Zero, One, SrcColour, OneMinusSrcColour, SrcAlpha, OneMinusSrcAlpha, DstAlpha, OneMinusDstAlpha, DstColour, OneMinusDstColour, SrcAlphaSaturate, ConstantColour, OneMinusConstantColour, ConstantAlpha, OneMinusConstantAlpha];
        let hdr = Header { w: 4, h: 4, format: FORMAT_RGBA, ty: TYPE_UNSIGNED_BYTE, offset: 0, dma: false, row_mode: 0, column: 0 };
        let mut gl = Gl::default();
        gl.pix.pos.valid = true;
        for (src, dst) in factors.iter().flat_map(|&s| factors.map(|d| (s, d))) {
            for eq in [BlendEq::Add, BlendEq::Subtract, BlendEq::ReverseSubtract, BlendEq::Min, BlendEq::Max] {
                let ds = DrawState { blend: BlendState { enabled: true, src, dst, eq, ..OVER }, colour: [2, 3], colours: 1, ..DrawState::default() };
                assert_eq!(taken(&gl, ds, &hdr, &[0x80; 64]), (src, dst, eq) == (SrcAlpha, OneMinusSrcAlpha, BlendEq::Add), "{src:?} {dst:?} {eq:?}");
            }
        }
    }

    /// The size limits hold here too: a header larger than its data draws nothing and is counted.
    #[test]
    fn a_plain_draw_keeps_the_image_limits() {
        let ds = DrawState { clip: Rect { x0: 0, y0: 0, x1: W as i32, y1: H as i32 }, colour: [2, 3], colours: 1, ..DrawState::default() };
        let mut gl = Gl::default();
        gl.pix.pos.valid = true;
        let header = |w, h| Header { w, h, format: FORMAT_RGBA, ty: TYPE_UNSIGNED_BYTE, offset: 0, dma: false, row_mode: 0, column: 0 };
        for (w, h) in [(2, u32::MAX), (u32::MAX, 2), (2, 9), (3, 8)] {
            assert!(!taken(&gl, ds, &header(w, h), &[0xff; 64]), "{w}x{h}");
            assert!(run(false, &gl, ds, &header(w, h), &[0xff; 64], 1).1.contains("refused: 1"), "{w}x{h}");
        }
        assert!(taken(&gl, ds, &header(2, 8), &[0xff; 64]));
        gl.pix.unpack.row_length = 1;
        assert!(!taken(&gl, ds, &header(2, 8), &[0xff; 64]), "a row length below the width");
    }

    /// ms a draw by the general path and by `draw`, turn about: medians, and the least and most of the pairs' ratios.
    ///
    ///     cargo test --release -p iris-kona --lib plain::tests::draw_rate -- --ignored --nocapture
    #[test]
    #[ignore = "a benchmark"]
    fn draw_rate() {
        for ((name, format, ty, over), low) in SCENES.into_iter().flat_map(|s| [(s, 0), (s, DEEP_PLANES)]) {
            for (w, h) in [(16, 16), (720, 486), (1920, 1080)] {
                let store = PixelStore::new(1920, 1080);
                [2, 3, DEEP_PLANES].into_iter().for_each(|k| store.ensure(k));
                let mut ds = DrawState { clip: Rect { x0: 0, y0: 0, x1: 1920, y1: 1080 }, colour: [2, 3], colours: 1, ..DrawState::default() };
                ds.blend = BlendState { enabled: over, ..OVER };
                ds.low[0] = low as u32;
                let (env, mut c, mut gl, rec) = (Env { store: &store, ds }, Counts::default(), Gl::default(), Record::default());
                let hdr = Header { w, h, format, ty, offset: 0, dma: false, row_mode: 0, column: 0 };
                let mut rnd = random(1);
                let bytes: Vec<u8> = (0..hdr.image_words(&rec).unwrap() * 4).map(|_| rnd(256) as u8).collect();
                let draws = (1 << 21) / (w * h) + 1;
                let mut time = |general: bool| {
                    let t = std::time::Instant::now();
                    for _ in 0..draws {
                        if general {
                            draw_general(&mut gl, &mut c, &env, &hdr, &rec, &bytes);
                        } else {
                            super::super::draw(&mut gl, &mut c, &env, &[w, h, format, ty, 0, 0, 0, 0], &bytes);
                        }
                    }
                    t.elapsed().as_secs_f64() * 1e3 / draws as f64
                };
                let mut pairs: Vec<(f64, f64)> = (0..21).map(|k| if k % 2 == 0 { let a = time(true); (a, time(false)) } else { let b = time(false); (time(true), b) }).collect();
                let mut middle = |key: fn(&(f64, f64)) -> f64| {
                    pairs.sort_by(|a, b| key(a).total_cmp(&key(b)));
                    (key(&pairs[0]), key(&pairs[10]), key(&pairs[20]))
                };
                let (a, b, r) = (middle(|p| p.0), middle(|p| p.1), middle(|p| p.1 / p.0));
                println!("{name:<12} {:>2} bits {w:>4}x{h:<4} general {:.4} ({:.4}-{:.4}) ms, draw {:.4} ({:.4}-{:.4}) ms, ratio {:.3} ({:.3}-{:.3})", if low == 0 { 8 } else { 12 }, a.1, a.0, a.2, b.1, b.0, b.2, r.1, r.0, r.2);
            }
        }
    }
}
