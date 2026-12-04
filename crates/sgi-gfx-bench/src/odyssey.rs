//! VPro (Odyssey) on a player frame: a video picture put on a 1920 x 1200 desktop by pixel DMA from host memory,
//! then the frame composed, as Flame and Smoke show a clip.
//!
//! The Flame 9 target is an NTSC 720 x 486 player on a 1920 x 1200 desktop (33.4 ms a frame for 29.97 fps, 16.7 ms
//! for 60). A guest Flame 9.5.1 Play on the model uploads 648 x 540 pictures through eight DMA descriptors each
//! (measured from the DMA counters; the size is inferred from the pixel count). The 1920 x 1080 picture is the HD
//! clip the player is meant for. This stream is the file's own register-level one: it cannot mount the main crate's
//! `raster_bench.rs` or `display_bench.rs`, which need that crate's board. The stream is the register-level one the engine crate's DMA benchmark builds (a table of
//! page entries per twelve-entry descriptor, 4-byte pixels, the library's fallback source format), sent through
//! the engine's command FIFO; the picture words are a fixed pattern.

use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;
use sgi_engine::shell::drain_stalls;
use sgi_engine::{BoardEngine, GpuLoss, HostMem, Idle, Lent, MemFault, Swap, Write};
use sgi_odyssey::dev::odyssey::engine::{memory_bytes, Config, Mode, VproEngine};

use crate::harness::{measure, show, Budget, Path, Row};

const WIDGET: u32 = 11;
const KERNEL_FIFO: u32 = 0x110000;
const USER_FIFO: u32 = 0x100000;
const BACKEND_SELECT: u32 = 0x400000;
const DISPMODE_BASE: u32 = 0x2900;
const REGISTER_TAG: u32 = 0x10000;
const DEST_SELECT: u32 = 0x1017;
const WINDOW_CLIP: u32 = 0x204b;
const DESC_UPLOAD: u32 = 0x0e01;
const TABLE_HEADER: usize = 0x20;
const FORMAT: u32 = 0x0040_6d50;
const TABLE: u64 = 0xb8_0000;
const PICTURE: u64 = 0x100_0000;
const SCREEN: (u32, u32) = (1920, 1200);
/// A table holds twelve entries of at most this many bytes.
const ENTRY_BYTES: usize = 0xffff;
const TABLE_ENTRIES: usize = 12;
/// The pictures to play: label, width, height.
const PICTURES: [(&str, usize, usize); 3] =
    [("flame player 720x486 on 1920x1200", 720, 486), ("flame play picture 648x540", 648, 540), ("hd play picture 1920x1080", 1920, 1080)];

/// One descriptor table of a picture: its header words, its page entries (address over byte count) and its rows.
struct Table {
    header: [u32; 8],
    entries: Vec<u64>,
    // Only the tests read it.
    #[cfg_attr(not(test), allow(dead_code))]
    rows: usize,
}

/// The tables the driver builds for a `w` x `h` picture of 4-byte pixels at (0, 0): as many rows a table as its
/// twelve entries take.
fn tables(w: usize, h: usize) -> Vec<Table> {
    let stride = SCREEN.0.div_ceil(16);
    let rowbytes = w * 4;
    let per_table = (TABLE_ENTRIES * ENTRY_BYTES / rowbytes).max(1);
    let mut out = Vec::new();
    let mut y = 0;
    while y < h {
        let rows = per_table.min(h - y);
        let (mut at, mut left) = (PICTURE + (y * rowbytes) as u64, rows * rowbytes);
        let mut entries = Vec::new();
        while left > 0 {
            let n = left.min(ENTRY_BYTES);
            entries.push(at << 16 | n as u64);
            at += n as u64;
            left -= n;
        }
        let header = [0x2000, (y as u32) << 16, stride, (rows as u32) << 16 | w as u32, 0x8263_305a, 0, rowbytes as u32, 0x3201_0000];
        out.push(Table { header, entries, rows });
        y += rows;
    }
    out
}

/// Guest RAM, big-endian bytes in one array; the board's threads read it and the bench writes the tables.
struct Ram(RwLock<Vec<u8>>);

impl HostMem for Ram {
    fn ram_read(&self, addr: u64, out: &mut [u8], _: Swap) -> Result<(), MemFault> {
        let m = self.0.read();
        out.copy_from_slice(m.get(addr as usize..addr as usize + out.len()).ok_or(MemFault)?);
        Ok(())
    }
    fn ram_write(&self, addr: u64, data: &[u8], _: Swap) -> Result<(), MemFault> {
        let mut m = self.0.write();
        m.get_mut(addr as usize..addr as usize + data.len()).ok_or(MemFault)?.copy_from_slice(data);
        Ok(())
    }
}

struct Rig {
    e: VproEngine,
    ram: Arc<Ram>,
    now: u64,
    _lent: Vec<u64>,
}

