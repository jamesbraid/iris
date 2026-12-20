use super::*;
use super::texture::*;
use crate::testing::TestHost;

/// RAM the tests draw into, as the engine sees iris's: bus address `a` is `Loc` `a`.
pub(super) type O2Memory = TestHost<false>;

const BUS_OK: u32 = 0;
const BUS_BUSY: u32 = 0x100;

struct Rd {
    status: u32,
    data: u32,
}

/// The engine's register port as a bus device answers it: a status and the data.
trait Bus {
    fn write32(&self, addr: u64, val: u32) -> u32;
    fn write64(&self, addr: u64, val: u64) -> u32;
    fn read32(&self, addr: u64) -> Rd;
}

impl<H: RamHost> Bus for Engine<H> {
    fn write32(&self, addr: u64, val: u32) -> u32 {
        if self.write(addr as u32 & 0x7ffc, val as u64, 32) { BUS_OK } else { BUS_BUSY }
    }
    fn write64(&self, addr: u64, val: u64) -> u32 {
        if self.write(addr as u32 & 0x7ff8, val, 64) { BUS_OK } else { BUS_BUSY }
    }
    fn read32(&self, addr: u64) -> Rd {
        match self.read_reg(addr as u32 & 0x7ffc) {
            Some(v) => Rd { status: BUS_OK, data: v },
            None => Rd { status: BUS_BUSY, data: 0 },
        }
    }
}


/// An engine on its own thread, for tests: `write32`/`write64` retry
/// while the interface buffer is full and then wait for the engine, so
/// a test sees each write carried out; `put32`/`put64` only retry.
/// Addresses are CRIME's bus addresses; the offset is what the engine sees.
struct TestRe<const PLAIN: bool = false>(Arc<Engine<TestHost<PLAIN>>>);

impl<const PLAIN: bool> TestRe<PLAIN> {
    /// RE_THREADS and RE_BIN set the threads and bin size (`set_threads`).
    fn new(ram: Arc<TestHost<PLAIN>>) -> Self {
        let re = Arc::new(Engine::new(ram).unwrap());
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u32>().ok());
        re.set_threads(env("RE_THREADS").unwrap_or(DEFAULT_THREADS) as usize, env("RE_BIN").unwrap_or(DEFAULT_BIN));
        re.start();
        TestRe(re)
    }
    fn put32(&self, addr: u32, val: u32) {
        while !self.0.write(addr & 0x7ffc, val as u64, 32) {
            std::hint::spin_loop();
        }
    }
    fn put64(&self, addr: u32, val: u64) {
        while !self.0.write(addr & 0x7ff8, val, 64) {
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
            if let Some(v) = self.0.read_reg(addr & 0x7ffc) {
                return v;
            }
            std::hint::spin_loop();
        }
    }
}

/// The engine's thread holds the engine: stop it, and the workers.
impl<const PLAIN: bool> Drop for TestRe<PLAIN> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl<const PLAIN: bool> std::ops::Deref for TestRe<PLAIN> {
    type Target = Engine<TestHost<PLAIN>>;
    fn deref(&self) -> &Engine<TestHost<PLAIN>> {
        &self.0
    }
}



/// How fast the engine replays a recorded trace, for comparing changes
/// without a guest: RE_SPEED=trace [RE_SPEED_PASSES=n]. The trace is
/// parsed first; only the register writes are timed.
#[test]
#[ignore]
fn replay_speed() {
    let Ok(path) = std::env::var("RE_SPEED") else { return };
    let passes: u32 = std::env::var("RE_SPEED_PASSES").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let writes: Vec<(u32, u64, bool)> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut f = line.split_whitespace();
            let (w, off, val) = (f.next().unwrap(), f.next().unwrap(), f.next().unwrap());
            (u32::from_str_radix(off, 16).unwrap(), u64::from_str_radix(val, 16).unwrap(), w == "w64")
        })
        .collect();
    let m = O2Memory::from_kits(&[128, 128]).unwrap();
    m.set_ctrl(0, 0x100);
    m.set_ctrl(2, 0x100 | 4);
    let ram = Arc::new(m);
    let re = TestRe::new(ram.clone());
    let mut best = f64::MAX;
    // RE_SPEED_PROGRESS=n: print the rate every n writes, and stop with
    // the engine's state when one write waits longer than 2 s.
    let progress: usize = std::env::var("RE_SPEED_PROGRESS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let state = |re: &Engine<O2Memory>| {
        format!(
            "ib {} busy {} pool idle {} drawn {}",
            re.ib.len(),
            re.busy.load(std::sync::atomic::Ordering::Relaxed),
            re.pool.get().map_or(true, |p| p.idle()),
            re.drawn.load(std::sync::atomic::Ordering::Relaxed)
        )
    };
    for _ in 0..passes {
        let t = std::time::Instant::now();
        let mut lap = t;
        for (i, &(off, val, w64)) in writes.iter().enumerate() {
            if progress == 0 {
                if w64 {
                    re.put64(0x1500_0000 + off, val);
                } else {
                    re.put32(0x1500_0000 + off, val as u32);
                }
                continue;
            }
            let since = std::time::Instant::now();
            while (if w64 { re.0.write64((0x1500_0000 + off) as u64, val) } else { re.0.write32((0x1500_0000 + off) as u64, val as u32) }) == BUS_BUSY {
                if since.elapsed().as_secs() >= 2 {
                    let around: Vec<String> = writes[i.saturating_sub(8)..i + 1].iter().map(|&(o, v, w)| format!("{} {o:05x} {v:x}", if w { "w64" } else { "w32" })).collect();
                    panic!("write {i} waited 2 s: {}\nlast writes:\n{}", state(&re), around.join("\n"));
                }
                std::hint::spin_loop();
            }
            if (i + 1) % progress == 0 {
                let now = std::time::Instant::now();
                eprintln!("{:>9} writes {:7.2} s (+{:.3} s) {}", i + 1, (now - t).as_secs_f64(), (now - lap).as_secs_f64(), state(&re));
                lap = now;
            }
        }
        re.wait_idle();
        best = best.min(t.elapsed().as_secs_f64());
    }
    eprintln!("render-state versions: {} for {} primitives", re.state_versions() / passes as u64, re.drawn.load(std::sync::atomic::Ordering::Relaxed) / passes as u64);
    let drawn = re.drawn.load(std::sync::atomic::Ordering::Relaxed) / passes as u64;
    // A hash of all of memory, to check a change draws exactly the same.
    let hash = {
        use std::hash::{Hash, Hasher};
        let m = &*ram;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        m.raw(0, m.len()).hash(&mut h);
        h.finish()
    };
    {
        eprintln!("{}", super::jit::report());
        // RE_SPEED_KEYS=file: the kernels' keys, for tools/gen_crm_kernels.py.
        if let Ok(path) = std::env::var("RE_SPEED_KEYS") {
            let keys = super::jit::store().keys();
            std::fs::write(&path, keys.iter().map(|k| format!("{k}\n")).collect::<String>()).unwrap();
            eprintln!("{} keys in {path}", keys.len());
        }
    }
    eprintln!("replay_speed: {} writes, {drawn} primitives, best of {passes}: {:.3} s ({:.0} ns/write), memory {hash:016x}", writes.len(), best, best * 1e9 / writes.len() as f64);
}

/// Replay a recorded register trace (`re rec`) into a fresh RE and save what TLB A shows
/// at 32 bpp as a binary PPM: RE_REPLAY=trace RE_REPLAY_PPM=out.ppm. CPU writes
/// to the frame buffer are not in the trace, so only drawing shows.
#[test]
#[ignore]
fn replay_a_recorded_trace() {
    let Ok(path) = std::env::var("RE_REPLAY") else { return };
    // RE_GOURAUD="frac,vertex": gradient fraction bits and reference vertex.
    if let Some((f, v)) = std::env::var("RE_GOURAUD").ok().as_deref().and_then(|s| s.split_once(',')) {
        GOURAUD.store(f.parse::<u32>().unwrap() << 8 | v.parse::<u32>().unwrap(), std::sync::atomic::Ordering::Relaxed);
    }
    let out = std::env::var("RE_REPLAY_PPM").unwrap_or("replay.ppm".into());
    // 256 MB as two 128 MB banks, placed the way the PROM places them.
    let m = O2Memory::from_kits(&[128, 128]).unwrap();
    m.set_ctrl(0, 0x100);
    m.set_ctrl(2, 0x100 | 4);
    // RE_REPLAY_PRELOAD="0849:tex-0849.bin,...": 64 KB tiles (by tile
    // number) to fill first, for what the CPU wrote that a register
    // trace cannot hold (textures).
    // The kernel's MTE page clears in the trace zero pages the CPU later
    // refilled, so the tiles are put back every couple of thousand writes.
    let preload: Vec<(usize, Vec<u8>)> = std::env::var("RE_REPLAY_PRELOAD")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|spec| {
            let (tile, file) = spec.split_once(':').unwrap();
            (m.dma_offset(u32::from_str_radix(tile, 16).unwrap() << 16).unwrap(), std::fs::read(file).unwrap())
        })
        .collect();
    let ram = Arc::new(m);
    let re = TestRe::new(ram.clone());
    // RE_REPLAY_PRELOAD_EVERY=N: put the tiles back every N writes
    // (2000 by default; a large trace with many tiles wants fewer).
    let every: usize = std::env::var("RE_REPLAY_PRELOAD_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
    for (n, line) in std::fs::read_to_string(path).unwrap().lines().enumerate() {
        if n % every == 0 {
            re.wait_idle();
            let m = &*ram;
            for (o, data) in &preload {
                m.write(*o, data);
            }
        }
        let mut f = line.split_whitespace();
        let (w, off, val) = (f.next().unwrap(), f.next().unwrap(), f.next().unwrap());
        let (off, val) = (u32::from_str_radix(off, 16).unwrap(), u64::from_str_radix(val, 16).unwrap());
        if w == "w64" {
            re.put64(0x1500_0000 + off, val);
        } else {
            re.put32(0x1500_0000 + off, val as u32);
        }
    }
    re.wait_idle();
    let r = re.regs.lock().unwrap().clone();
    let mut mem = ram.window();
    mem.begin();
    let (w, h) = (1280u32, 1024u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    // RE_REPLAY_BUF=1 or 2: an 8-bit buffer through TLB B or C (the
    // overlay is C) instead, each index as its own grey.
    let low = std::env::var("RE_REPLAY_LOW").is_ok();
    let half = std::env::var("RE_REPLAY_HALF").ok().map(|h| if h == "hi" { 0usize } else { 2 });
    let eight: u32 = std::env::var("RE_REPLAY_BUF").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            if eight != 0 {
                if let Some(o) = Re::locate(&r, &mem, Buf { tlb: TLB_A + 0x200 * eight, bd: 1 }, x, y) {
                    let v = mem.byte(o).wrapping_mul(85);
                    rgba[i..i + 4].copy_from_slice(&[v, v, v, 255]);
                }
            } else if let Some(o) = Re::locate(&r, &mem, Buf { tlb: TLB_A, bd: 4 }, x, y) {
                rgba[i..i + 3].copy_from_slice(&mem.bytes(o, (o + 3) - (o)));
                rgba[i + 3] = 255;
                // RE_REPLAY_LOW=1: the low byte (an 8-bit window's index) as grey.
                if low {
                    rgba[i..i + 3].copy_from_slice(&[mem.byte(o + 3); 3]);
                }
                // RE_REPLAY_HALF=lo or hi: a double-pix window's A1R5G5B5 half.
                if let Some(off) = half {
                    let p = u16::from_be_bytes([mem.byte(o + off), mem.byte(o + off + 1)]) as u32;
                    let e = |v: u32| ((v << 3) | (v >> 2)) as u8;
                    rgba[i..i + 3].copy_from_slice(&[e((p >> 10) & 31), e((p >> 5) & 31), e(p & 31)]);
                }
            }
        }
    }
    write_ppm(&out, w, h, &rgba);
    // RE_REPLAY_PX="x,y x,y": the raw 32-bit words there.
    for xy in std::env::var("RE_REPLAY_PX").unwrap_or_default().split_whitespace() {
        let (x, y) = xy.split_once(',').unwrap();
        let (x, y) = (x.parse::<u32>().unwrap(), y.parse::<u32>().unwrap());
        if let Some(o) = Re::locate(&r, &mem, Buf { tlb: TLB_A, bd: 4 }, x, y) {
            eprintln!("replay px {x},{y} = {:02x}{:02x}{:02x}{:02x}", mem.byte(o), mem.byte(o + 1), mem.byte(o + 2), mem.byte(o + 3));
        }
    }
}

