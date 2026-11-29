//! MGRAS (IMPACT): player rows draw a 720x486 picture by host DMA as Smoke and Flame do (application frames); replay
//! rows pass once over a recorded command stream (command-rate probes).

#![allow(unexpected_cfgs)]

#[path = "../../sgi-mgras/tests/support/mod.rs"]
mod support;

use sgi_engine::{BoardEngine, Event, HostMem, MemFault, Swap};
use sgi_mgras::dev::mgras::engine::{MgrasEngine, Mode};
use sgi_mgras::dev::mgras::hq3::host;
use support::*;

use std::time::Instant;

use crate::harness::{measure, show, Budget, Path, Row};

/// The Octane MXI's board, the Discreet target.
const BOARD: &str = "sgi-mgras-ssi";
/// The page table and the picture in host memory, and the picture's noise seed.
const TABLE: u32 = 0x1000;
const PICTURE: u64 = 0x10000;
const SEED: u32 = 0x1234_5678;
/// Smoke's strips of a 720 pixel row: (first column, width).
const STRIPS: [(u32, u32); 6] = [(0, 128), (128, 128), (256, 128), (384, 128), (512, 128), (640, 80)];
const SMOKE_ROWS: u32 = 486;
/// The widest strip's bytes, which the one memory image covers.
const SMOKE_MEM: usize = 128 * 4 * SMOKE_ROWS as usize;

/// (recording, row label)
const WORKLOADS: &[(&str, &str)] = &[
    ("gl-swap-tmesh-sphere", "replay gl sphere swap"),
    ("gl-deep-swap-clock-ssi", "replay gl clock swap (ssi)"),
    ("gl-pixels-rectwrite", "replay gl rect write"),
    ("root-icon", "replay x root and icon"),
    ("char-modes", "replay x text"),
];

fn replay(name: &str) -> Replay {
    parse(REPLAYS.iter().find(|r| r.0 == name).unwrap_or_else(|| panic!("no recording {name}")).1)
}

fn f(v: f32) -> u32 {
    v.to_bits()
}

/// A GE pixel state address as an Octane's guest writes it: the board is 0x8C words above the layout the engine's
/// state is kept in, from ERAM's start.
fn octane(addr: u32) -> u32 {
    if addr >= 0xC00 { addr + 0x8C } else { addr }
}

/// Engine writes (offset, 32-bit value), in the order a guest makes them.
#[derive(Default)]
struct Words(Vec<(u32, u32)>);

impl Words {
    fn rss(&mut self, reg: u32, val: u32) {
        self.0.push((host::RASTER + 4 * reg, val));
    }

    fn fifo(&mut self, val: u32) {
        self.0.push((host::CFIFO, val));
    }

    fn token(&mut self, token: u32, data: &[u32]) {
        self.fifo(token << 8 | 4 * data.len() as u32);
        data.iter().for_each(|&d| self.fifo(d));
    }

    fn dma(&mut self, reg: u32, val: u32) {
        self.fifo((0x800 | reg) << 8 | 4);
        self.fifo(val);
    }

    /// A GE state block: [?, ?, bytes, address, 0, 0, count, values, count, values].
    fn ge_state(&mut self, token: u32, addr: u32, vals: &[u32]) {
        let n = vals.len() as u32;
        let mut d = vec![1, 2, 4 * n, octane(addr), 0, 0, n];
        d.extend_from_slice(vals);
        d.push(n);
        d.extend_from_slice(vals);
        self.token(token, &d);
    }

    /// The X server's raster setup: origin at the top row, Y flipped, colour index drawing.
    fn x_server(&mut self) {
        self.rss(0x112, 0xCAC);
        self.rss(0x115, 1023 << 16);
        self.rss(0x16E, 0x31E);
        self.rss(0x16D, 0x240);
        self.rss(0x163, 0xFFF);
        self.rss(0x161, 0x0C00_4504);
    }