struct Shared(Arc<Ram>);

impl HostMem for Shared {
    fn ram_read(&self, addr: u64, out: &mut [u8], swap: Swap) -> Result<(), MemFault> {
        self.0.ram_read(addr, out, swap)
    }
    fn ram_write(&self, addr: u64, data: &[u8], swap: Swap) -> Result<(), MemFault> {
        self.0.ram_write(addr, data, swap)
    }
}

impl Rig {
    fn new(path: &Path) -> Rig {
        let bytes = memory_bytes("v12").unwrap() as usize;
        let mut lent_mem = vec![0u64; bytes / 8];
        let lent = unsafe { Lent::new(lent_mem.as_mut_ptr().cast(), bytes) }.expect("lent memory");
        let ram = Arc::new(Ram(RwLock::new(vec![0; 96 << 20])));
        // Inline: the shell's threaded mode is not measured here.
        let cfg = Config { product: "v12".into(), widget: WIDGET, mode: Mode::Inline, pool: (0, 0), params: Default::default(), gpu: None };
        let e = match &path.gpu {
            Some(g) => VproEngine::with_gpu(cfg, Some(lent), Shared(ram.clone()), None, Some(g.clone()), GpuLoss::new()),
            None => VproEngine::new(cfg, Some(lent), Shared(ram.clone()), None),
        }
        .expect("a VPro engine");
        let mut r = Rig { e, ram, now: 0, _lent: lent_mem };
        r.program_scanout();
        r.window();
        r
    }

    fn put(&mut self, off: u32, bits: u32, val: u64) {
        loop {
            match self.e.write(off, bits, val) {
                Write::Done => return,
                Write::Busy => {
                    self.e.run(usize::MAX);
                }
                Write::Fault => panic!("write {off:#x}: {:?}", self.e.fault()),
            }
        }
    }

    fn word(&mut self, fifo: u32, w: u32) {
        self.put(fifo, 32, w as u64);
    }

    fn settle(&mut self) {
        self.e.run(usize::MAX);
        assert_eq!(drain_stalls(&mut self.e, &mut self.now, 1_000_000, 100_000), Idle::Yes);
    }

    /// What the X server programs: an RGB display mode for window id 0, the identity gamma ramp and the
    /// scan-out buffers of the screen's size (16-byte pixels at unit 0x2000, the id buffer after them).
    fn program_scanout(&mut self) {
        let (w, h) = SCREEN;
        let stride = w.div_ceil(16);
        let overlay = 0x2000 + stride * 16 * h.div_ceil(16) * 16;
        let backend = |r: &mut Rig, v: u32| r.put(BACKEND_SELECT, 32, v as u64);
        let entry = |r: &mut Rig, index: u32, v: u32| {
            backend(r, 0x3000_0000 | index << 14 | 1);
            backend(r, v);
        };
        entry(self, DISPMODE_BASE, 0x0096_55a6);
        backend(self, 0x3000_0000 | 0x1a00 << 14 | 0x600);
        for i in 0..0x600u32 {
            let v = if i < 0x200 { i >> 2 } else if i < 0x400 { ((i - 0x200) >> 1) + 0x80 } else { (i - 0x300) + 0x100 };
            backend(self, v << 20 | v << 10 | v);
        }
        for (i, v) in [(0, overlay), (1, 0x2000), (2, w), (3, h), (7, stride), (9, 3)] {
            entry(self, 0x2800 + i, v);
        }
    }

    /// The draw destination and the window clip, as the library sends them before a picture.
    fn window(&mut self) {
        let (w, h) = SCREEN;
        let stride = w.div_ceil(16);
        for v in [REGISTER_TAG | DEST_SELECT, 0x2000, stride, FORMAT, 0] {
            self.word(USER_FIFO, v);
        }
        // Rectangle 0 is the whole screen (origin, then far corner); the other three are empty.
        self.word(USER_FIFO, REGISTER_TAG | WINDOW_CLIP);
        for v in [0, (w - 1) << 12 | (h - 1), 0x1001, 0, 0x1001, 0, 0x1001, 0] {
            self.word(USER_FIFO, v);
        }
        self.settle();
    }

    /// One picture of `w` x `h` 4-byte pixels at (0, 0), one descriptor upload a table.
    fn picture(&mut self, w: usize, h: usize) {
        for table in tables(w, h) {
            let mut t = vec![0u8; TABLE_HEADER + TABLE_ENTRIES * 8];
            for (i, v) in table.header.iter().enumerate() {
                t[i * 4..][..4].copy_from_slice(&v.to_be_bytes());
            }
            for (i, v) in table.entries.iter().enumerate() {
                t[TABLE_HEADER + i * 8..][..8].copy_from_slice(&v.to_be_bytes());
            }
            self.ram.0.write()[TABLE as usize..TABLE as usize + t.len()].copy_from_slice(&t);
            // The descriptor: the opcode over the packed high half of the table address, then the packed low half.
            let pack = |half: u64| (half & 0x1ffff) as u32 | ((half & 0xfe_0000) << 6) as u32;
            self.put(KERNEL_FIFO, 64, (DESC_UPLOAD as u64) << 32 | pack(TABLE >> 24) as u64);
            self.put(KERNEL_FIFO, 64, (pack(TABLE & 0xff_ffff) as u64) << 32);
        }
    }
}