/// 4Dwm's minimized-window icon: an 8-bit pixmap in linear B copied to
/// the 8-bit root window (32-bit words, index in the low byte), with
/// the registers IRIX used.
#[test]
fn an_8bit_pixmap_copies_out_of_linear_b_into_the_root_window() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    // Screen: TLB A entry 0 at 0x0100_0000. Pixmap page at 0x0050_0000.
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    let src = 0x1038_fb60u32;
    let page = 0x0050_0000u32;
    let idx = (src >> 12) & 31;
    re.write64(base + TLB_LINEAR_A + 0x80 + 8 * (idx / 2), if idx & 1 == 1 { 0x8000_0000 | (page >> 12) as u64 } else { (0x8000_0000 | (page >> 12) as u64) << 32 });
    for i in 0..88u32 {
        ram.write((page | (src & 0xfff)) as usize + i as usize, &[0x21]);
    }
    re.write32(base + BUFMODE_SRC, 0x1400);
    re.write32(base + BUFMODE_DST, 0x8000_0200);
    re.write32(base + DRAWMODE, 0x0020_0208);
    re.write32(base + LOGIC_OP, 3);
    re.write32(base + PRIMITIVE, 0x0302_0000);
    re.write32(base + VERTEX_0, (10 << 16) | 0);
    re.write32(base + VERTEX_1, (20 << 16) | 0);
    re.write32(base + XFER_STEP_X, 1);
    re.write32(base + XFER_STEP_ROW, 4);
    re.write32(base + (XFER_SRC | 0x800), src);
    let m = &*ram;
    // Pixel (10, 0): word 10 of the first tile row.
    assert_eq!(&m.bytes(0x0100_0000 + 40, (0x0100_0000 + 44) - (0x0100_0000 + 40)), &[0, 0, 0, 0x21]);
}

/// NetBSD's Render text: an 8-bit glyph mask in linear B blended onto a
/// 32-bit RGBA window with ZERO, ONE_MINUS_SRC_ALPHA (black text), and
/// a 32-bit coloured one with SRC_ALPHA, ONE_MINUS_SRC_ALPHA, with the
/// registers its crime driver used.
#[test]
fn transfers_blend_onto_the_screen() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    let src = 0x1038_f000u32;
    let page = 0x0050_0000u32;
    let idx = (src >> 12) & 31;
    re.write64(base + TLB_LINEAR_A + 0x80 + 8 * (idx / 2), if idx & 1 == 1 { 0x8000_0000 | (page >> 12) as u64 } else { (0x8000_0000 | (page >> 12) as u64) << 32 });
    let screen = 0x0100_0000 + 10 * 4;
    let xfer = |smode: u32, func: u32, step: u32, data: &[u8]| {
        ram.write(screen, &[0xff; 12]);
        ram.write(page as usize, data);
        re.write32(base + BUFMODE_SRC, smode);
        re.write32(base + BUFMODE_DST, 0x228);
        re.write32(base + BLEND_CONST, 0);
        re.write32(base + BLEND_FUNC, func);
        re.write32(base + DRAWMODE, 0x0020_0478);
        re.write32(base + PRIMITIVE, 0x0302_0000);
        re.write32(base + VERTEX_0, 10 << 16);
        re.write32(base + VERTEX_1, 12 << 16);
        re.write32(base + XFER_STEP_X, step);
        re.write32(base + XFER_STEP_ROW, 0);
        re.write32(base + (XFER_SRC | 0x800), src);
        ram.bytes(screen, 12)
    };
    // Alpha 0, half and whole: white, grey and black.
    assert_eq!(xfer(0x1428, 0x05, 1, &[0, 0x80, 0xff]), [255, 255, 255, 255, 127, 127, 127, 127, 0, 0, 0, 0]);
    // Red at alpha 0, half and whole.
    let red = [0xff, 0, 0, 0, 0xff, 0, 0, 0x80, 0xff, 0, 0, 0xff];
    assert_eq!(xfer(0x1628, 0x45, 4, &red), [255, 255, 255, 255, 255, 127, 127, 191, 255, 0, 0, 255]);
}

/// The subtile layout is the 16-bit one perfly's maps were solved with,
/// and places 32-bit texels as o2gltest's self-describing RGBA8 map
/// showed (index bits x0 y0 y1 x1 x2 x3 x4 y4 y5 y2 y3 x5).
#[test]
fn texels_sit_in_the_subtile_layout() {
    for v in 0..128u32 {
        for u in 0..256u32 {
            let idx = (u & 3) | (v & 3) << 2 | ((u >> 2) & 15) << 4 | ((v >> 4) & 3) << 8 | ((v >> 2) & 3) << 10
                | ((u >> 6) & 1) << 12 | ((u >> 7) & 1) << 13 | ((v >> 6) & 1) << 14;
            assert_eq!(subtile_offset(u * 2, v), idx * 2, "16-bit ({u}, {v})");
        }
    }
    // Past one tile: Quake 2's 256 x 256 RGBA8 map uses entries 80, 81,
    // 84, 85 from 80; its 16-bit one 80 and 84.
    assert_eq!([(0, 0), (1023, 0), (0, 255), (1023, 255)].map(|(bx, y)| subtile_step(bx, y, 4)), [0, 1, 4, 5]);
    assert_eq!([(0, 0), (511, 255)].map(|(bx, y)| subtile_step(bx, y, 4)), [0, 4]);
    let bit = |v: u32, b: u32| (v >> b) & 1;
    for y in 0..64u32 {
        for x in 0..64u32 {
            let idx = bit(x, 0) | bit(y, 0) << 1 | bit(y, 1) << 2 | bit(x, 1) << 3 | bit(x, 2) << 4 | bit(x, 3) << 5
                | bit(x, 4) << 6 | bit(y, 4) << 7 | bit(y, 5) << 8 | bit(y, 2) << 9 | bit(y, 3) << 10 | bit(x, 5) << 11;
            assert_eq!(subtile_offset(x * 4, y), idx * 4, "32-bit ({x}, {y})");
        }
    }
}

/// A 64 x 64 mipmapped RGBA8 map, each level a solid colour where
/// o2gltest's was: drawn at 32 and 16 pixels wide it shows levels 1
/// and 2 (NEAREST_MIPMAP_NEAREST), at 128 the base magnified.
#[test]
fn mip_levels_come_from_their_places() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    // Texture TLB entries 92 and 93 -> tiles 0x60 and 0x61.
    re.write64(base + TLB_TEX + 8 * 23, (0x8060u64 << 48) | (0x8061u64 << 32));
    let cols: [[u8; 4]; 3] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
    {
        let m = &*ram;
        for (level, (tile, off)) in [(0x60usize, 0usize), (0x61, 0x8000), (0x60, 0xc000)].into_iter().enumerate() {
            let n = 64u32 >> level;
            for y in 0..n {
                for x in 0..n {
                    m.write((tile << 16) + off + subtile_offset(x * 4, y) as usize, &cols[level]);
                }
            }
        }
    }
    // Tiled, RGBA, 32-bit, base level 4, 6 below it,
    // NEAREST_MIPMAP_NEAREST, REPEAT, REPLACE.
    re.write32(base + TEX_MODE, 0x0129_1917);
    re.write64(base + TEX_FORMAT, 0x0000_4466_03ff_03ff);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    // A right triangle `n` pixels on a side at (0, 0) whose s runs 0..1
    // across it (1.14), so the level of detail is log2(64 / n).
    let tri = |n: u32| {
        re.write32(base + DRAWMODE, 0x0040_8078);
        re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 8, (gl(n) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(n) as u64);
        re.write64(base + TEX_SQ0, 0);
        re.write64(base + TEX_TQ0, 0);
        re.write32(base + TEX_Q0, 1 << 12);
        let step = ((16384 / n) as u64) << 12;
        re.write64(base + TEX_DSQDX, step);
        re.write64(base + TEX_DSQDY, 0);
        re.write64(base + TEX_DTQDX, 0);
        re.write64(base + TEX_DTQDY, step);
        re.write32(base + TEX_DQDX, 0);
        re.write32(base + (TEX_DQDY | 0x800), 0);
    };
    let px = |ram: &Arc<O2Memory>| ram.bytes(0x0100_0000 + 512 + 4, 3);
    tri(128);
    assert_eq!(px(&ram), &[255, 0, 0]);
    tri(32);
    assert_eq!(px(&ram), &[0, 255, 0]);
    tri(16);
    assert_eq!(px(&ram), &[0, 0, 255]);
}

/// With texture entries 92 and 93 both valid, a 32 x 32 map is still
/// read from 0x8000 into 93, its size's place, not from the first valid
/// entry: Quake 3's 32 x 32 HUD digits were missing.
#[test]
fn a_small_map_is_found_whichever_entries_are_valid() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write64(base + TLB_TEX + 8 * 23, (0x8060u64 << 48) | (0x8061u64 << 32));
    {
        let m = &*ram;
        for y in 0..32 {
            for x in 0..32 {
                m.write((0x61 << 16) + 0x8000 + subtile_offset(x * 4, y) as usize, &[30, 160, 90, 255]);
            }
        }
    }
    // Tiled, RGBA, 32-bit, level 5 of a full pyramid, NEAREST, REPLACE.
    re.write32(base + TEX_MODE, 0x0129_5417);
    re.write64(base + TEX_FORMAT, 0x0000_5555_01ff_01ff);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write32(base + DRAWMODE, 0x0040_8078);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 8, (gl(32) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(32) as u64);
    re.write64(base + TEX_SQ0, 16384 << 12);
    re.write64(base + TEX_TQ0, 16384 << 12);
    re.write32(base + TEX_Q0, 1 << 12);
    re.write64(base + TEX_DSQDX, 512 << 12);
    re.write64(base + TEX_DSQDY, 0);
    re.write64(base + TEX_DTQDX, 0);
    re.write64(base + TEX_DTQDY, 512 << 12);
    re.write32(base + TEX_DQDX, 0);
    re.write32(base + (TEX_DQDY | 0x800), 0);
    assert_eq!(ram.bytes(0x0100_0000 + 512 + 4, 3), &[30, 160, 90]);
}