    /// The context switch to a GL window `w` x `h` at (`x`, `y`): the request, the 63 image words, the flag cleared.
    fn switch_to_gl_context(&mut self, id: u32, (x, y, w, h): (u32, u32, u32, u32)) {
        let mut img = [0u32; host::CONTEXT_SWITCH_WORDS as usize];
        img[0] = id;
        img[2] = x | y << 16;
        img[3] = 0x11;
        img[11] = x << 16 | (x + w - 1);
        img[12] = y << 16 | (y + h - 1);
        img[13] = 0x240;
        (img[16], img[17]) = (1, 1);
        self.0.push((host::CONTEXT_SWITCH, 0x4FC));
        img.iter().for_each(|&word| self.fifo(word));
        self.0.push((host::CLEAR_FLAGS, host::FLAG_CP0));
    }

    /// A GL window with the transfer mode and the GE pixel pipeline libGLcore programs for host bytes: int to float by
    /// `scale`, then (`expand`: the EXPAND mode, alpha filled with 1) RGBA, colour matrix pass-through, clamp to `clamp`.
    fn draw_pixels_setup(&mut self, win: (u32, u32, u32, u32), xfrmode: u32, elem: u32, (scale, clamp): (f32, f32), expand: Option<u32>) {
        let (_, _, w, h) = win;
        self.x_server();
        self.switch_to_gl_context(0xC, win);
        self.token(0x33, &[0, 0, w, h]);
        self.token(0x2A, &[0x1701]);
        self.token(0x2C, &[]);
        self.token(0x35, &[f(0.0), f(w as f32), f(0.0), f(h as f32), f(-1.0), f(1.0)]);
        self.token(0x2A, &[0x1700]);
        self.token(0x2C, &[]);
        self.token(0x15, &[]);
        self.token(0x7F, &[1, 2]);
        self.fifo(0x8000_0008);
        self.fifo(0x159);
        self.fifo(xfrmode);
        match expand {
            None => self.ge_state(0x80, 0x13B, &[0x1F44, 0, 0x3E65, octane(0xD05), 0x156A, 0x1B4, 0x352D, octane(0xD67)]),
            Some(mode) => {
                self.ge_state(0x80, 0x13B, &[0x1F44, 0, 0x1655, octane(0xD05), 0x3E65, 0x1D6, 0x156A, 0x1B4, 0x352D, octane(0xD67)]);
                self.ge_state(0x80, 0x1D6, &[0x50C, 0, 0x50C, 2, 4, mode, 0, f(1.0), f(1.0), f(1.0)]);
            }
        }
        self.ge_state(0xCD, 0xD05, &[0x34, 0x4064, 0x50C, 2, 4, f(scale)]);
        self.ge_state(0x80, 0x1B4, &[6, 4, 0, 0x50C, 0x50C]);
        let mut clamps = vec![0x50C, 0x1A000, 0x50C, 2, 4];
        clamps.extend([f(clamp); 12]);
        self.ge_state(0xCD, 0xD67, &clamps);
        self.ge_state(0xCD, 0xDB7, &[0, 0, 0, 0, elem, 0]);
    }

    /// The host DMA armed for `h` lines of `line` bytes, one after another from the start of the memory.
    fn arm(&mut self, line: u32, h: u32) {
        for (reg, val) in [(0x06, 0), (0x05, 0), (0x04, line), (0x07, h), (0x08, line)] {
            self.dma(reg, val);
        }
    }
}

/// A picture to draw: its host memory size and the writes that set up and draw it.
struct Scene {
    label: &'static str,
    mem_len: usize,
    setup: Vec<(u32, u32)>,
    frame: Vec<(u32, u32)>,
}

/// Smoke 5.0 on an Octane (a Discreet debug log): mode 0xC00080, bytes through EXPAND mode 6, scissor on, no zoom, six
/// strips of rows by host DMA.
fn smoke() -> Scene {
    let mut s = Words::default();
    s.draw_pixels_setup((0, 0, 1280, 1024), 0xC0_0080, 1, (1.0 / 255.0, 255.0), Some(6));
    s.token(0x39, &[280, 719, 430, 485]);
    s.token(0x6E, &[1]);
    s.dma(0x21, TABLE);
    let mut fr = Words::default();
    for (x0, w) in STRIPS {
        fr.arm(w * 4, SMOKE_ROWS);
        fr.token(0x38, &[f(280.375), f(430.375), f(0.0)]);
        fr.ge_state(0xCD, 0xDA8, &[x0, 0, x0 + w - 1, SMOKE_ROWS - 1, SMOKE_ROWS << 16 | w, 1]);
        fr.token(0x9D, &[0, 0, 0, 0x49D0]);
        fr.dma(0x0B, 1);
    }
    Scene { label: "smoke player 720x486 rgba8", mem_len: SMOKE_MEM, setup: s.0, frame: fr.0 }
}