pub fn run(b: Budget, paths: &[Path]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (name, w, h) in PICTURES {
        // Spike: GFX_BENCH_PICTURE=hd runs only the pictures whose label contains it.
        if std::env::var("GFX_BENCH_PICTURE").is_ok_and(|f| !name.contains(&f)) {
            continue;
        }
        for path in paths {
            let mut r = Rig::new(path);
            let mut seed = 0x1234_5678u32;
            let mut px = vec![0u8; w * h * 4];
            for p in px.chunks_mut(4) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                p.copy_from_slice(&(seed | 0xff).to_be_bytes());
            }
            r.ram.0.write()[PICTURE as usize..PICTURE as usize + px.len()].copy_from_slice(&px);
            let mut out = Vec::new();
            r.picture(w, h);
            r.settle();
            let mode = BoardEngine::scanout(&mut r.e, 0, &mut out).expect("scanout");
            assert_eq!(mode, Some(SCREEN), "{name} on {}: the compose has no {}x{} display mode", path.label, SCREEN.0, SCREEN.1);
            if std::env::var("GFX_BENCH_STAGES").is_ok() {
                use std::hash::{Hash, Hasher};
                let mut hs = std::collections::hash_map::DefaultHasher::new();
                out.hash(&mut hs);
                eprintln!("PICTURE_HASH {name} {} {:016x}", path.label, hs.finish());
            }
            let at = |x: usize, y: usize| out[y * SCREEN.0 as usize + x];
            assert!(at(0, 0) != 0 && at(w - 1, h - 1) != 0 && at(w, h) == 0, "{name} on {}: the picture did not land", path.label);
            // Spike: per-stage times of each frame (GFX_BENCH_STAGES=1), in ms.
            let stages = std::env::var("GFX_BENCH_STAGES").is_ok();
            let mut st: Vec<[f64; 4]> = Vec::new();
            let mut frame = || {
                let t = Instant::now();
                r.picture(w, h);
                let t1 = t.elapsed();
                r.settle();
                let drew = t.elapsed();
                let t2 = Instant::now();
                show(&mut r.e, path.gpu.as_ref(), &mut out);
                if stages {
                    st.push([t1.as_secs_f64() * 1e3, (drew - t1).as_secs_f64() * 1e3, t2.elapsed().as_secs_f64() * 1e3, 0.0]);
                }
                drew
            };
            rows.push(measure("odyssey", name, &path.label, b, &mut frame));
            if stages {
                let n = st.len();
                let med = |i: usize| {
                    let mut v: Vec<f64> = st[b.warmup.min(n - 1)..].iter().map(|x| x[i]).collect();
                    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    v[v.len() / 2]
                };
                eprintln!("STAGES {name} {}: frames {n} (warmup {}): picture() {:.2} ms, settle() {:.2} ms, compose+wait {:.2} ms (medians)", path.label, b.warmup, med(0), med(1), med(2));
                if let Some(rep) = r.e.gpu_report() {
                    eprintln!("STAGES gpu report after {n} frames:\n{rep}");
                }
                let _ = r.e.dma_stats().report(&mut std::io::stderr());
            }
            assert!(r.e.fault().is_none(), "{name} on {}: the engine faulted: {:?}", path.label, r.e.fault());
            // One rig a picture and path, so the last picture's pixels do not stay in the next.
            drop(r);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(w: usize, h: usize) -> Vec<usize> {
        tables(w, h).iter().map(|t| t.rows).collect()
    }

    #[test]
    fn table_counts_and_rows() {
        assert_eq!(shape(720, 486), [273, 213]);
        assert_eq!(shape(648, 540), [303, 237]);
        let hd = shape(1920, 1080);
        assert_eq!(hd.len(), 11);
        assert!(hd[..10].iter().all(|&r| r == 102));
        assert_eq!(hd[10], 1080 - 1020);
    }

    #[test]
    fn entries_cover_the_rows() {
        for (_, w, h) in PICTURES {
            let ts = tables(w, h);
            assert_eq!(ts.iter().map(|t| t.rows).sum::<usize>(), h);
            for t in &ts {
                assert!(t.entries.len() <= TABLE_ENTRIES);
                let bytes: usize = t.entries.iter().map(|e| (e & 0xffff) as usize).sum();
                assert_eq!(bytes, t.rows * w * 4);
            }
        }
    }
}