/// A map smaller than 64 x 64 without mip levels is read from where its
/// size's level sits in its tile, not from the tile's start: a 16 x 16
/// RGBA8 map in entry 92 at 0xc000, with the registers IRIX's GL wrote
/// for one (textest, 2026-10-21). Read from offset 0, it drew black.
#[test]
fn a_small_map_is_read_from_its_place_in_the_tile() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write64(base + TLB_TEX + 8 * 23, 0x8060u64 << 48);
    {
        let m = &*ram;
        for y in 0..16 {
            for x in 0..16 {
                m.write((0x60 << 16) + 0xc000 + subtile_offset(x * 4, y) as usize, &[200, 100, 50, 255]);
            }
        }
    }
    // Tiled, RGBA, 32-bit, level 6 of a full pyramid, NEAREST, REPLACE.
    re.write32(base + TEX_MODE, 0x0129_9017);
    re.write64(base + TEX_FORMAT, 0x0000_6644_00ff_00ff);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write32(base + DRAWMODE, 0x0040_8078);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 8, (gl(16) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(16) as u64);
    re.write64(base + TEX_SQ0, 16384 << 12);
    re.write64(base + TEX_TQ0, 16384 << 12);
    re.write32(base + TEX_Q0, 1 << 12);
    re.write64(base + TEX_DSQDX, 1024 << 12);
    re.write64(base + TEX_DSQDY, 0);
    re.write64(base + TEX_DTQDX, 0);
    re.write64(base + TEX_DTQDY, 1024 << 12);
    re.write32(base + TEX_DQDX, 0);
    re.write32(base + (TEX_DQDY | 0x800), 0);
    assert_eq!(ram.bytes(0x0100_0000 + 512 + 4, 3), &[200, 100, 50]);
}

/// With Texture.mode bit 24 clear the map is not subtiled: its rows are
/// plain 512-byte tile rows, as a drawable's are (issue 951: a DM
/// pbuffer textured in place came out in scrambled 32 x 64 blocks). The
/// same map loaded with GLCRMTEXUSEONCE draws identically on a real O2.
#[test]
fn an_unsubtiled_map_is_read_row_by_row() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write64(base + TLB_TEX + 8 * 23, 0x8060u64 << 48);
    let texel = |x: u32, y: u32| [x as u8 * 13, y as u8 * 11, 7, 255];
    {
        let m = &*ram;
        for y in 0..16 {
            for x in 0..16 {
                m.write((0x60 << 16) + 0xc000 + (y * 512 + x * 4) as usize, &texel(x, y));
            }
        }
    }
    // As a_small_map_is_read_from_its_place_in_the_tile, bit 24 clear.
    re.write32(base + TEX_MODE, 0x0029_9017);
    re.write64(base + TEX_FORMAT, 0x0000_6644_00ff_00ff);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write32(base + DRAWMODE, 0x0040_8078);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 8, (gl(16) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(16) as u64);
    re.write64(base + TEX_SQ0, 16384 << 12);
    re.write64(base + TEX_TQ0, 16384 << 12);
    re.write32(base + TEX_Q0, 1 << 12);
    re.write64(base + TEX_DSQDX, 1024 << 12);
    re.write64(base + TEX_DSQDY, 0);
    re.write64(base + TEX_DTQDX, 0);
    re.write64(base + TEX_DTQDY, 1024 << 12);
    re.write32(base + TEX_DQDX, 0);
    re.write32(base + (TEX_DQDY | 0x800), 0);
    // Each drawn row is one texel row, in order across (this set-up's
    // first drawn row and column, 0, take the edge; the triangle covers
    // x + y < 16; t lands exactly on each row, which nearest takes). Read
    // as subtiles, a row would hop between texel rows every two texels.
    let at = |x: u32, y: u32| ram.bytes(0x0100_0000 + (y * 512 + x * 4) as usize, 3);
    for y in 1..14u32 {
        for x in 1..14 - y {
            assert_eq!(at(x, y), &texel(x, y)[..3], "({x}, {y})");
        }
    }
}

/// Ordered dithering to 5 bits: exact steps stay exact, and a value
/// between two steps comes out as a mix of both over a 4 x 4 cell, in
/// proportion (12 of 8.5 levels up from 96: 4/8 of the cell at 13).
#[test]
fn sixteen_bit_texels_follow_their_type() {
    // RGBA4: R in the top nibble (GLQuake's world and status bar).
    assert_eq!(texel16(4, 0xf84c), [255, 136, 68, 204]);
    // LUMINANCE_ALPHA: L high, A low; the lone ones where LA8 has them.
    assert_eq!(texel16(8, 0x8040), [128, 128, 128, 64]);
    assert_eq!(texel16(7, 0x8040), [128, 128, 128, 255]);
    assert_eq!(texel16(6, 0x8040), [128; 4]);
    assert_eq!(texel16(5, 0x8040), [255, 255, 255, 64]);
    // RGB and RGBA: A1R5G5B5.
    assert_eq!(texel16(2, 0xfc00), [255, 0, 0, 255]);
    assert_eq!(texel16(1, 0x001f), [0, 0, 255, 0]);
}

/// The registers a double-pix GL window draws with: the low half of each
/// word, dithering on, tile 0x100 through entry 0 of TLB A.
fn doublepix_window(re: &TestRe, dm: u32) -> u32 {
    let base = 0x1500_0000;
    re.write64(base + TLB_A, 0x8100u64 << 48);
    re.write32(base + BUFMODE_DST, 0x226);
    re.write32(base + DRAWMODE, dm);
    base
}

/// Every fragment is dithered, not only a triangle's: a flat rectangle of
/// an off-grid colour comes out mixed, and an on-grid one stays flat.
#[test]
fn dithering_reaches_rectangles_and_lines() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = doublepix_window(&re, 0x0040_0178);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    let rect = |fg: u32| {
        re.write32(base + PRIMITIVE, 0x0302_0000);
        re.write32(base + FG, fg);
        re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
        re.write64(base + (TRI_V0 + 8) + 0x800, (gl(3) as u64) << 32 | gl(3) as u64);
    };
    let reds = |n: usize| -> Vec<u32> {
        (0..n).map(|i| {
            let p = ram.bytes(0x0100_0000 + i * 512 + 2, 16);
            (0..4).map(|k| ((p[4 * k] as u32) >> 2) & 31).collect::<Vec<_>>()
        }).flatten().collect()
    };
    // 84 (+ 1/2, a flat colour) is 10.27 5-bit steps: a quarter of the
    // cell steps up (`dither_to`).
    rect(0x5400_00ff);
    let cell = reds(4);
    assert_eq!(cell.iter().filter(|&&c| c == 11).count(), 4, "{cell:?}");
    assert_eq!(cell.iter().filter(|&&c| c == 10).count(), 12, "{cell:?}");
    rect(0x5200_00ff); // 82 is 10.03 steps: on the grid
    assert_eq!(reds(4), vec![10; 16]);
    // A flat GL line of an off-grid colour through the same window.
    re.write32(base + DRAWMODE, 0x0040_0178);
    re.write32(base + FG, 0x5400_00ff);
    re.write32(base + PRIMITIVE, 0x0100_0000);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(8) as u64);
    re.write64(base + (TRI_V0 + 8) + 0x800, (gl(3) as u64) << 32 | gl(8) as u64);
    let row: Vec<u32> = (0..4).map(|k| (ram.bytes(0x0100_0000 + 8 * 512 + 2 + 4 * k, 1)[0] as u32 >> 2) & 31).collect();
    assert_eq!(row, [10, 10, 10, 11]);
}


/// The real O2's dither (`dither_to`): for each screen position the
/// first green (c + 1/4, shaded quads into a 5,5,5 window) that reaches
/// 5-bit level 1, as measured; and the 3,3,2 clear of (255, 128, 191),
/// G on levels 3/4 in a checkerboard, B on level 3 in 4 pixels.
#[test]
fn dithering_matches_the_real_o2() {
    let first = [[8, 4, 6, 2], [3, 7, 1, 5], [6, 2, 8, 4], [1, 5, 3, 7]];
    for y in 0..4 {
        for x in 0..4 {
            let c = (0..16).find(|&c| Re::dither_to(c * 16 + 4, 5, x, y) >= 1).unwrap();
            assert_eq!(c, first[y as usize][x as usize], "({x}, {y})");
        }
    }
    let g = |x: i32, y: i32| Re::dither_to(128 * 16 + 8, 3, x, y);
    assert_eq!((0..4).map(|x| g(x, 0)).collect::<Vec<_>>(), [3, 4, 3, 4]);
    assert_eq!((0..4).map(|x| g(x, 1)).collect::<Vec<_>>(), [4, 3, 4, 3]);
    let b3 = (0..16).filter(|&i| Re::dither_to(191 * 16 + 8, 2, i % 4, i / 4) == 3).count();
    assert_eq!(b3, 4);
    assert!((0..16).all(|i| Re::dither5(255, i % 4, i / 4) == 31 && Re::dither5(0, i % 4, i / 4) == 0));
}

#[test]
fn blending_follows_the_blend_register() {
    let (s, d) = ([200, 100, 0, 128], [0, 100, 200, 255]);
    // ADD, SRC_ALPHA, ONE_MINUS_SRC_ALPHA: IRIX's 0x45.
    assert_eq!(Re::blend(0x45, 0, s, d), [100, 100, 100, 191]);
    // ADD, ONE, ONE saturates.
    assert_eq!(Re::blend(0x11, 0, s, d), [200, 200, 200, 255]);
    // MIN and MAX ignore the factors.
    assert_eq!(Re::blend(0x100, 0, s, d), [0, 100, 0, 128]);
    assert_eq!(Re::blend(0x200, 0, s, d), [200, 100, 200, 255]);
    // REVERSE_SUBTRACT, ONE, ONE: d - s.
    assert_eq!(Re::blend(0x411, 0, s, d), [0, 0, 200, 127]);
    // CONSTANT_COLOR, ZERO.
    assert_eq!(Re::blend(0x080, 0x8040_2000, [255; 4], d), [128, 64, 32, 0]);
}

