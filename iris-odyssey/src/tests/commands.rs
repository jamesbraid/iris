//! Command words that set raster state, against what they draw.

use crate::board::Board;
use crate::consts::{gl_cmd, mode, reg, write, ODSY_USER_CMD_FIFO};
use crate::tests::{board, cmd, pixel, screen_stencil, select};

fn probe_window(s: &mut Board) {
    for w in [0x10841, 0x100, 0x100, 0x1204b] {
        cmd(s, w);
    }
    for q in [
        0x0010_0100_0017_f17f,
        0x1001_0000_0000,
        0x1001_0000_0000,
        0x1001_0000_0000,
    ] {
        s.mmio_write(crate::consts::cmd::FIFO, q, 8);
    }
    user_words(
        s,
        &[
            0x3400_8000,
            0x9080_bdc8,
            0x4280_0000,
            0,
            0,
            0x4280_0000,
            0,
            0xc280_0000,
            0,
            0x427f_fc00,
            0,
            0,
            0x4f7f_ffc0,
            0x4f7f_ffc0,
            0,
            0,
            0,
            0x3f80_0000,
            0x3400_8010,
            0x9080_91df,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x3f80_0000,
        ],
    );
}

const MODE_FLAT: u32 = 0x0200_3200;

const ONE: u32 = 0x3f80_0000;

const YELLOW: u32 = 0xffff_00ff;

fn user(s: &mut Board, word: u32) {
    s.mmio_write(ODSY_USER_CMD_FIFO, word as u64, 4);
}

fn user_words(s: &mut Board, words: &[u32]) {
    for &w in words {
        user(s, w);
    }
}

fn set_reg(s: &mut Board, r: u32, operands: &[u32]) {
    user(s, select(r));
    user_words(s, operands);
}

/// A colour and depth clear of the window: the library's rectangle.
fn clear(s: &mut Board, rgb: [u32; 3], z: u32) {
    set_reg(
        s,
        reg::GL_BEGIN,
        &[
            gl_cmd::QUADS,
            gl_cmd::RECT,
            rgb[0],
            rgb[1],
            rgb[2],
            ONE,
            0,
            0,
            z,
            0x4300_0000,
            0x4300_0000,
            z,
        ],
    );
    user(s, select(reg::GL_END));
}

fn draw(s: &mut Board, prim: u32, rgb: [u32; 3], vertices: &[[u32; 3]]) {
    user_words(s, &[gl_cmd::COLOR_3F, rgb[0], rgb[1], rgb[2]]);
    set_reg(s, reg::GL_BEGIN, &[prim]);
    for v in vertices {
        user_words(s, &[gl_cmd::VERTEX_3F, v[0], v[1], v[2]]);
    }
    user(s, select(reg::GL_END));
}

fn count(s: &Board, colour: u32, (x0, x1): (i32, i32), (y0, y1): (i32, i32)) -> usize {
    (y0..=y1)
        .flat_map(|y| (x0..=x1).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(s, 0, x, y) == colour)
        .count()
}

const HORIZONTAL: [[u32; 3]; 2] = [[0xbf00_0000, 0, 0xbf00_0000], [0x3f00_0000, 0, 0xbf00_0000]];

const CENTRE: [[u32; 3]; 1] = [[0, 0, 0xbf00_0000]];

/// Line width and point size are fixed point, 128 to the pixel.
#[test]
fn line_width_and_point_size_are_whole_pixels_in_the_registers_fixed_point() {
    let (mut s, _) = board("v12");
    probe_window(&mut s);
    set_reg(&mut s, reg::PATTERN_MODE, &[MODE_FLAT]);

    clear(&mut s, [0, 0, 0], 0);
    draw(&mut s, gl_cmd::LINES, [ONE, ONE, 0], &HORIZONTAL);
    assert_eq!(
        count(&s, YELLOW, (320, 320), (314, 326)),
        1,
        "a default line is one row"
    );
    clear(&mut s, [0, 0, 0], 0);
    draw(&mut s, gl_cmd::POINTS, [ONE, ONE, 0], &CENTRE);
    assert_eq!(
        count(&s, YELLOW, (316, 323), (316, 323)),
        1,
        "a default point is one pixel"
    );

    set_reg(&mut s, reg::LINE_POINT_SIZE, &[0x180, 0x80]);
    clear(&mut s, [0, 0, 0], 0);
    draw(&mut s, gl_cmd::LINES, [ONE, ONE, 0], &HORIZONTAL);
    assert_eq!(
        count(&s, YELLOW, (320, 320), (314, 326)),
        3,
        "width 3.0 is three rows"
    );

    set_reg(&mut s, reg::LINE_POINT_SIZE, &[0x80, 0x200]);
    clear(&mut s, [0, 0, 0], 0);
    draw(&mut s, gl_cmd::POINTS, [ONE, ONE, 0], &CENTRE);
    assert_eq!(
        count(&s, YELLOW, (316, 323), (316, 323)),
        16,
        "size 4.0 is a 4 x 4 square"
    );
}

/// Block 0x01f: function in bits 27:25, operations in 24:16, mask in 15:8 and
/// reference in 7:0, as inferred from the library.
#[test]
fn a_drawn_point_stores_the_reference_of_the_stencil_word() {
    let (mut s, _) = board("v12");
    probe_window(&mut s);
    clear(&mut s, [0, 0, 0], 0);
    set_reg(&mut s, reg::PATTERN_MODE, &[MODE_FLAT | mode::STENCIL_TEST]);
    set_reg(&mut s, reg::WRITE_MASK, &[write::MASK_RESET | write::STENCIL_MASK << write::STENCIL_SHIFT]);
    // ALWAYS, KEEP, KEEP, REPLACE on pass, mask 0xff, reference 0x5a.
    set_reg(&mut s, reg::STENCIL_FUNC, &[0x0e02_ff5a]);
    draw(&mut s, gl_cmd::POINTS, [ONE, ONE, 0], &CENTRE);

    let drawn: Vec<u32> = (316..=323)
        .flat_map(|y| (316..=323).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&s, 0, x, y) == YELLOW)
        .map(|(x, y)| screen_stencil(&s, x, y))
        .collect();
    assert_eq!(drawn, [0x5a]);
}