/// One glDrawPixels of a `w` x `h` RGBA8 picture, byte order RGB, as one host DMA.
fn drawpixels(w: u32, h: u32) -> Scene {
    let line = padded_row(w, 4);
    let mut s = Words::default();
    s.draw_pixels_setup((0, 0, w, h), 0xC0_0080, 1, (1.0 / 255.0, 255.0), None);
    s.dma(0x21, TABLE);
    s.arm(line as u32, h);
    let mut fr = Words::default();
    fr.token(0x38, &[f(0.0), f(0.0), f(0.0)]);
    fr.ge_state(0xCD, 0xDA8, &[0, 0, 0, 0, h << 16 | w, 1]);
    fr.token(0x9D, &[0, 0, 0, 0x49D0]);
    fr.dma(0x0B, 1);
    Scene { label: "drawpixels 720x486 rgba8", mem_len: line * h as usize, setup: s.0, frame: fr.0 }
}

/// A row of `w` pixels of `bpp` bytes, padded to whole words as host memory holds it.
fn padded_row(w: u32, bpp: u32) -> usize {
    (w * bpp).div_ceil(4) as usize * 4
}

/// The page table: entry p is the big-endian page number 0x10 + p, which maps the picture at 0x10000.
fn page_table(len: usize) -> Vec<u8> {
    (0..len.div_ceil(0x1000) as u32).flat_map(|p| (0x10 + p).to_be_bytes()).collect()
}

/// `len` bytes of pseudo-random picture.
fn noise(len: usize, mut seed: u32) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect()
}

/// A store to the display bus as a 32-bit engine write: `width` bytes of `data` to select `crs` of device `dev`.
fn bus(dev: u32, crs: u32, width: u32, data: u32) -> (u32, u32) {
    (0x60000 + dev * 0x400 + (crs << 7) + ((width & 3) << 3), data << (8 * (4 - width)))
}

/// What a guest leaves on the display bus for a picture: every window ID shows the 24-bit RGB planes of page 0x240. The
/// size is the PROM's 1280x1024 until the VC3 is loaded, which these rows never do.
fn display_writes() -> Vec<(u32, u32)> {
    // XMAP (device 7): each window ID's main mode (index = the ID), then the scan-out pointer.
    let modes = (0..32).flat_map(|did| [bus(7, 1, 1, did), bus(7, 4, 4, 4)]);
    modes.chain([bus(7, 1, 1, 0), bus(7, 6, 4, 0x240)]).collect()
}

/// The composed frame holds a picture: more than one value.
fn has_picture(px: &[u32]) -> bool {
    px.first().is_some_and(|&p| px.iter().any(|&q| q != p))
}

fn play_words<E: BoardEngine>(e: &mut E, words: &[(u32, u32)]) {
    for &(off, val) in words {
        put(e, off, 32, val as u64);
    }
}

/// Compose the frame and keep the engine's bus faults; the event queue is drained each frame so it does not grow.
fn settle<E: BoardEngine>(e: &mut E, path: &Path, px: &mut Vec<u32>, ev: &mut Vec<Event>, faults: &mut Vec<(u64, bool)>) {
    show(e, path.gpu.as_ref(), px);
    e.drain_events(ev, usize::MAX);
    faults.extend(ev.drain(..).filter_map(|x| if let Event::BusFault { addr, write } = x { Some((addr, write)) } else { None }));
}