/// A smooth GL triangle with blending 0x45 into a 32-bit RGBA buffer
/// mixes by source alpha; with the alpha test GREATER 0x80 a
/// half-transparent one draws nothing.
#[test]
fn triangles_blend_and_alpha_test() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    let o = 0x0100_0000 + 512 + 2 * 4;
    ram.write(o, &[0, 0, 200, 255]);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    re.write32(base + BLEND_FUNC, 0x45);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    let tri = |dm: u32| {
        re.write32(base + DRAWMODE, dm);
        re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 8, (gl(16) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(8) as u64);
        // Smooth shading, flat values: R 200, G 0, B 0, A 128 (8.12).
        re.write64(base + SHADE_R, (200u64 << 12) << 32);
        re.write64(base + SHADE_R + 8, 128u64 << 12);
        re.write32(base + (FG | 0x800), 0);
    };
    tri(0x0041_0478);
    assert_eq!(&ram.bytes(o, 4), &[100, 0, 100, 191]);
    re.write32(base + ALPHA_TEST, (4 << 8) | 0x80);
    ram.write(o, &[0, 0, 200, 255]);
    tri(0x0041_0878);
    assert_eq!(&ram.bytes(o, 4), &[0, 0, 200, 255]);
}

/// A GL point takes FG even with SHADE set, and lands in its double-pix
/// half. libGLcore writes a point's colour to FG and leaves the shade
/// starts at zero, and the real O2 draws the FG colour.
#[test]
fn a_shaded_gl_point_takes_fg() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    // Double-pix A1R5G5B5, the half at offset 2.
    re.write32(base + BUFMODE_DST, 0x226);
    // GL, scissor (as IRIX always sends it: the whole space), shaded.
    re.write64(base + SCISSOR, 0x1000_1000);
    re.write32(base + DRAWMODE, 0x0051_0178);
    re.write32(base + PRIMITIVE, 0x0000_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write64(base + TRI_V0, (gl(2) as u64) << 32 | gl(1) as u64);
    re.write64(base + SHADE_R, 0);
    re.write64(base + SHADE_R + 8, 255u64 << 12);
    re.write32(base + (FG | 0x800), 0xf800_00ff);
    let o = 0x0100_0000 + 512 + 2 * 4;
    let m = &*ram;
    assert_eq!(&m.bytes(o + 2, 2), &[0x7c, 0x00], "red 31 in the half at offset 2");
}

/// A GL point covers the pixel its coordinates fall in: 2.984 is pixel 2
/// (the real O2's glprim points sit there), where a line end would round.
#[test]
fn a_gl_point_floors_its_position() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write64(base + SCISSOR, 0x1000_1000);
    re.write32(base + DRAWMODE, 0x0041_0170);
    re.write32(base + PRIMITIVE, 0x0000_0000);
    let gl = |c: u32| 0x4800_0000 | c;
    re.write64(base + TRI_V0, (gl(3 * 64 + 63) as u64) << 32 | gl(64 + 63) as u64);
    re.write32(base + (FG | 0x800), 0x1122_33ff);
    assert_eq!(&ram.bytes(0x0100_0000 + 512 + 3 * 4, 3), &[0x11, 0x22, 0x33]);
    assert_eq!(&ram.bytes(0x0100_0000 + 1024 + 4 * 4, 3), &[0, 0, 0]);
}

/// An antialiased point's pixels are blended points with the coverage in
/// FG's alpha (the driver's software walk): red at alpha 0x0f over pink.
#[test]
fn a_blended_gl_point_uses_fg_s_alpha() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write64(base + SCISSOR, 0x1000_1000);
    ram.write(0x0100_0000 + 512 + 2 * 4, &[255, 127, 191, 255]);
    // GL, blend SRC_ALPHA ONE_MINUS_SRC_ALPHA, no shade.
    re.write32(base + DRAWMODE, 0x0040_0570);
    re.write32(base + BLEND_FUNC, 0x45);
    re.write32(base + PRIMITIVE, 0x0000_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write64(base + TRI_V0, (gl(2) as u64) << 32 | gl(1) as u64);
    re.write32(base + (FG | 0x800), 0xff00_000f);
    let px = ram.bytes(0x0100_0000 + 512 + 2 * 4, 3);
    assert_eq!(px[0], 255);
    assert!((118..=120).contains(&px[1]) && (179..=181).contains(&px[2]), "{px:?}");
}

/// Line stipple repeats each pattern bit maxRepeat + 1 times (glLineStipple's
/// factor) and leaves the pattern where it stopped for the next segment.
#[test]
fn line_stipple_repeats_and_carries_on() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write64(base + SCISSOR, 0x1000_1000);
    // GL, line stipple; factor 2, pattern 0x0f0f as the driver sends it.
    re.write32(base + DRAWMODE, 0x0048_0170);
    re.write32(base + STIPPLE_PATTERN, 0xf0f0_f0f0);
    re.write32(base + STIPPLE_MODE, 0x001f_0001);
    re.write32(base + PRIMITIVE, 0x0104_0000);
    re.write32(base + FG, 0xffff_ffff);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    let line = |x0: u32, x1: u32| {
        re.write64(base + TRI_V0, (gl(x0) as u64) << 32 | gl(1) as u64);
        re.write64(base + (TRI_V0 + 8) | 0x800, (gl(x1) as u64) << 32 | gl(1) as u64);
    };
    // A strip's two segments, each without its last pixel: 0..=10 then
    // 11..=18, 8 on, 8 off, on again from 16.
    line(0, 11);
    line(11, 19);
    let on: Vec<bool> = (0..20).map(|x| ram.bytes(0x0100_0000 + 512 + x * 4, 1)[0] != 0).collect();
    let want: Vec<bool> = (0..20).map(|x| x < 8 || (16..19).contains(&x)).collect();
    assert_eq!(on, want);
    assert_eq!(re.reg32(base + STIPPLE_MODE) & 0x1f00_ff00, 9 << 24 | 1 << 8, "index 9, count 1 after 19 pixels");
}

/// An antialiased line's coverage, as the real O2 gives it: 198 on the
/// ideal line, the table's falloff a sixteenth at a time across the minor
/// axis, and the end coverage (1/64 units) on the first and last pixels.
#[test]
fn an_antialiased_line_follows_the_measured_coverage() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write64(base + SCISSOR, 0x1000_1000);
    // GL, AA line, blend SRC_ALPHA ZERO onto black, white.
    re.write32(base + DRAWMODE, 0x0040_1570);
    re.write32(base + BLEND_FUNC, 0x40);
    re.write32(base + FG, 0xffff_ffff);
    re.write32(base + PRIMITIVE, 0x0104_0000);
    // Horizontal at y = 4.25: half coverage at the start, a quarter at the end.
    re.write32(base + AA_COV, 0x2010);
    let gl = |c: u32| 0x4800_0000 | c;
    re.write32(base + AA_LINE, 0);
    re.write64(base + TRI_V0, (gl(2 * 64) as u64) << 32 | gl(4 * 64 + 16) as u64);
    re.write64(base + (TRI_V0 + 8) | 0x800, (gl(10 * 64) as u64) << 32 | gl(4 * 64 + 16) as u64);
    let px = |x: usize, y: usize| ram.bytes(0x0100_0000 + 512 * y + 4 * x, 1)[0] as u32;
    // e = 4 - 4.25: q = -4, k = 4; e = 5 - 4.25: q = 12, k = 12; e = 3 - 4.25: q = -20.
    assert_eq!((px(5, 4), px(5, 5), px(5, 3)), (179, 70, 0));
    assert_eq!(px(2, 4), 179 * 32 / 64);
    assert_eq!(px(10, 4), 179 * 16 / 64);
}

/// IRIX reads IntfBuf.ctl for the chip revision it reports: bit 0 set, as
/// on the real O2 (`IB_CONTROL` in `read_reg`).
#[test]
fn the_interface_buffer_control_reads_as_a_later_chip() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram);
    assert_eq!(re.reg32(0x1500_0000 + IB_CONTROL) & 1, 1);
}

/// A shaded GL point into an 8-bit colour-index buffer stores FG's
/// index and reads nothing as a word: flight's points read a 32-bit
/// destination at an odd byte and stopped the emulator.
#[test]
fn a_shaded_gl_point_into_an_8bit_buffer_keeps_fg() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x000);
    // GL, scissor (as IRIX always sends it: the whole space), shaded.
    re.write64(base + SCISSOR, 0x1000_1000);
    re.write32(base + DRAWMODE, 0x0051_0178);
    re.write32(base + PRIMITIVE, 0x0000_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write64(base + TRI_V0, (gl(3) as u64) << 32 | gl(1) as u64);
    re.write64(base + SHADE_R, (248u64 << 12) << 32);
    re.write32(base + (FG | 0x800), 7);
    assert_eq!(ram.bytes(0x0100_0000 + 512 + 3, 1), vec![7]);
}

/// An unblended GL line is drawn whatever its colour's alpha: amesh's
/// mesh, Gouraud lines with alpha 0 (IRIS GL RGB colours), drew nothing.
#[test]
fn an_unblended_gl_line_ignores_its_alpha() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    // GL, shaded, no blend; a line from (0, 1) to (8, 1).
    // GL, scissor (as IRIX always sends it: the whole space), shaded.
    re.write64(base + SCISSOR, 0x1000_1000);
    re.write32(base + DRAWMODE, 0x0051_0178);
    re.write32(base + PRIMITIVE, 0x0104_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(1) as u64);
    re.write64(base + TRI_V0 + 8, (gl(8) as u64) << 32 | gl(1) as u64);
    // R 200, G 100, B 50, A 0 (8.12), flat.
    re.write64(base + SHADE_R, (200u64 << 12) << 32 | 100u64 << 12);
    re.write64(base + SHADE_R + 8, (50u64 << 12) << 32);
    re.write32(base + (FG | 0x800), 0);
    let o = 0x0100_0000 + 512 + 2 * 4;
    assert_eq!(&ram.bytes(o, 3), &[200, 100, 50]);
}

/// A smooth GL line steps its colour along the major axis: the start as
/// __glCrmSmoothRGBLine writes it (the float 2048 + c, c in the low 21
/// bits as 9.12) plus dR/dx per step. Drawn flat, glprim's blue-to-
/// yellow line came out all blue.
#[test]
fn a_smooth_gl_line_steps_its_colour() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    // GL, scissor (as IRIX always sends it: the whole space), shaded.
    re.write64(base + SCISSOR, 0x1000_1000);
    re.write32(base + DRAWMODE, 0x0051_0178);
    re.write32(base + PRIMITIVE, 0x0104_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(1) as u64);
    re.write64(base + TRI_V0 + 8, (gl(8) as u64) << 32 | gl(1) as u64);
    let start = |c: f32| (2048.0 + c).to_bits() as u64;
    re.write64(base + SHADE_R, start(0.0) << 32 | start(255.0));
    re.write64(base + SHADE_R + 8, start(10.0) << 32 | start(255.0));
    // dR/dx +16, dG/dx -16; dB/dx +8.5, dA/dx 0; y slopes zero.
    re.write64(base + SHADE_GRAD, (16u64 << 12) << 32 | (-16i64 << 12) as u32 as u64);
    re.write64(base + SHADE_GRAD + 16, (8u64 << 12 | 0x800) << 32);
    re.write32(base + (FG | 0x800), 0);
    for k in [0usize, 1, 4, 7] {
        let o = 0x0100_0000 + 512 + k * 4;
        let b = 10 + (8 * k + k / 2) as u8;
        assert_eq!(&ram.bytes(o, 3), &[16 * k as u8, 255 - 16 * k as u8, b], "step {k}");
    }
}

