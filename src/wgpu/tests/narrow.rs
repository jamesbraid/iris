//! Stores of 8- and 16-bit pixels where each word has one owning
//! invocation (`imp_store16x2`, `imp_store8x4`), checked against a
//! byte-array model on imported memory in both byte orders. Needs a GPU
//! that can import host memory; skips without one (`IRIS_REQUIRE_GPU=1`
//! makes that a failure).

use super::super::shader::{Fragment, Source};
use super::import::Rig;

const KERNELS: Fragment = Fragment::new("narrow.wgsl", include_str!("narrow.wgsl"));
const MASKS: Fragment = Fragment::new("narrow_masks.wgsl", include_str!("narrow_masks.wgsl"));

fn px16(x: u32, y: u32) -> u32 {
    (x * 0x9e37 + y * 0x7f4b + 0x1234) & 0xffff
}

fn px8(x: u32, y: u32) -> u32 {
    ((x * 0x9e37 + y * 0x7f4b + 0x12) >> 3) & 0xff
}

/// A pixel rectangle: `base` is the address of pixel 0,0, `stride` is in bytes.
#[derive(Clone, Copy, Debug)]
struct Rect {
    base: u32,
    stride: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl Rect {
    fn new(base: u32, stride: u32, (x0, y0): (u32, u32), (x1, y1): (u32, u32)) -> Rect {
        Rect { base, stride, x0, y0, x1, y1 }
    }

    /// Words one row of the rectangle touches.
    fn words_per_row(&self, size: u32) -> u32 {
        ((self.base + size * (self.x1 - 1)) >> 2) - ((self.base + size * self.x0) >> 2) + 1
    }
}

/// Guest memory in address order: the host words' bytes, little-endian.
fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn seed(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x9E37_79B1)
}

fn model_rect(mem: &mut [u8], r: &Rect, size: u32, big: bool) {
    for y in r.y0..r.y1 {
        for x in r.x0..r.x1 {
            let a = (r.base + y * r.stride + size * x) as usize;
            if size == 2 {
                let v = px16(x, y) as u16;
                mem[a..a + 2].copy_from_slice(&if big { v.to_be_bytes() } else { v.to_le_bytes() });
            } else {
                mem[a] = px8(x, y) as u8;
            }
        }
    }
}

/// Each case's rectangle of 16-bit pixels and of 8-bit pixels.
fn cases(slice: u32, len: u32) -> [(&'static str, Rect, Rect); 7] {
    [
        ("whole words", Rect::new(0x1000, 64, (0, 0), (32, 4)), Rect::new(0x1000, 64, (0, 0), (32, 4))),
        ("ragged ends", Rect::new(0x2000, 64, (3, 1), (13, 5)), Rect::new(0x2001, 64, (1, 1), (14, 5))),
        ("one pixel wide", Rect::new(0x3000, 64, (5, 0), (6, 3)), Rect::new(0x3003, 64, (6, 0), (7, 3))),
        ("one pixel", Rect::new(0x4000, 64, (4, 2), (5, 3)), Rect::new(0x4002, 64, (3, 2), (4, 3))),
        ("offset base", Rect::new(0x5002, 64, (1, 0), (10, 3)), Rect::new(0x5003, 64, (0, 0), (9, 3))),
        ("across a slice", Rect::new(slice - 40, 64, (2, 0), (28, 3)), Rect::new(slice - 9, 64, (0, 0), (21, 3))),
        ("last pixels", Rect::new(len - 16, 16, (1, 0), (8, 1)), Rect::new(len - 16, 16, (1, 0), (16, 1))),
    ]
}

fn rect_source(rig: &Rig, big: bool, r: &Rect, size: u32) -> Source {
    rig.kernel_with(big, KERNELS)
        .define("BASE", r.base)
        .define("STRIDE", r.stride)
        .define("X0", r.x0)
        .define("X1", r.x1)
        .define("Y0", r.y0)
        .define("Y1", r.y1)
        .define("WN", r.words_per_row(size))
}

fn run(rig: &Rig, src: &Source, entry: &str, groups: u32) {
    let pipeline = src.compute_pipeline(&rig.gpu.device, entry, &[&rig.layout]).unwrap_or_else(|e| panic!("{e}"));
    rig.dispatch(&pipeline, groups);
}

fn seeded(rig: &Rig) {
    for i in 0..rig.buf.layout.size() / 4 {
        rig.buf.set_word(i, seed(i));
    }
}

fn differing(got: &[u8], want: &[u8], what: &str) -> usize {
    let bad: Vec<_> = (0..got.len()).filter(|&i| got[i] != want[i]).collect();
    for &i in bad.iter().take(8) {
        eprintln!("{what}: byte {i:#x} gpu {:02x} model {:02x}", got[i], want[i]);
    }
    bad.len()
}

#[test]
fn word_owning_rects_match_the_byte_model() {
    let Some(rig) = Rig::new(4 << 20, 1 << 20) else { return };
    let len = rig.buf.layout.size() as u32;
    let slice = rig.imported.slice_bytes() as u32;
    for big in [false, true] {
        for (name, r16, r8) in cases(slice, len) {
            for (size, r, entry) in [(2, r16, "rect16"), (1, r8, "rect8")] {
                seeded(&rig);
                let mut want = bytes(&rig.buf.words());
                model_rect(&mut want, &r, size, big);
                let untouched = bytes(&(0..len as usize / 4).map(seed).collect::<Vec<_>>());
                let pixels = ((r.x1 - r.x0) * (r.y1 - r.y0)) as usize;
                assert!(want.iter().zip(&untouched).filter(|(a, b)| a != b).count() >= pixels * size as usize / 2, "{name}: the model changes little");
                let rows = r.y1 - r.y0;
                run(&rig, &rect_source(&rig, big, &r, size), entry, (r.words_per_row(size) * rows).div_ceil(64));
                let wrong = differing(&bytes(&rig.buf.words()), &want, &format!("{name} {size}-byte big={big}"));
                assert_eq!(wrong, 0, "{name} {size}-byte pixels big={big}: {wrong} bytes differ");
            }
        }
    }
    rig.gpu.check().unwrap();
}

#[test]
fn partial_masks_keep_the_other_lanes() {
    let Some(rig) = Rig::new(256 << 10, 64 << 10) else { return };
    for big in [false, true] {
        for (entry, size, words) in [("masks16", 2usize, 8usize), ("masks8", 1, 16)] {
            seeded(&rig);
            let mut want = bytes(&rig.buf.words());
            for w in 0..words {
                for lane in (0..4 / size).filter(|&lane| w >> lane & 1 == 1) {
                    let a = w * 4 + lane * size;
                    if size == 2 {
                        let v = [0x1122u16, 0x3344][lane];
                        want[a..a + 2].copy_from_slice(&if big { v.to_be_bytes() } else { v.to_le_bytes() });
                    } else {
                        want[a] = [0x11, 0x22, 0x33, 0x44][lane];
                    }
                }
            }
            run(&rig, &rig.kernel_with(big, MASKS), entry, 1);
            let wrong = differing(&bytes(&rig.buf.words()), &want, &format!("{entry} big={big}"));
            assert_eq!(wrong, 0, "{entry} big={big}: {wrong} bytes differ");
        }
    }
}