/// Time `draw` as one frame on `p`, composed. A bus or engine fault afterwards, like any GPU error, is a failure.
fn row(p: &mut Player, what: &str, path: &Path, b: Budget, mut draw: impl FnMut(&mut Player)) -> Row {
    let (mut ev, mut px) = (Vec::new(), Vec::new());
    let r = measure("mgras", what, &path.label, b, || {
        let t = Instant::now();
        draw(p);
        drive(&mut p.e);
        let drew = t.elapsed();
        p.fresh.clear();
        settle(&mut p.e, path, &mut px, &mut ev, &mut p.bus_faults);
        drew
    });
    p.finish();
    assert!(p.bus_faults.is_empty() && p.e.fault().is_none(), "{what} on {}: the engine faulted", path.label);
    r
}

/// Host memory as one block, so a frame's DMA reads cost the engine's work and not a byte map's.
struct Flat(Vec<u8>);

impl HostMem for Flat {
    fn ram_read(&self, addr: u64, out: &mut [u8], _: Swap) -> Result<(), MemFault> {
        let from = usize::try_from(addr).map_err(|_| MemFault)?;
        out.copy_from_slice(from.checked_add(out.len()).and_then(|end| self.0.get(from..end)).ok_or(MemFault)?);
        Ok(())
    }

    fn ram_write(&self, _: u64, _: &[u8], _: Swap) -> Result<(), MemFault> {
        Err(MemFault)
    }
}

/// The host memory a scene reads: the page table, then the noise picture it maps.
fn host_image(len: usize) -> Flat {
    let mut m = vec![0u8; PICTURE as usize + len];
    m[TABLE as usize..][..4 * len.div_ceil(0x1000)].copy_from_slice(&page_table(len));
    m[PICTURE as usize..].copy_from_slice(&noise(len, SEED));
    Flat(m)
}

fn player(scene: &Scene, path: &Path, b: Budget) -> Row {
    let cfg = config(BOARD, Mode::Inline, None);
    let mut e = MgrasEngine::new(cfg, host_image(scene.mem_len), path.gpu.as_ref(), None).expect("engine");
    for words in [display_writes(), scene.setup.clone(), scene.frame.clone()] {
        play_words(&mut e, &words);
    }
    drive(&mut e);
    let mut px = Vec::new();
    let size = show(&mut e, path.gpu.as_ref(), &mut px);
    assert_eq!(size, (1280, 1024), "{} on {}: the compose is not 1280x1024", scene.label, path.label);
    // A lent compose leaves no pixels in `px`: read them back the CPU way to see the picture landed.
    if path.gpu.is_some() {
        e.scanout(0, &mut px).expect("scanout");
    }
    assert!(has_picture(&px), "{} on {}: the picture did not land", scene.label, path.label);
    let (mut ev, mut faults) = (Vec::new(), Vec::new());
    let r = measure("mgras", scene.label, &path.label, b, || {
        let t = Instant::now();
        play_words(&mut e, &scene.frame);
        drive(&mut e);
        let drew = t.elapsed();
        settle(&mut e, path, &mut px, &mut ev, &mut faults);
        drew
    });
    drive(&mut e);
    assert!(faults.is_empty() && e.fault().is_none(), "{} on {}: the engine faulted", scene.label, path.label);
    r
}