/// The fog stage's ends are exact and its middle is half way: factor
/// 255 (x 4096) keeps the colour, 0 gives the fog colour.
#[test]
fn fog_mixes_towards_the_fog_colour_by_its_factor() {
    let c = [200, 100, 0, 77];
    let fog = 0x10_20_30_00;
    assert_eq!(Re::fog_rgb(fog, 255 << 12, c), c);
    assert_eq!(Re::fog_rgb(fog, 0, c), [0x10, 0x20, 0x30, 77]);
    assert_eq!(Re::fog_rgb(fog, -5 << 12, c), [0x10, 0x20, 0x30, 77]);
    assert_eq!(Re::fog_rgb(fog, 128 << 12 | 0xfff, c), [108, 66, 24, 77]);
    // White fogged to black reads back the factor itself, as on the real O2.
    for f8 in 0..=255i64 {
        assert_eq!(Re::fog_rgb(0, f8 << 12 | 0x800, [255, 255, 255, 255])[0], f8 as u32);
    }
}

/// Stencil ops in libGLcore's numbering (KEEP ZERO REPLACE INCR DECR
/// INVERT) and GL's comparison, reference against stored: REPLACE with
/// ref 5 marks, then LESS 4 (4 < 5) passes where the mark is.
#[test]
fn stencil_ops_follow_the_driver_s_numbering() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write64(base + TLB_A + 0x400, (0x8000u64 | 0x110) << 48);
    re.write32(base + BUFMODE_DST, 0x200);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    re.write32(base + STENCIL_MASK, 0xff);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    let tri = |n: u32, fg: u32| {
        re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 8, (gl(n) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(n) as u64);
        re.write32(base + (FG | 0x800), fg);
    };
    re.write32(base + DRAWMODE, 0x0040_0179);
    let st = |x: usize| ram.bytes(0x0110_0000 + 512 + x * 4, 1)[0];
    let px = |x: usize| ram.bytes(0x0100_0000 + 512 + x * 4 + 3, 1)[0];
    // ALWAYS, ref 5: REPLACE on pass.
    re.write32(base + STENCIL_MODE, 0x05ff_7002);
    tri(8, 1);
    assert_eq!(st(2), 5);
    // ALWAYS: INCR, then DECR twice, then INVERT.
    for (op, want) in [(3, 6), (4, 5), (4, 4), (5, 0xfb)] {
        re.write32(base + STENCIL_MODE, 0x05ff_7000 | op);
        tri(8, 1);
        assert_eq!(st(2), want, "op {op}");
    }
    // Back to 5, then LESS with ref 4 draws where 4 < stored.
    re.write32(base + STENCIL_MODE, 0x05ff_7002);
    tri(8, 1);
    re.write32(base + STENCIL_MODE, 0x04ff_1000);
    tri(32, 2);
    assert_eq!((px(2), px(20)), (2, 0));
    // ZERO on a stencil failure: NEVER clears what it touches.
    re.write32(base + STENCIL_MODE, 0x04ff_0100);
    tri(8, 3);
    assert_eq!((st(2), px(2)), (0, 2));
}

/// A flat colour-index GL triangle stores FG's index as it stands, as
/// gr_osview's bars ask (FG 2 into a pixel-type-0 buffer).
#[test]
fn a_flat_colour_index_triangle_stores_fg_as_its_index() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + BUFMODE_DST, 0x200);
    re.write32(base + DRAWMODE, 0x0040_0178);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 8, (gl(16) as u64) << 32 | gl(0) as u64);
    re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(8) as u64);
    re.write32(base + (FG | 0x800), 2);
    let m = &*ram;
    // Pixel (2, 1): row 1 of the first tile, 512 bytes a row.
    let o = 0x0100_0000 + 512 + 2 * 4;
    assert_eq!(&m.bytes(o, 4), &[0, 0, 0, 2]);
}

/// The stencil test as mirrors uses it: a triangle marks the stencil
/// (ALWAYS, ref 1, INCR from 0), then a larger one drawn where it EQUALs 1
/// lands only where the first was. Without the test the reflection was
/// drawn over the whole scene.
#[test]
fn a_stencilled_triangle_draws_only_where_the_stencil_was_marked() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    // TLB C (the stencil-depth buffer) entry 0 -> 0x0110_0000, zeroed.
    re.write64(base + TLB_A + 0x400, (0x8000u64 | 0x110) << 48);
    re.write32(base + BUFMODE_DST, 0x200);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    re.write32(base + STENCIL_MASK, 0xff);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    let tri = |n: u32, fg: u32| {
        re.write64(base + TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 8, (gl(n) as u64) << 32 | gl(0) as u64);
        re.write64(base + TRI_V0 + 16, (gl(0) as u64) << 32 | gl(n) as u64);
        re.write32(base + (FG | 0x800), fg);
    };
    // Flat, colour index, stencil test on, depth test off.
    re.write32(base + DRAWMODE, 0x0040_0179);
    re.write32(base + STENCIL_MODE, 0x01ff_7333);
    tri(8, 1);
    re.write32(base + STENCIL_MODE, 0x01ff_2000);
    tri(32, 2);
    let m = &*ram;
    let px = |x: usize, y: usize| m.bytes(0x0100_0000 + y * 512 + x * 4 + 3, 1)[0];
    let st = |x: usize, y: usize| m.bytes(0x0110_0000 + y * 512 + x * 4, 1)[0];
    assert_eq!((px(2, 1), st(2, 1)), (2, 1), "inside the mark: drawn, stencil 1");
    assert_eq!((px(20, 1), st(20, 1)), (0, 0), "outside it: neither");
}

/// A 32-bit linear end at a byte address (a start off the word) is taken
/// down to its word, not stored unaligned: opening demograph aborted the
/// emulator on a write to 0x...001. Its pixels then follow a word apart.
#[test]
fn a_32bit_linear_end_off_its_word_does_not_abort() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    {
        let m = &*ram;
        for x in 0..8u32 {
            m.write((0x0100_0000 + x * 4) as usize, &(0x1100_0000 | x).to_be_bytes());
        }
    }
    let dst = 0x1038_f001u32;
    let page = 0x0050_0000u32;
    let idx = (dst >> 12) & 31;
    re.write64(base + TLB_LINEAR_A + 0x80 + 8 * (idx / 2), if idx & 1 == 1 { 0x8000_0000 | (page >> 12) as u64 } else { (0x8000_0000 | (page >> 12) as u64) << 32 });
    re.write32(base + BUFMODE_SRC, 0x0200);
    re.write32(base + BUFMODE_DST, 0x1600);
    re.write32(base + DRAWMODE, 0x0020_0078);
    re.write32(base + PRIMITIVE, 0x0302_0000);
    re.write32(base + VERTEX_0, 0);
    re.write32(base + VERTEX_1, 7 << 16);
    re.write32(base + XFER_STEP_X, 1);
    re.write32(base + XFER_STEP_ROW, 0);
    re.write32(base + XFER_DST, dst);
    re.write32(base + (XFER_SRC | 0x800), 0);
    let m = &*ram;
    let at = (page + (dst & 0xfff & !3)) as usize;
    for x in 0..8u32 {
        let v = u32::from_be_bytes(m.bytes(at + 4 * x as usize, 4).try_into().unwrap());
        assert_eq!(v, 0x1100_0000 | x, "pixel {x}, from the word the address falls in");
    }
}

#[test]
fn rgb_pixmaps_become_rgba_on_the_way_to_the_screen() {
    // BufMode pixel types: 1 RGB, 2 RGBA, 3 ABGR, in bits 7:4.
    assert_eq!(Re::convert(0x00c0_c0c0, 0x1618, 0x228, 4), 0xc0c0_c0ff);
    assert_eq!(Re::convert(0x1122_3344, 0x228, 0x1618, 4), 0x0011_2233);
    assert_eq!(Re::convert(0x1122_3344, 0x228, 0x238, 4), 0x4433_2211);
    assert_eq!(Re::convert(0x1122_3344, 0x228, 0x228, 4), 0x1122_3344);
}

/// 4Dwm redraws jot's frame with all five screen masks (mode 0x3ff, as
/// IRIX set them): the four border strips and the title bar in mask 4.
#[test]
fn all_five_screen_masks_clip_and_their_max_edges_are_exclusive() {
    let mut r = vec![0u32; 0x4000 / 4];
    let rects = [(24, 676, 378, 684), (24, 294, 32, 676), (866, 32, 874, 294), (24, 32, 32, 294), (24, 0, 874, 32)];
    for (i, (x0, y0, x1, y1)) in rects.into_iter().enumerate() {
        r[(CLIP_RECT0 / 4) as usize + 2 * i] = (x0 << 16) | y0;
        r[(CLIP_RECT0 / 4) as usize + 2 * i + 1] = (x1 << 16) | y1;
    }
    r[(CLIP_MODE / 4) as usize] = 0x3ff;
    assert!(Re::clip_ok(&r, 400, 15), "the title bar, in mask 4");
    assert!(Re::clip_ok(&r, 24, 100), "the left border");
    assert!(!Re::clip_ok(&r, 874, 15), "max x is exclusive");
    assert!(!Re::clip_ok(&r, 400, 100), "the client area is not in any mask");
    // Mode 0x21: mask 0 alone, inside; 0x20: mask 0 alone, outside.
    r[(CLIP_MODE / 4) as usize] = 0x21;
    assert!(Re::clip_ok(&r, 30, 680) && !Re::clip_ok(&r, 400, 15));
    r[(CLIP_MODE / 4) as usize] = 0x20;
    assert!(!Re::clip_ok(&r, 30, 680) && Re::clip_ok(&r, 400, 15));
}

/// Writes left in the interface buffer as fast as it takes them draw
/// what writes carried out one at a time do, and STATUS says busy
/// until they are done.
#[test]
fn a_pipelined_engine_draws_the_same_and_reports_idle_after() {
    let draw = |re: &TestRe, wait: bool| {
        let base = 0x1500_0000;
        let w = |a: u32, v: u32| if wait { re.write32(a, v) } else { re.put32(a, v) };
        re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
        w(base + DRAWMODE, 0x0000_0278);
        w(base + LOGIC_OP, 3);
        w(base + PRIMITIVE, 0x0300_0000);
        w(base + BUFMODE_DST, 0x228);
        for i in 0..200u32 {
            w(base + FG, 0x1020_3000 | i);
            w(base + VERTEX_0, (i % 100) << 16 | (i / 100));
            w(base + (VERTEX_1 | 0x800), ((i % 100) + 3) << 16 | (i / 100));
        }
    };
    let one_ram = Arc::new(O2Memory::single(32 << 20));
    draw(&TestRe::new(one_ram.clone()), true);
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    draw(&re, false);
    let mut spins = 0;
    while re.read32((0x1500_0000 + STATUS) as u64).data != RE_STATUS_IDLE {
        spins += 1;
        assert!(spins < 50_000_000, "never idle");
    }
    assert_eq!(re.read32((0x1500_0000 + FG) as u64).data, 0x1020_3000 | 199, "a read when idle sees the last write");
    assert_eq!(ram.bytes(0x0100_0000, 0x1000), one_ram.bytes(0x0100_0000, 0x1000));
}

