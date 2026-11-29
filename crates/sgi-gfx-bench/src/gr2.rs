//! GR2 (Express) on an X desktop redraw: root, windows, terminal text, an icon strip and a scroll copy,
//! as the X server's 2D commands send them, then the frame composed. CPU only: GR2 has no GPU path, so
//! the bench takes no `Path` and reports one `cpu` row.
//!
//! Built from the command forms in the crate's own tests (`tests/support`, `hq2_tests.rs`), not from a
//! recording: the glyph and image words are a fixed pattern, the geometry is a plausible 1280 x 1024 desktop.

#[path = "../../sgi-gr2/tests/support/mod.rs"]
mod support;

use sgi_engine::shell::drain_stalls;
use sgi_engine::{BoardEngine, Idle};
use sgi_gr2::dev::gr2::{hq2, Gr2Variant};
use support::Rig;

use std::time::{Duration, Instant};

use crate::harness::{measure, show, Budget, Row};

impl Rig {
    /// The support `idle` allows 10_000 rounds; a whole desktop redraw gets ten times that.
    fn settle(&mut self) {
        assert_eq!(drain_stalls(&mut self.e, &mut self.now, 1_000_000, 100_000), Idle::Yes);
    }

    fn boxes(&mut self, colour: u32, list: &[[u32; 4]]) {
        self.cmd(hq2::X2D_FG_ALU, 0);
        for v in [colour, 3, 1] {
            self.data(v);
        }
        for b in list {
            self.cmd(hq2::X2D_FILL_BOXES, 0);
            for v in *b {
                self.data(v);
            }
        }
        self.cmd(hq2::X2D_PRIM_TERMINATOR, 0);
    }

    /// One 16 x 15 terminal glyph at (x, y), the word pattern of an xterm trace.
    fn glyph(&mut self, x: u32, y: u32, seed: u32) {
        self.cmd(hq2::X2D_GLYPH_NARROW, x);
        for v in [y, 0x10, 0xf] {
            self.data(v);
        }
        for v in glyph_words(seed) {
            self.data(v);
        }
    }
}

/// The eight bitmap words of a glyph: a hash of `seed`, each masked with 0x7e7e_7e7e.
fn glyph_words(seed: u32) -> [u32; 8] {
    std::array::from_fn(|k| seed.wrapping_mul(0x9e37_79b1).rotate_left(k as u32 * 5) & 0x7e7e_7e7e)
}

/// The root, then a border, title bar and body for each of six windows.
fn desktop_boxes() -> Vec<[u32; 4]> {
    let mut list = vec![[0, 0, 1280, 1024]];
    for w in 0..6u32 {
        let (x, y) = (40 + (w % 3) * 410, 40 + (w / 3) * 490);
        list.push([x, y, x + 400, y + 470]);
        list.push([x + 2, y + 2, x + 398, y + 22]);
        list.push([x + 2, y + 24, x + 398, y + 468]);
    }
    list
}

/// The colour index of box `i` of `desktop_boxes`.
fn box_colour(i: usize) -> u32 {
    match i {
        0 => 0x10,
        _ => [0x30 + ((i as u32 - 1) / 3), 0x60, 0xc0][(i - 1) % 3],
    }
}

/// A whole desktop redraw: what Xsgi sends when a window manager repaints the screen.
fn desktop(r: &mut Rig, frame: u32) {
    r.cmd(hq2::X2D_SESSION_START, 0);
    r.cmd(hq2::X2D_PLANE_SELECT, 0x1009);
    r.cmd(hq2::X2D_AUX_PLANE_MASK, 0);
    for (i, b) in desktop_boxes().iter().enumerate() {
        r.boxes(box_colour(i), &[*b]);
    }
    // Two terminals of 24 lines of 24 glyphs, then the title strings.
    r.cmd(hq2::X2D_FG_ALU, 7);
    for v in [0xff, 3, 0] {
        r.data(v);
    }
    r.cmd(hq2::X2D_BIT_ONE_COLOR, 7);
    r.cmd(hq2::X2D_BIT_ZERO_COLOR, 0xc0);
    for t in 0..2u32 {
        for line in 0..24u32 {
            for col in 0..24u32 {
                r.glyph(48 + t * 410 + col * 16, 70 + line * 17, frame ^ (t << 16 | line << 8 | col));
            }
        }
    }
    r.cmd(hq2::X2D_PRIM_TERMINATOR, 0);
    // An icon strip put as 32 x 32 images, and the terminal's scroll as a screen copy.
    r.cmd(hq2::X2D_FG_ALU, 0);
    for v in [0xff, 3, 0] {
        r.data(v);
    }
    for icon in 0..16u32 {
        r.cmd(hq2::X2D_PUT_IMAGE, 100 + icon * 40);
        for v in [900, 32, 32, 8, 8, 0] {
            r.data(v);
        }
        for k in 0..(32 * 8) {
            r.data((icon + k) * 0x0101_0101);
        }
    }
    r.cmd(hq2::X2D_PRIM_TERMINATOR, 0);
    for _ in 0..2 {
        r.cmd(hq2::X2D_SCREEN_COPY, 0);
        for v in [0, 48, 87, 384, 408, 48, 70] {
            r.data(v);
        }
    }
    r.cmd(hq2::X2D_PRIM_TERMINATOR, 0);
}

/// One frame: the redraw settled, then composed; the time the drawing took.
fn frame(r: &mut Rig, n: &mut u32, px: &mut Vec<u32>) -> Duration {
    let t = Instant::now();
    desktop(r, *n);
    *n += 1;
    r.settle();
    let drew = t.elapsed();
    show(&mut r.e, None, px);
    drew
}

pub fn run(b: Budget) -> Vec<Row> {
    let mut r = Rig::new(Gr2Variant::Xz);
    r.program_display();
    let (mut n, mut px) = (0u32, Vec::new());
    frame(&mut r, &mut n, &mut px);
    println!("gr2: composed picture of {} pixels", px.len());
    assert_eq!(px.len(), 1280 * 1024, "the desktop is drawn for a 1280 x 1024 picture");
    let colours: std::collections::HashSet<u32> = px.iter().copied().collect();
    assert!(colours.len() > 6, "the desktop drew {} colours", colours.len());
    let row = measure("gr2", "x desktop redraw 1280x1024", "cpu", b, || frame(&mut r, &mut n, &mut px));
    assert!(r.e.fault().is_none(), "gr2 faulted: {:?}", r.e.fault());
    vec![row]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_words_are_masked_and_deterministic() {
        let w = glyph_words(0x1234_5678);
        assert_eq!(w, glyph_words(0x1234_5678));
        assert_ne!(w, glyph_words(0x1234_5679));
        assert!(w.iter().all(|v| v & !0x7e7e_7e7e == 0));
    }

    #[test]
    fn desktop_is_nineteen_boxes_inside_the_screen() {
        let list = desktop_boxes();
        assert_eq!(list.len(), 19);
        for b in &list {
            assert!(b[0] < b[2] && b[1] < b[3] && b[2] <= 1280 && b[3] <= 1024, "{b:?}");
        }
        assert_eq!((0..19).map(box_colour).filter(|c| *c == 0x60).count(), 6);
    }
}