pub fn run(b: Budget, paths: &[Path]) -> Vec<Row> {
    let mut rows = Vec::new();
    for scene in [smoke(), drawpixels(720, 486)] {
        for path in paths {
            rows.push(player(&scene, path, b));
        }
    }
    for &(rec, what) in WORKLOADS {
        let rep = replay(rec);
        for path in paths {
            let mut p = Player::on(config(&rep.head, Mode::Inline, None), Drive::Lazy, path.gpu.as_ref());
            rows.push(row(&mut p, what, path, b, |p| rep.cmds.iter().for_each(|c| p.apply(c))));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words written to the command FIFO, in order.
    fn fifo_words(w: &[(u32, u32)]) -> Vec<u32> {
        w.iter().filter(|x| x.0 == host::CFIFO).map(|x| x.1).collect()
    }

    #[test]
    fn smoke_setup_starts_with_the_raster_setup_and_the_context_image() {
        let s = smoke();
        assert_eq!(s.setup.len(), 267);
        assert_eq!(s.setup[0], (host::RASTER + 4 * 0x112, 0xCAC));
        assert_eq!(s.setup[6], (host::CONTEXT_SWITCH, 0x4FC));
        let words = fifo_words(&s.setup);
        assert_eq!(words[0], 0xC, "the image's slot");
        assert_eq!(words[63], 0x33 << 8 | 16, "the window token follows the 63 image words");
        assert_eq!(*s.setup.last().unwrap(), (host::CFIFO, TABLE));
    }

    #[test]
    fn smoke_frame_is_six_strips_each_armed_and_started() {
        let s = smoke();
        let words = fifo_words(&s.frame);
        assert_eq!(s.frame.len(), 252);
        assert_eq!(s.frame.len(), words.len());
        assert_eq!(words[..2], [0x80604, 0], "the first strip's DMA start address");
        assert_eq!(words.iter().filter(|&&w| w == 0x80B04).count(), 6, "one DMA go a strip");
        assert_eq!(words[5 * 42 + 5], 80 * 4, "the last strip's line bytes");
        assert_eq!(s.mem_len, 128 * 4 * 486);
    }

    #[test]
    fn drawpixels_arms_in_setup_and_draws_with_one_dma() {
        let s = drawpixels(720, 486);
        assert_eq!(s.setup.len(), 237);
        let setup = fifo_words(&s.setup);
        assert_eq!(setup[63], 0x33 << 8 | 16);
        assert_eq!(setup[setup.len() - 6..][..2], [0x80404, 720 * 4], "the line bytes");
        let frame = fifo_words(&s.frame);
        assert_eq!(frame.len(), 32);
        assert_eq!(frame[0], 0x38 << 8 | 12, "the raster position token");
        assert_eq!(*frame.last().unwrap(), 1);
        assert_eq!(s.mem_len, 720 * 4 * 486);
    }

    #[test]
    fn host_memory_has_a_big_endian_page_table_and_seeded_noise() {
        let t = page_table(0x2001);
        assert_eq!(t.len(), 12, "three pages");
        assert_eq!(t[4..8], 0x11u32.to_be_bytes());
        let n = noise(8, SEED);
        assert_eq!(n[0], (SEED.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) >> 24) as u8);
        assert_eq!(n, noise(8, SEED));
        assert_eq!((padded_row(720, 3), padded_row(721, 3), padded_row(5, 1)), (2160, 2164, 8));
    }

    #[test]
    fn flat_memory_reads_its_image_and_refuses_the_rest() {
        let m = host_image(0x2000);
        let mut b = [0u8; 4];
        assert!(m.ram_read(TABLE as u64 + 4, &mut b, Swap::None).is_ok());
        assert_eq!(b, 0x11u32.to_be_bytes());
        assert!(m.ram_read(PICTURE + 0x2000 - 4, &mut b, Swap::None).is_ok());
        assert!(m.ram_read(PICTURE + 0x2000 - 3, &mut b, Swap::None).is_err());
        assert!(m.ram_write(0, &b, Swap::None).is_err());
    }

    #[test]
    fn an_octane_guest_addresses_the_pixel_state_eight_c_words_up_from_eram() {
        assert_eq!((octane(0x1B4), octane(0xBFF), octane(0xC00), octane(0xDA8)), (0x1B4, 0xBFF, 0xC8C, 0xE34));
    }

    #[test]
    fn the_display_writes_set_rgb_for_every_window_id() {
        assert_eq!(bus(7, 1, 1, 0).0, 0x61C88, "the XMAP index, as display_bus.rs names it");
        assert_eq!(bus(3, 2, 4, 0x123456), (0x60000 + 3 * 0x400 + 0x100, 0x123456));
        assert_eq!(bus(3, 0, 1, 0x23).1, 0x23 << 24);
        let w = display_writes();
        assert_eq!(w.len(), 32 * 2 + 2);
        assert_eq!(w[..4], [(0x61C88, 0), (0x61E00, 4), (0x61C88, 1 << 24), (0x61E00, 4)]);
        assert_eq!(w[64..], [(0x61C88, 0), (0x61F00, 0x240)]);
    }

    #[test]
    fn a_picture_needs_two_values() {
        assert!(!has_picture(&[]));
        assert!(!has_picture(&[7, 7, 7]));
        assert!(has_picture(&[7, 7, 8]));
    }
}