/// A guest that polls STATUS waiting for idle, a fixed number of times
/// as the kernel's early console setup does, sees the engine finish
/// even when the engine's thread is kept from running for far longer
/// than one poll's wait. The first read after a write still answers
/// busy without waiting long, so a driver that only checks for room
/// keeps drawing while the engine works.
#[test]
fn a_status_wait_loop_outlasts_an_engine_held_off_the_processor() {
    let re = Arc::new(Engine::new(Arc::new(O2Memory::single(32 << 20))).unwrap());
    let status = |re: &Engine<O2Memory>| re.read32((0x1500_0000 + STATUS) as u64).data;
    for i in 0..1000u32 {
        assert_eq!(re.write32((0x1500_0000 + FG) as u64, i), BUS_OK);
    }
    assert_eq!(re.status_wait(), RE_STATUS_POLL_WAIT, "the first poll after a write waits briefly");
    assert_ne!(status(&re), RE_STATUS_IDLE, "nothing has run yet");
    assert_eq!(re.status_wait(), RE_STATUS_LOOP_WAIT, "a second poll is a waiting loop");
    assert_eq!(re.write32((0x1500_0000 + FG) as u64, 1000), BUS_OK);
    assert_eq!(re.status_wait(), RE_STATUS_POLL_WAIT, "a write ends the loop");
    assert_ne!(status(&re), RE_STATUS_IDLE);
    // The engine's thread starts 200 ms from now. 256 polls of the
    // first wait alone give up after about 26 ms.
    let late = re.clone();
    let starter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        late.start();
    });
    let idle = (0..256).any(|_| status(&re) == RE_STATUS_IDLE);
    starter.join().unwrap();
    assert!(idle, "the waiting loop ran out before the engine finished");
    assert_eq!(re.read32((0x1500_0000 + FG) as u64).data, 1000);
}

/// The O2's PROM clears the bottom 32 KB of memory with the MTE, reads
/// the status word once and goes on storing into that memory without
/// looking at what it read. Its clear has to be done by the time the
/// read answers, however late the engine's thread gets to run. A clear
/// that lands later wipes what the PROM stored since: on a busy host
/// the PROM stopped at its serial loader prompt, `SL-9600-8E>`.
#[test]
fn a_status_read_answers_only_once_a_queued_transfer_is_done() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let addr = 0x0011_4000u32;
    ram.write(addr as usize, &[0x55; 0x2000]);
    let re = Arc::new(Engine::new(ram.clone()).unwrap());
    let reg = |off: u32| (0x1500_0000 + off) as u64;
    let page = addr >> 12;
    let pair = ((1u64 << 31 | page as u64) << 32) | (1u64 << 31 | (page + 1) as u64);
    assert_eq!(re.write64(reg(TLB_LINEAR_A + 8 * ((page & 31) >> 1)), pair), BUS_OK);
    for (off, val) in [(MTE_DST0, addr), (MTE_DST1, addr + 0x1fff), (MTE_FG, 0), (MTE_BYTEMASK, 0xffff_ffff), (MTE_MODE | 0x800, 0x11)] {
        assert_eq!(re.write32(reg(off), val), BUS_OK);
    }
    // The engine's thread starts 200 ms from now, far past the status
    // read's own wait.
    let late = re.clone();
    let starter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        late.start();
    });
    // The PROM's one read, retried while it answers busy as the CPU
    // retries it.
    let status = loop {
        let r = re.read32(reg(STATUS));
        if r.status != BUS_BUSY {
            break r.data;
        }
    };
    let cleared = ram.bytes(addr as usize, 0x2000).iter().all(|&b| b == 0);
    starter.join().unwrap();
    assert!(cleared, "the read answered before the clear was done");
    assert_eq!(status, RE_STATUS_IDLE);
}

/// A full interface buffer holds the CPU's write back (BUS_BUSY) with
/// nothing lost, and the status word shows the level as CRIME's 64
/// entries would: what is queued below that, one entry past it.
#[test]
fn a_full_interface_buffer_asks_the_cpu_to_retry() {
    let re = Engine::new(Arc::new(O2Memory::single(32 << 20))).unwrap();
    let level = |re: &Engine<O2Memory>| re.read32((0x1500_0000 + STATUS) as u64).data;
    for i in 0..(IB_DEPTH as u32 - 1) {
        assert_eq!(re.write32((0x1500_0000 + FG) as u64, i), BUS_OK, "write {i}");
        if i == 9 {
            assert_eq!(level(&re), 10 << RE_STATUS_IB_LEVEL_SHIFT, "ten queued, busy");
        }
    }
    assert_eq!(re.write32((0x1500_0000 + FG) as u64, 999), BUS_BUSY);
    assert_eq!(level(&re), 1 << RE_STATUS_IB_LEVEL_SHIFT, "full: busy, one entry shown");
    assert_eq!(re.read32((0x1500_0000 + FG) as u64).status, BUS_BUSY);
    let re = Arc::new(re);
    re.start();
    while re.write32((0x1500_0000 + FG) as u64, 999) == BUS_BUSY {
        std::hint::spin_loop();
    }
    re.wait_idle();
    assert_eq!(re.read32((0x1500_0000 + FG) as u64).data, 999);
}

/// The X server's Motif bevel: a rectangle into the 32-bit ABGR screen
/// with FG 0x00d4d4d4 must land as the grey 0xd4d4d400 the RGB8 window
/// shows, and into an RGBA window FG goes in unchanged.
#[test]
fn rectangles_store_fg_in_the_destination_pixel_type() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write32(base + DRAWMODE, 0x0000_0278);
    re.write32(base + LOGIC_OP, 3);
    re.write32(base + PRIMITIVE, 0x0300_0000);
    for (mode, fg, want) in [(0x238, 0x00d4_d4d4u32, [0xd4, 0xd4, 0xd4, 0]), (0x228, 0xc0c0_c000, [0xc0, 0xc0, 0xc0, 0])] {
        re.write32(base + BUFMODE_DST, mode);
        re.write32(base + FG, fg);
        re.write32(base + VERTEX_0, (4 << 16) | 0);
        re.write32(base + (VERTEX_1 | 0x800), (5 << 16) | 0);
        let m = &*ram;
        assert_eq!(&m.bytes(0x0100_0000 + 16, 4), &want, "mode {mode:#x}");
    }
}

/// glReadPixels as IRIX's OpenGL asks for it: a GL rectangle (13.6
/// vertices, both ends included) from the window's frame buffer into
/// linear A, bottom row first, packed (XFER_DST_STRIDE 4). The
/// source pixel is window-relative and the source window offset, which
/// carries the 4096 guard band, places it modulo 4096.
#[test]
fn a_read_back_fills_the_linear_buffer_bottom_row_first() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    // One 64 KB tile at 0x0010_0000: 128 x 128 pixels of 32 bits.
    let tile = 0x0010_0000u32;
    re.write64(base + TLB_A, (0x8000u64 | (tile >> 16) as u64) << 48);
    let px = |x: u32, y: u32| 0xaa00_0000 | x << 8 | y;
    {
        let m = &*ram;
        for y in 60..70u32 {
            for x in 60..70u32 {
                m.write((tile + y * 512 + x * 4) as usize, &px(x, y).to_be_bytes());
            }
        }
    }
    // Linear A page 2 (byte address 0x2000) onto 0x0030_0000.
    let buf = 0x0030_0000u32;
    re.write64(base + TLB_LINEAR_A + 8, (1u64 << 31 | (buf >> 12) as u64) << 32);
    // A window at (32, 32): offset 32 - 4096 in each half.
    re.write32(base + WINOFFSET_SRC, 0xf020_f020);
    re.write32(base + BUFMODE_SRC, 0x228);
    re.write32(base + BUFMODE_DST, 0x1228);
    re.write32(base + DRAWMODE, draw::GL | draw::PIXEL_XFER | 0xf << 3);
    re.write32(base + PRIMITIVE, 3 << 24);
    // GL rows 30 and 31 of a 64-row window: rows 33 and 32 from its top.
    let v = |x: u32, y: u32| ((4096 + x) << 6, (4096 + y) << 6);
    let ((x0, y0), (x1, y1)) = (v(30, 33), v(33, 32));
    re.write32(base + TRI_V0, x0);
    re.write32(base + TRI_V0 + 4, y0);
    re.write32(base + TRI_V0 + 8, x1);
    re.write32(base + TRI_V0 + 12, y1);
    re.write32(base + XFER_SRC, 30 << 16 | 33);
    re.write32(base + XFER_STEP_X, 1);
    re.write32(base + XFER_STEP_ROW, 1);
    re.write32(base + XFER_DST_STRIDE, 4);
    re.write32(base + (XFER_DST | 0x800), 0x2000);
    let m = &*ram;
    let got = |i: u32| u32::from_be_bytes(m.bytes((buf + 4 * i) as usize, 4).try_into().unwrap());
    for (j, row) in [65u32, 64].into_iter().enumerate() {
        for i in 0..4u32 {
            assert_eq!(got(4 * j as u32 + i), px(62 + i, row), "pixel {i} of row {j} is screen ({}, {row})", 62 + i);
        }
    }
}

/// glDrawPixels and IRIS GL's lrectwrite, the reverse of a read-back: a GL
/// rectangle (corners in the GL vertex registers, 13.6) filled from a
/// packed linear buffer, the first row at the first vertex and the rest
/// up the screen. ipaint's and mandel's images; with the X vertex
/// registers in their place they landed wherever the X server last drew.
#[test]
fn a_draw_pixels_fills_the_window_bottom_row_first() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    let tile = 0x0010_0000u32;
    re.write64(base + TLB_A, (0x8000u64 | (tile >> 16) as u64) << 48);
    // Linear A page 2 (byte address 0x2000) onto 0x0030_0000: two packed
    // rows of four pixels.
    let buf = 0x0030_0000u32;
    re.write64(base + TLB_LINEAR_A + 8, (1u64 << 31 | (buf >> 12) as u64) << 32);
    let px = |i: u32, j: u32| 0xbb00_0000 | i << 8 | j;
    for j in 0..2u32 {
        for i in 0..4u32 {
            ram.write((buf + 16 * j + 4 * i) as usize, &px(i, j).to_be_bytes());
        }
    }
    // Stale X corners, as the X server leaves them.
    re.write32(base + VERTEX_0, 5 << 16 | 5);
    re.write32(base + VERTEX_1, 6 << 16 | 6);
    // A window at (32, 32).
    re.write32(base + WINOFFSET_DST, 0xf020_f020);
    re.write32(base + BUFMODE_SRC, 0x1228);
    re.write32(base + BUFMODE_DST, 0x228);
    re.write32(base + DRAWMODE, draw::GL | draw::PIXEL_XFER | 0xf << 3);
    re.write32(base + LOGIC_OP, 3);
    re.write32(base + PRIMITIVE, 3 << 24);
    let v = |x: u32, y: u32| ((4096 + x) << 6, (4096 + y) << 6);
    let ((x0, y0), (x1, y1)) = (v(30, 33), v(33, 32));
    re.write32(base + TRI_V0, x0);
    re.write32(base + TRI_V0 + 4, y0);
    re.write32(base + TRI_V0 + 8, x1);
    re.write32(base + TRI_V0 + 12, y1);
    re.write32(base + XFER_STEP_X, 4);
    re.write32(base + XFER_STEP_ROW, 4);
    re.write32(base + (XFER_SRC | 0x800), 0x2000);
    let m = &*ram;
    let got = |x: u32, y: u32| u32::from_be_bytes(m.bytes((tile + y * 512 + x * 4) as usize, 4).try_into().unwrap());
    for (j, y) in [65u32, 64].into_iter().enumerate() {
        for i in 0..4u32 {
            assert_eq!(got(62 + i, y), px(i, j as u32), "linear row {j} pixel {i} goes to screen ({}, {y})", 62 + i);
        }
    }
    assert_eq!(got(5, 5), 0, "nothing at the X corners");
}

