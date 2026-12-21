//! Stores of 8- and 16-bit pixels where each word has one owning
//! invocation (`imp_store16x2`, `imp_store8x4`), checked against a
//! byte-array model on imported memory in both byte orders, and a timing
//! of them against 32-bit stores. Needs a GPU that can import host memory;
//! skips without one (`IRIS_TEST_GPU=require` makes that a failure).

use std::time::Instant;

use super::super::device::set_bind_group;
use super::super::shader::{Fragment, Source};
use super::super::library;
use super::import::Rig;

const KERNELS: Fragment = Fragment::new("narrow.wgsl", include_str!("narrow.wgsl"));
const TIME: Fragment = Fragment::new("narrow_time.wgsl", include_str!("narrow_time.wgsl"));
const SPACE_IMP: Fragment = Fragment::new("narrow_space.wgsl", include_str!("narrow_space_imp.wgsl"));
const SPACE_BUF: Fragment = Fragment::new("narrow_space.wgsl", include_str!("narrow_space_buf.wgsl"));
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

/// A memory the timing kernels fill: imported host memory or a buffer in video memory.
struct Space<'a> {
    name: &'static str,
    rig: &'a Rig,
    buf: Option<wgpu::Buffer>,
    layout: wgpu::BindGroupLayout,
    group: wgpu::BindGroup,
}

impl Space<'_> {
    fn pipeline(&self, entry: &str, pixels: u32) -> wgpu::ComputePipeline {
        let src = if self.buf.is_some() {
            Source::new("narrow time buffer")
                .define("MEM_BIG_ENDIAN", 0)
                .define("MEM_BUFFER_GROUP", 0)
                .define("MEM_BUFFER_BINDING", 0)
                .library(library::MEM)
                .library(library::MEM_BUFFER)
                .library(SPACE_BUF)
                .define("P", pixels)
                .body(TIME)
        } else {
            self.rig.kernel_with(false, TIME).library(SPACE_IMP).define("P", pixels)
        };
        src.compute_pipeline(&self.rig.gpu.device, entry, &[&self.layout]).unwrap_or_else(|e| panic!("{e}"))
    }

    /// `passes` dispatches of `groups` workgroups in one submission, waited for: seconds.
    fn time(&self, pipeline: &wgpu::ComputePipeline, groups: u32, passes: u32) -> f64 {
        let (gx, gy) = (groups.min(65535), groups.div_ceil(65535));
        let start = Instant::now();
        let mut encoder = self.rig.gpu.encoder("narrow time");
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(pipeline);
            set_bind_group(&mut pass, 0, &self.group);
            for _ in 0..passes {
                pass.dispatch_workgroups(gx, gy, 1);
            }
        }
        let index = if self.buf.is_some() { self.rig.gpu.submit(encoder) } else { self.rig.gpu.submit_host_visible(encoder) };
        self.rig.gpu.wait(Some(index)).unwrap();
        start.elapsed().as_secs_f64()
    }

    fn clear(&self, words: usize) {
        match &self.buf {
            Some(b) => self.rig.gpu.write(b, 0, &vec![0u8; words * 4]),
            None => (0..words).for_each(|i| self.rig.buf.set_word(i, 0)),
        }
    }

    fn words(&self, words: usize) -> Vec<u32> {
        match &self.buf {
            Some(b) => {
                let bytes = self.rig.gpu.read_vec(b, &[(0, words as u64 * 4)]).unwrap();
                bytes.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
            }
            None => self.rig.buf.words()[..words].to_vec(),
        }
    }
}

fn colour(i: u32) -> u32 {
    i.wrapping_mul(0x9e37_79b1).wrapping_add(0x1234)
}

/// Words of the filled region that differ from what `entry` leaves when nothing is lost.
fn wrong_words(entry: &str, got: &[u32], pixels: u32) -> usize {
    let want = |j: u32| match entry {
        "px32" => colour(j),
        _ => (colour(2 * j) & 0xffff) | (colour(2 * j + 1) & 0xffff) << 16,
    };
    let words = if entry == "px32" { pixels } else { pixels / 2 };
    (0..words).filter(|&j| got[j as usize] != want(j)).count()
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// 32-bit stores, word-owning 16-bit stores and read-modify-write 16-bit stores filling the
/// same pixel counts in imported memory and in video memory, interleaved.
#[test]
#[ignore = "measurement: prints lines"]
fn narrow_store_timing() {
    const REPS: usize = 15;
    let Some(rig) = Rig::new(64 << 20, 16 << 20) else { return };
    let load = || std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim().to_owned();
    let before = load();
    let vram = rig.gpu.buffer("narrow vram", 64 << 20, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC);
    let vram_layout = rig.gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("narrow vram"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }],
    });
    let vram_group = rig.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("narrow vram"),
        layout: &vram_layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: vram.as_entire_binding() }],
    });
    let imported = Space { name: "imported", rig: &rig, buf: None, layout: rig.layout.clone(), group: rig.group.clone() };
    let video = Space { name: "video", rig: &rig, buf: Some(vram), layout: vram_layout, group: vram_group };
    let spaces = [&imported, &video];
    let entries = ["px32", "px16_words", "px16_rmw", "launch_only"];
    println!("narrow_store_timing: {}, load average before {before}", rig.gpu.caps.adapter);
    // 640x480, 1280x1024 and a 64 MiB 32-bit frame; passes per submission shrink as the fill grows.
    for (pixels, passes) in [(640u32 * 480, 20u32), (1280 * 1024, 20), (16 << 20, 4)] {
        let runs: Vec<(&Space, &str, wgpu::ComputePipeline, u32)> = spaces
            .iter()
            .flat_map(|&s| entries.iter().map(move |&e| (s, e)))
            .map(|(s, e)| {
                let threads = match e {
                    "px16_words" => pixels / 2,
                    "launch_only" => 64,
                    _ => pixels,
                };
                (s, e, s.pipeline(e, pixels), threads.div_ceil(64))
            })
            .collect();
        // One checked pass each, from zeroed memory, then the timed rounds in rotating order.
        for (s, e, p, groups) in &runs {
            s.clear(pixels as usize);
            s.time(p, *groups, 1);
            if *e != "launch_only" {
                let wrong = wrong_words(e, &s.words(pixels as usize), pixels);
                println!("narrow_store_timing: {} {pixels} px {e}: {wrong} wrong words after one pass", s.name);
                assert!(*e == "px16_rmw" || wrong == 0, "{} {e}: {wrong} wrong words", s.name);
            }
        }
        let mut times = vec![Vec::new(); runs.len()];
        for rep in 0..=REPS {
            for j in 0..runs.len() {
                let k = (j + rep) % runs.len();
                let (s, _, p, groups) = &runs[k];
                let t = s.time(p, *groups, passes);
                if rep > 0 {
                    times[k].push(t / passes as f64);
                }
            }
        }
        for ((s, e, _, _), t) in runs.iter().zip(&mut times) {
            let (min, med) = (t.iter().cloned().fold(f64::MAX, f64::min), median(t));
            let bytes = match *e {
                "px32" => pixels as f64 * 4.0,
                "launch_only" => 0.0,
                _ => pixels as f64 * 2.0,
            };
            println!("narrow_store_timing: {} {pixels} px {e}: median {:.3} ms, min {:.3} ms, {:.0} MiB/s, {} rounds of {passes}", s.name, med * 1e3, min * 1e3, bytes / med / 1048576.0, REPS);
        }
    }
    println!("narrow_store_timing: load average after {}", load());
    rig.gpu.check().unwrap();
}