/// IRIX zeroes pages with the MTE: linear A mapped onto the pages in
/// pairs, then a clear from DST0 to DST1 with the fill colour.
#[test]
fn the_mte_clears_pages_through_linear_a_as_irix_asks() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    ram.write(0x0011_3fff, &[0x55; 0x2_0002]);
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    let addr = 0x0011_4000u32;
    let page = addr >> 12;
    for i in 0..16u32 {
        let p = page + 2 * i;
        let pair = ((1u64 << 31 | p as u64) << 32) | (1u64 << 31 | (p + 1) as u64);
        re.write64(base + TLB_LINEAR_A + 8 * ((p & 31) >> 1), pair);
    }
    re.write32(base + MTE_DST0, addr);
    re.write32(base + MTE_DST1, addr + 32 * 4096 - 1);
    re.write32(base + MTE_FG, 0);
    re.write32(base + MTE_BYTEMASK, 0xffff_ffff);
    re.write32(base + (MTE_MODE | 0x800), 0x11);
    let m = &*ram;
    assert!(m.bytes(addr as usize, ((addr + 32 * 4096) as usize) - (addr as usize)).iter().all(|&b| b == 0), "all 128 KB cleared");
    assert_eq!(m[addr as usize - 1], 0x55, "the byte before is untouched");
    assert_eq!(m[(addr + 32 * 4096) as usize], 0x55, "the byte after is untouched");
}

/// The clip-ID plane as the X server draws it: `crmDrawCID` sets the
/// covered bits of a box with MTE clears into buffer 6, the partial
/// byte columns from its tables (0x1f1f1f1f: the right five pixels of
/// a byte; 0xf8f8f8f8: the left five), map 1 at byte column 256. A
/// rectangle drawn with ClipMode 0x800 lands only on set bits of map 0;
/// 0xc00 tests map 1, here empty.
#[test]
fn the_clip_id_test_draws_where_the_mte_set_the_plane() {
    clip_id_plane(0x8000 | 0x120);
}

/// The kernel's loader stores the tile with no flag bit, so the plane must work without it.
#[test]
fn a_clip_id_entry_needs_no_flag_bit() {
    clip_id_plane(0x120);
}

fn clip_id_plane(entry: u64) {
    let ram = Arc::new(O2Memory::single(32 << 20));
    ram.write(0x0100_0000, &[0x55; 64]);
    ram.write(0x0120_0000, &[0xaa; 0x1_0000]);
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write64(base + TLB_CID, entry << 48);
    // As crmInitHW empties both maps (rows 0-3 here), then crmDrawCID.
    let mte = |fg: u32, c0: u32, c1: u32, rows: u32| {
        re.write32(base + MTE_MODE, 0x18);
        re.write32(base + MTE_BYTEMASK, 0xffff_ffff);
        re.write32(base + MTE_DST_STEP, 1);
        re.write32(base + MTE_FG, fg);
        re.write32(base + MTE_DST0, c0 << 16);
        re.write32(base + (MTE_DST1 | 0x800), c1 << 16 | (rows - 1));
    };
    mte(0, 0, 0x1ff, 4);
    mte(0x1f1f_1f1f, 0, 0, 2);
    mte(0xf8f8_f8f8, 1, 1, 2);
    assert_eq!(ram.bytes(0x0120_0000, 3), &[0x1f, 0xf8, 0]);
    assert_eq!(ram.bytes(0x0120_0000 + 256, 1), &[0], "map 1 cleared");
    assert_eq!(ram.bytes(0x0120_0000 + 4 * 512, 1), &[0xaa], "row 4 untouched");
    re.write32(base + DRAWMODE, 0x0000_0278);
    re.write32(base + LOGIC_OP, 3);
    re.write32(base + PRIMITIVE, 0x0300_0000);
    re.write32(base + BUFMODE_DST, 0x228);
    re.write32(base + CLIP_MODE, 0x800);
    re.write32(base + FG, 0x1122_3344);
    re.write32(base + VERTEX_0, 0);
    re.write32(base + (VERTEX_1 | 0x800), 15 << 16);
    let px = |x: usize| ram.bytes(0x0100_0000 + 4 * x, 4);
    for x in 0..16 {
        let want = if (3..13).contains(&x) { vec![0x11, 0x22, 0x33, 0x44] } else { vec![0x55; 4] };
        assert_eq!(px(x), want, "map 0, x {x}");
    }
    re.write32(base + CLIP_MODE, 0xc00);
    re.write32(base + FG, 0x6666_6666);
    re.write32(base + VERTEX_0, 0);
    re.write32(base + (VERTEX_1 | 0x800), 15 << 16);
    assert_eq!(px(5), vec![0x11, 0x22, 0x33, 0x44], "map 1 holds nothing");
}


/// IRIX draws menu text into the 8-bit overlay as stippled lines with
/// FG 0x00000002: every set bit is index 2, whatever its byte in the word.
#[test]
fn an_8bit_stippled_line_takes_its_colour_from_the_low_byte() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let tile = 0x0010_0000u32;
    let b = 0x1500_0000;
    // TLB C (buffer 2), entry 16: the second row of tiles, y 128-255.
    re.write64(b + TLB_A + 0x400 + 0x20, (0x8000u64 | (tile >> 16) as u64) << 48);
    re.write32(b + BUFMODE_DST, 0x800);
    re.write32(b + DRAWMODE, 0x0008_0278);
    re.write32(b + PRIMITIVE, 0x0104_0020);
    re.write32(b + FG, 2);
    re.write32(b + LOGIC_OP, 3);
    re.write32(b + STIPPLE_MODE, 0x001f_0000);
    re.write64(b + VERTEX_0, 0x0081_00b4_0089_00b4);
    re.write32(b + (STIPPLE_PATTERN | 0x800), 0xff00_0000);
    let m = &*ram;
    let row = (tile + (0xb4 - 128) * 512 + 0x81) as usize;
    assert_eq!(&m.bytes(row, (row + 9) - (row)), &[2, 2, 2, 2, 2, 2, 2, 2, 0], "eight pixels, the end one skipped");
    // The X server draws a glyph's next row from the same index: an X line
    // leaves Stipple.mode as it was (the title bars' text came out dotted).
    assert_eq!(re.reg32(b + STIPPLE_MODE), 0x001f_0000);
}


/// The level of detail as the real O2 takes it (test/gltest/lodtest.c, 64
/// steps an octave, x alone): rho in 1/512 texel, a 1/32 step up, cut to
/// sixteenths of its octave. 1.0109 texels a pixel is already 1/16, 2.0218
/// still level 1 exactly, 1.4142 is 7/16; 1 and below magnify.
#[test]
fn the_level_of_detail_follows_the_real_o2() {
    let t = Texture { w: 64, h: 64, repeat_s: true, repeat_t: true, linear: false, base: 0, bpt: 4, typ: 2, map_level: 4, max_level: 6, min_filter: 4, subtiled: true };
    // A step of `ratio` texels a pixel in s, in tex_coord units (2^-30 map).
    let lod = |ratio: f64| Re::tex_lod(&t, [((ratio / 64.0 * (1u64 << 30) as f64) as i64, 0)]);
    let real = [
        (1.0, 0), (1.0109, 1), (1.1265, 2), (1.1388, 3), (1.4142, 7), (1.6105, 10), (1.6280, 11), (1.9571, 16),
        (2.0218, 16), (2.0661, 17), (2.1810, 17), (2.2048, 18), (3.9569, 32),
        (4.1771, 32), (4.2226, 33), (5.9073, 39), (5.9716, 40),
    ];
    for (ratio, want) in real {
        assert_eq!(lod(ratio), want, "ratio {ratio}");
    }
    assert!(lod(0.5) <= 0);
}


/// An RGBA image as a binary PPM (alpha dropped), for looking at a replay.
fn write_ppm(path: &str, w: u32, h: u32, rgba: &[u8]) {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    write!(f, "P6\n{w} {h}\n255\n").unwrap();
    for px in rgba.chunks_exact(4) {
        f.write_all(&px[..3]).unwrap();
    }
}

/// Register writes through the interface buffer while the engine's thread consumes them:
/// `cargo test --release -p sgi-crime-re write_throughput -- --ignored --nocapture`.
#[test]
#[ignore]
fn write_throughput() {
    let re = Arc::new(Engine::new(Arc::new(O2Memory::single(32 << 20))).unwrap());
    re.set_threads(1, 32);
    re.start();
    let n = 20_000_000u64;
    let t = std::time::Instant::now();
    for i in 0..n {
        while !re.write(FG, i, 32) {
            std::hint::spin_loop();
        }
    }
    re.wait_idle();
    let s = t.elapsed().as_secs_f64();
    eprintln!("write_throughput: {n} writes in {s:.3} s: {:.2} M writes/s", n as f64 / s / 1e6);
    re.stop();
}

/// A frame of every primitive kind, with the pipeline states that shape kernels, drawn into
/// fresh RAM: the guest's view of the colour and depth tiles.
fn scene<const PLAIN: bool>() -> (Vec<u8>, u64) {
    let ram = Arc::new(TestHost::<PLAIN>::single(32 << 20));
    let re = TestRe::new(ram.clone());
    let base = 0x1500_0000;
    re.write64(base + TLB_A, (0x8000u64 | 0x100) << 48);
    re.write64(base + TLB_A + 8, (0x8000u64 | 0x110) << 48);
    re.write32(base + BUFMODE_DST, 0x220);
    re.write32(base + PRIMITIVE, 0x0200_0000);
    re.write32(base + BLEND_FUNC, 0x45);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    let tri = |dm: u32, x: u32, a: u32| {
        re.write32(base + DRAWMODE, dm);
        re.write64(base + TRI_V0, (gl(x) as u64) << 32 | gl(x) as u64);
        re.write64(base + TRI_V0 + 8, (gl(x + 40) as u64) << 32 | gl(x) as u64);
        re.write64(base + TRI_V0 + 16, (gl(x) as u64) << 32 | gl(x + 24) as u64);
        re.write64(base + SHADE_R, ((200u64 << 12) << 32) | (60u64 << 12));
        re.write64(base + SHADE_R + 8, ((a as u64) << 12 << 32) | (20u64 << 12));
        re.write32(base + (FG | 0x800), 0);
    };
    for (n, dm) in [0x0041_0478u32, 0x0041_0878, 0x0041_0578, 0x0041_0478 | 1 << 9, 0x0041_0470].into_iter().enumerate() {
        tri(dm, 2 + 10 * n as u32, 128);
    }
    // A smooth GL line and a flat X rectangle.
    re.write64(base + SCISSOR, 0x1000_1000);
    re.write32(base + DRAWMODE, 0x0051_0178);
    re.write32(base + PRIMITIVE, 0x0104_0000);
    re.write64(base + TRI_V0, (gl(100) as u64) << 32 | gl(101) as u64);
    re.write64(base + TRI_V0 + 8, (gl(130) as u64) << 32 | gl(101) as u64);
    let start = |c: f32| (2048.0 + c).to_bits() as u64;
    re.write64(base + SHADE_R, start(0.0) << 32 | start(255.0));
    re.write64(base + SHADE_R + 8, start(10.0) << 32 | start(255.0));
    re.write64(base + SHADE_GRAD, (16u64 << 12) << 32 | (-16i64 << 12) as u32 as u64);
    re.write32(base + (FG | 0x800), 0);
    re.write32(base + FG, 0x1122_3344);
    re.write32(base + DRAWMODE, 0x0000_0078);
    re.write32(base + PRIMITIVE, 0x0301_0000);
    re.write32(base + VERTEX_0, (140 << 16) | 4);
    re.write32(base + (VERTEX_1 | 0x800), (150 << 16) | 20);
    let mut out = ram.bytes(0x0100_0000, 128 * 512);
    out.extend(ram.bytes(0x0110_0000, 128 * 512));
    re.wait_idle();
    (out, re.drawn() - re.interp_draws())
}

/// What the guest sees does not depend on how the host stores its RAM, kernels or not.
#[test]
fn the_two_layouts_draw_the_same_frame() {
    let _g = MODE_LOCK.lock().unwrap();
    let was = super::jit::mode();
    super::jit::set_mode(super::jit::MODE_OFF);
    let (want, by_kernel) = scene::<false>();
    assert!(want.iter().any(|&b| b != 0), "the scene drew nothing");
    assert_eq!(by_kernel, 0);
    assert_eq!(scene::<true>().0, want);
    // The same again through the kernels: the built-in ones, and compiled ones with `jit`.
    super::jit::set_mode(super::jit::MODE_SYNC);
    let (a, a_kernels) = scene::<false>();
    let (b, b_kernels) = scene::<true>();
    super::jit::set_mode(was);
    assert_eq!(a, want, "word-swapped kernels draw what the interpreter draws");
    assert_eq!(b, want, "plain kernels draw what the interpreter draws");
    eprintln!("the_two_layouts_draw_the_same_frame: primitives drawn by a kernel: {a_kernels} word-swapped, {b_kernels} plain");
    // The scene's last triangle is among the built-in word-swapped kernels.
    if cfg!(any(feature = "word-swapped", feature = "jit")) {
        assert!(a_kernels > 0);
    }
    if cfg!(any(feature = "plain", feature = "jit")) {
        assert!(b_kernels > 0);
    }
}

/// Tests that change the kernel mode, which is a process-wide setting, take turns.
static MODE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Push `n` shaded triangles into `re` (started or not), as register writes.
fn push_triangles<H: RamHost>(re: &Engine<H>, n: u32) {
    let w32 = |off: u32, v: u32| while !re.write(off, v as u64, 32) {};
    let w64 = |off: u32, v: u64| while !re.write(off, v, 64) {};
    w64(TLB_A, (0x8000u64 | 0x100) << 48);
    w32(BUFMODE_DST, 0x220);
    w32(PRIMITIVE, 0x0200_0000);
    w32(BLEND_FUNC, 0x45);
    w32(DRAWMODE, 0x0041_0478);
    let gl = |c: u32| 0x4800_0000 | (c * 64);
    for i in 0..n {
        let x = 1 + i % 40;
        w64(TRI_V0, (gl(x) as u64) << 32 | gl(x) as u64);
        w64(TRI_V0 + 8, (gl(x + 30) as u64) << 32 | gl(x) as u64);
        w64(TRI_V0 + 16, (gl(x) as u64) << 32 | gl(x + 20) as u64);
        w64(SHADE_R, (((20 + 5 * i) as u64 & 0xff) << 12) << 32 | (60u64 << 12));
        w64(SHADE_R + 8, (128u64 << 12) << 32 | (20u64 << 12));
        w32(FG | 0x800, 0);
    }
}

fn frame(ram: &O2Memory) -> Vec<u8> {
    ram.bytes(0x0100_0000, 128 * 512)
}

#[test]
fn interpreter_draws_are_counted() {
    let _g = MODE_LOCK.lock().unwrap();
    let was = super::jit::mode();
    super::jit::set_mode(super::jit::MODE_OFF);
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = TestRe::new(ram);
    push_triangles(&re, 3);
    re.wait_idle();
    super::jit::set_mode(was);
    assert_eq!(re.interp_draws(), 3);
    assert_eq!(re.drawn(), 3);
}

#[test]
fn queued_writes_move_to_another_engine_and_draw_the_same() {
    let a_ram = Arc::new(O2Memory::single(32 << 20));
    let a = Arc::new(Engine::new(a_ram.clone()).unwrap());
    a.set_threads(3, 32);
    push_triangles(&a, 400);
    assert!(a.ib_len() > 400, "nothing runs before start");
    let words = a.export_state().unwrap();
    let b_ram = Arc::new(O2Memory::single(32 << 20));
    let b = Arc::new(Engine::new(b_ram.clone()).unwrap());
    b.set_threads(3, 32);
    b.import_state(&words).unwrap();
    assert_eq!(b.export_state().unwrap(), words, "what goes in comes out");
    a.start();
    b.start();
    a.wait_idle();
    b.wait_idle();
    assert_eq!(frame(&a_ram), frame(&b_ram));
    assert!(frame(&a_ram).iter().any(|&x| x != 0));
    a.stop();
    b.stop();
}

#[test]
fn a_halted_engine_resumes_where_it_stopped() {
    let want = {
        let ram = Arc::new(O2Memory::single(32 << 20));
        let re = TestRe::new(ram.clone());
        push_triangles(&re, 3000);
        re.wait_idle();
        frame(&ram)
    };
    let a_ram = Arc::new(O2Memory::single(32 << 20));
    let a = Arc::new(Engine::new(a_ram.clone()).unwrap());
    a.set_threads(3, 32);
    a.start();
    push_triangles(&a, 3000);
    a.halt();
    let left = a.ib_len();
    assert!(left > 0, "nothing was left to resume");
    let words = a.export_state().unwrap();
    // The machine's RAM goes with the state.
    let b_ram = Arc::new(O2Memory::single(32 << 20));
    b_ram.write(0x0100_0000, &frame(&a_ram));
    let b = Arc::new(Engine::new(b_ram.clone()).unwrap());
    b.set_threads(3, 32);
    b.import_state(&words).unwrap();
    b.start();
    b.wait_idle();
    eprintln!("halted with {left} writes of about 18000 queued");
    assert!(want.iter().any(|&x| x != 0), "the scene drew nothing");
    assert_eq!(frame(&b_ram), want);
    // The halted engine can start again as well.
    a.start();
    a.wait_idle();
    assert_eq!(frame(&a_ram), want);
    a.stop();
    b.stop();
}

#[test]
fn reset_puts_the_registers_back_and_empties_the_queue() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let fresh = Engine::new(ram.clone()).unwrap().export_state().unwrap();
    let re = Arc::new(Engine::new(ram).unwrap());
    push_triangles(&re, 20);
    assert_ne!(re.export_state().unwrap(), fresh);
    re.start();
    assert_eq!(re.reset(), Err(StateError::Running));
    re.halt();
    re.reset().unwrap();
    assert_eq!(re.export_state().unwrap(), fresh);
    assert!(re.is_idle());
    assert_eq!(re.import_state(&fresh[1..]), Err(StateError::Malformed));
    re.start();
    assert_eq!(re.export_state(), Err(StateError::Running));
    re.stop();
}

#[test]
fn a_read_without_waiting_says_busy_at_once() {
    let ram = Arc::new(O2Memory::single(32 << 20));
    let re = Arc::new(Engine::new(ram).unwrap());
    // Queued, engine not running: busy, and the buffer's level shows.
    assert!(re.write(FG, 0x1234_5678, 32));
    assert_eq!(re.read_reg_nowait(FG), None, "a register read waits for the engine");
    assert_eq!(re.read_reg_nowait(STATUS), Some(1 << 18), "the status shows one entry queued");
    re.start();
    assert!(re.wait_idle_for(std::time::Duration::from_secs(5)));
    assert_eq!(re.read_reg_nowait(STATUS), Some(RE_STATUS_IDLE));
    assert_eq!(re.read_reg_nowait(FG), Some(0x1234_5678));
    re.stop();
}

/// How long the engine takes per pixel, to bound `stop` and `halt`:
/// `cargo test --release -p sgi-crime-re drain_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn drain_cost() {
    let _g = MODE_LOCK.lock().unwrap();
    let was = super::jit::mode();
    for (name, mode, dm, threads) in [
        ("interpreter, 1 thread", super::jit::MODE_OFF, 0x0041_0478u32, 1),
        ("interpreter, 3 threads", super::jit::MODE_OFF, 0x0041_0478, 3),
        ("kernel, 1 thread", super::jit::MODE_SYNC, 0x0041_0470, 1),
        ("kernel, 3 threads", super::jit::MODE_SYNC, 0x0041_0470, 3),
    ] {
        super::jit::set_mode(mode);
        let ram = Arc::new(O2Memory::single(32 << 20));
        let re = Arc::new(Engine::new(ram).unwrap());
        re.set_threads(threads, 32);
        re.start();
        let w32 = |off: u32, v: u32| while !re.write(off, v as u64, 32) {};
        let w64 = |off: u32, v: u64| while !re.write(off, v, 64) {};
        w64(TLB_A, (0x8000u64 | 0x100) << 48);
        w32(BUFMODE_DST, 0x220);
        w32(PRIMITIVE, 0x0200_0000);
        w32(BLEND_FUNC, 0x45);
        w32(DRAWMODE, dm);
        let gl = |c: u32| 0x4800_0000 | (c * 64);
        let n = 2000u32;
        let t = std::time::Instant::now();
        for _ in 0..n {
            w64(TRI_V0, (gl(0) as u64) << 32 | gl(0) as u64);
            w64(TRI_V0 + 8, (gl(120) as u64) << 32 | gl(0) as u64);
            w64(TRI_V0 + 16, (gl(0) as u64) << 32 | gl(120) as u64);
            w64(SHADE_R, (200u64 << 12) << 32 | (60u64 << 12));
            w64(SHADE_R + 8, (128u64 << 12) << 32 | (20u64 << 12));
            w32(FG | 0x800, 0);
        }
        re.wait_idle();
        let s = t.elapsed().as_secs_f64();
        let px = n as f64 * 7260.0;
        eprintln!("{name}: {n} triangles of 7260 px in {s:.3} s: {:.1} Mpx/s, {} by the interpreter", px / s / 1e6, re.interp_draws());
        re.stop();
    }
    super::jit::set_mode(was);
}
