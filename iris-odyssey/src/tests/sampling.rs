//! The command stream's sampler state: the post-filter scale and bias and the
//! linear texture planes the library loads.

use crate::board::Board;
use crate::consts::{cmd as cmdw, gl_cmd, image, reg, ODSY_USER_CMD_FIFO};
use crate::field::level_surface;
use crate::frame::pbj;
use crate::tests::{board_with_ram, select};
use crate::view::{DestViews, Rows, View, MAX_DIM};

const ONE: u32 = 0x3f80_0000;

const RGBA8_LEVEL: u32 = 0x4110_0000;

const UPLOAD_MODE: u32 = 0x0800_24d0;

const IDENTITY: [u32; 16] = [ONE, 0, 0, 0, 0, ONE, 0, 0, 0, 0, ONE, 0, 0, 0, 0, ONE];

fn board() -> Box<Board> {
    board_with_ram().0
}

fn f(v: f32) -> u32 {
    v.to_bits()
}

fn push(s: &mut Board, words: &[u32]) {
    for &word in words {
        s.mmio_write(ODSY_USER_CMD_FIFO, word as u64, 4);
    }
}

fn set(s: &mut Board, r: u32, v: u32) {
    push(s, &[select(r), v]);
}

/// The library's upload prologue: select the level at `base` as the
/// destination and start an image box of w x h texels.
fn upload_begin(s: &mut Board, base: u32, mode: u32, (wd, h): (u32, u32)) {
    push(
        s,
        &[
            0x0001_1453,
            1,
            0,
            0,
            0,
            0,
            0x0001_0404,
            0,
            0x0001_0405,
            0x2400,
            0x0001_0841,
            0,
            0,
            0x0001_204b,
            0,
            0x00ff_ffff,
            0,
            0,
            0,
            0,
            0,
            0,
            select(reg::DEST_SELECT),
            base,
            2,
            mode,
            0,
            select(reg::WRITE_MASK),
            0x01ff_ffff,
            select(reg::CLIP_BOX),
            wd,
            h,
            0x2900_812f,
            select(reg::GL_BEGIN),
            gl_cmd::PRIMITIVE_IMAGE,
            cmdw::IMAGE_BOX,
            ONE,
            ONE,
            ONE,
            ONE,
            0,
            0,
            0,
            f(wd as f32),
            f(h as f32),
            0,
            gl_cmd::VERTEX_2I,
            0,
            0,
        ],
    );
}

fn upload_end(s: &mut Board) {
    push(
        s,
        &[
            select(reg::GL_END),
            cmdw::WINDOW_RESTORE,
            select(reg::DEST_SELECT),
            0x2000,
            0x50,
            0x2000_6850,
            0,
        ],
    );
}

fn burst_words(s: &mut Board, fmt: u32, words: &[u32]) {
    let n = words.len() as u32;
    push(
        s,
        &[select(
            image::BURST_BASE | (n - n / 16) << cmdw::ARITY_SHIFT | fmt,
        )],
    );
    push(s, words);
}

/// A w x h slice of RGBA texels (source code 0x4b), sent in bursts of 16.
fn upload_slice(s: &mut Board, base: u32, pixels: &[u32], (wd, h): (u32, u32)) {
    upload_begin(s, base, UPLOAD_MODE, (wd, h));
    push(
        s,
        &[cmdw::IMAGE_HEADER, 0x0f00_104b, cmdw::IMAGE_HEADER_TAIL],
    );
    for chunk in pixels.chunks(16) {
        burst_words(s, image::FMT_RGB, chunk);
    }
    upload_end(s);
}

/// Colour buffer 0 in the layout the last destination select chose.
fn pixel(s: &Board, x: i32, y: i32) -> u32 {
    pixel_in(s, &s.pixel_mode, x, y)
}

fn pixel_in(s: &Board, mode: &[u32; 4], x: i32, y: i32) -> u32 {
    s.gpu_sync();
    let v = DestViews::of(mode, s.pbj(pbj::OVERLAY_BASE), s.pbj(pbj::STRIDE));
    Rows::new(s.vram_ptr(), v.colour[0])
        .load_word(x, y)
        .unwrap_or(0)
}

fn window_transform(s: &mut Board, m: &[u32; 16]) {
    push(
        s,
        &[
            gl_cmd::MATRIX_SELECT_TAG | gl_cmd::MATRIX_SELECT_COMBINED,
            gl_cmd::MATRIX_LOAD,
        ],
    );
    push(s, m);
}

fn block16(s: &mut Board, fourth: u32) {
    push(
        s,
        &[
            gl_cmd::MATRIX_SELECT_TAG | gl_cmd::MATRIX_SELECT_BLOCK16,
            gl_cmd::LOAD_4F,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            fourth,
        ],
    );
}

fn depth_clear(s: &mut Board, rgb: [u32; 3], z: u32) {
    push(
        s,
        &[
            select(reg::GL_BEGIN),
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
            select(reg::GL_END),
        ],
    );
}

/// The draw window: a 128x128 blue clear under a window transform, an
/// identity texture matrix, the draw write mask and a full-screen clip box.
fn window(s: &mut Board) {
    let m = [
        ONE,
        0,
        0,
        0,
        0,
        ONE,
        0,
        0,
        0,
        0,
        f(4294950912.0),
        f(4294950912.0),
        0,
        0,
        0,
        ONE,
    ];
    window_transform(s, &m);
    block16(s, ONE);
    set(s, reg::WRITE_MASK, 0x01ff_f000);
    depth_clear(s, [0, 0, ONE], 0x4fff_ffc0);
    push(
        s,
        &[
            gl_cmd::MATRIX_SELECT_TAG | gl_cmd::MATRIX_SELECT_TEXTURE,
            gl_cmd::MATRIX_LOAD,
        ],
    );
    push(s, &IDENTITY);
    set(s, reg::WRITE_MASK, 0x00f0_0000);
    push(s, &[select(reg::CLIP_BOX), 1279, 1023]);
}

/// A 3D texture of `height` x `depth` slices 2 texels wide, slices
/// `stride_units` tiles apart in the level entry, entry word 2 `word2`.
fn bind_3d(
    s: &mut Board,
    base: u32,
    (height, depth): (u32, u32),
    (stride_units, word2): (u32, u32),
    env: u32,
) {
    let size = 0x0800_0000 | (1 << 10) | (height.trailing_zeros() << 5) | depth.trailing_zeros();
    push(
        s,
        &[
            0x0001_0405,
            0x20,
            0x0001_1c16,
            size,
            2,
            height,
            depth,
            0x1300_0000,
            0,
            0,
            0x0001_141b,
            env,
            0,
            0,
            0,
            0,
            0x0001_0e80,
            base,
            RGBA8_LEVEL | stride_units,
            word2,
            0x0001_0406,
            0,
        ],
    );
}

/// The quad sends no texture coordinates: the planes give them, as
/// GL_OBJECT_LINEAR does, so each pixel's texel follows from their words.
#[test]
fn a_quad_with_linear_texture_planes_reads_the_texel_the_planes_name() {
    for t_enabled in [true, false] {
        let mut s = board();
        let mut pixels = [[0u32; 4]; 4];
        for z in 0..4u32 {
            for t in 0..2u32 {
                for r in 0..2u32 {
                    pixels[z as usize][(2 * t + r) as usize] = (16 + 48 * z + 24 * t + 12 * r)
                        << 24
                        | (32 + 48 * r) << 16
                        | (48 + 64 * t) << 8
                        | 0xff;
                }
            }
            upload_slice(&mut s, 0x16_a800 + z * 0x80, &pixels[z as usize], (2, 2));
        }
        window(&mut s);
        let m = [
            ONE,
            0,
            0,
            0,
            0,
            0xbf80_0000,
            0,
            0x42ff_fe00,
            0x8000_0000,
            0x8000_0000,
            0x4f7f_ffc0,
            0xcf7f_ffc0,
            0,
            0,
            0,
            ONE,
        ];
        window_transform(&mut s, &m);
        block16(&mut s, 0xbf80_0000);
        bind_3d(&mut s, 0x16_a800, (2, 4), (2, 1), 1);
        if t_enabled {
            push(
                &mut s,
                &[0xc380_d025, 0x3f40_0000, 0x3e80_0000, 0x3f20_0000, ONE],
            );
            push(&mut s, &SETUP_STRQ);
        } else {
            push(
                &mut s,
                &[0xc380_d025, 0x3e00_0000, 0x3f40_0000, 0x3f60_0000, ONE],
            );
            push(
                &mut s,
                &[0x3100_8104, 0x9080_91bb, 0, 0x3c80_0000, 0, 0xbf00_0000],
            );
            push(&mut s, &SETUP_SRQ);
        }
        push(
            &mut s,
            &[
                0x0001_4400,
                7,
                0x8080_c800,
                32,
                32,
                0x8080_c800,
                96,
                32,
                0x8080_c800,
                96,
                96,
                0x8080_c800,
                32,
                96,
                0x0001_4001,
            ],
        );
        let mut off = Vec::new();
        for y in 32..96i32 {
            for x in 32..96i32 {
                let (px, py) = (x as f64 + 0.5, 127.99609375 - (y as f64 + 0.5));
                let along = if t_enabled { px } else { py };
                let q = along / 128.0 + 0.5;
                let sc = (if t_enabled {
                    px / 64.0 - 0.5
                } else {
                    px / 32.0 - 1.0
                }) / q;
                let tc = (if t_enabled { py / 64.0 - 0.5 } else { 0.75 }) / q;
                let rc = (along / 32.0 - 1.0) / q;
                let (si, ti, ri) = (
                    (sc * 2.0).floor() as i64,
                    (tc * 2.0).floor() as i64,
                    (rc * 4.0).floor() as i64,
                );
                let want = pixels[ri.rem_euclid(4) as usize]
                    [(2 * ti.rem_euclid(2) + si.rem_euclid(2)) as usize];
                if pixel(&s, x, y) != want {
                    off.push((x, y));
                }
            }
        }
        assert!(
            off.is_empty(),
            "STRQ {t_enabled}: {} of 4096 pixels off, first {:?}",
            off.len(),
            off.first()
        );
    }
}

const SETUP_STRQ: [u32; 53] = [
    0x2800_8000,
    0x6000_80f3,
    0x2800_8001,
    0x6000_810c,
    0x2800_8002,
    0x6000_8033,
    0x2800_8003,
    0x6000_804d,
    0x2800_8004,
    0x6000_8057,
    0x2800_8005,
    0x6000_8061,
    0x2800_8006,
    0x6000_8066,
    0x2800_8007,
    0x6000_806c,
    0x2800_8008,
    0x6000_8077,
    0x2800_8009,
    0x6080_809a,
    0x2800_800a,
    0x6000_8203,
    0x2800_800b,
    0x6080_80c5,
    0x3100_8100,
    0x9080_91bb,
    0x3c80_0000,
    0,
    0,
    0xbf00_0000,
    0x3100_8104,
    0x9080_91bb,
    0,
    0x3c80_0000,
    0,
    0xbf00_0000,
    0x3100_8108,
    0x9080_91bb,
    0x3d00_0000,
    0,
    0,
    0xbf80_0000,
    0x3100_810c,
    0x9080_91bb,
    0x3c00_0000,
    0,
    0,
    0x3f00_0000,
    0x3100_8000,
    0x3300_8001,
    0x2900_80f3,
    0x2a00_8100,
    0x2c00_810c,
];

const SETUP_SRQ: [u32; 46] = [
    0x2800_8000,
    0x6000_80f3,
    0x2800_8001,
    0x6000_810c,
    0x2800_8002,
    0x6000_8033,
    0x2800_8003,
    0x6000_804d,
    0x2800_8004,
    0x6000_8061,
    0x2800_8005,
    0x6000_8066,
    0x2800_8006,
    0x6000_806c,
    0x2800_8007,
    0x6000_8077,
    0x2800_8008,
    0x6080_809a,
    0x2800_8009,
    0x6000_8203,
    0x2800_800a,
    0x6080_80c5,
    0x3100_8100,
    0x9080_91bb,
    0x3d00_0000,
    0,
    0,
    0xbf80_0000,
    0x3100_8108,
    0x9080_91bb,
    0,
    0x3d00_0000,
    0,
    0xbf80_0000,
    0x3100_810c,
    0x9080_91bb,
    0,
    0x3c00_0000,
    0,
    0x3f00_0000,
    0x3100_8000,
    0x3300_800a,
    0x3300_8001,
    0x2900_80f3,
    0x2a00_8100,
    0x2c00_810c,
];

/// The 8x8x8 cube's levels, slice after slice 0x80 units apart: level n has
/// 8 >> n slices of one colour.
fn volume_upload(s: &mut Board) {
    let mut base = 0x16_a800u32;
    let mut size = 8u32;
    for colour in COLOURS {
        let pixels = vec![colour; (size * size) as usize];
        for _ in 0..size {
            upload_slice(s, base, &pixels, (size, size));
            assert_eq!(
                texel(s, base, size - 1, size - 1),
                colour,
                "slice at {base:#x}"
            );
            assert_eq!(texel(s, base, size, 0), 0, "beyond the slice at {base:#x}");
            base += 0x80;
        }
        size >>= 1;
    }
}

/// The cube bound as a mipmapped 3D texture under MODULATE with a white
/// current colour, ready for `volume_quad`.
fn volume_bind(s: &mut Board) {
    window(s);
    push(
        s,
        &[
            0x0001_0404,
            0x0204_2200,
            0x0001_0405,
            0x2420,
            0x0001_1c16,
            0x0800_0c63,
            8,
            8,
            8,
            0x1300_0040,
            0,
            0,
            0x0001_141b,
            2,
            0,
            0,
            0,
            0,
            0x0001_1013,
            0,
            0,
            0x3100,
            0x0f00,
            0x0001_0e80,
            0x16_a800,
            0x4110_0002,
            1,
            0x0001_0406,
            0,
            gl_cmd::COLOR_3F,
            ONE,
            ONE,
            ONE,
        ],
    );
}

/// A point at pixel (x, y) in `colour` (or white-yellow with `None`) with
/// texture coordinates `coord`, a TEXCOORD word and its operands.
fn point(s: &mut Board, (x, y): (i32, i32), coord: &[u32], colour: Option<[u32; 4]>) {
    match colour {
        Some(c) => push(s, &[gl_cmd::COLOR_4F, c[0], c[1], c[2], c[3]]),
        None => push(s, &[gl_cmd::COLOR_3F, ONE, ONE, 0]),
    }
    push(s, &[select(reg::GL_BEGIN), gl_cmd::POINTS]);
    push(s, coord);
    push(
        s,
        &[
            gl_cmd::VERTEX_2F,
            f(x as f32 + 0.5),
            f(y as f32 + 0.5),
            select(reg::GL_END),
        ],
    );
}

fn point3(s: &mut Board, xy: (i32, i32), str: (f32, f32, f32), colour: Option<[u32; 4]>) {
    point(
        s,
        xy,
        &[gl_cmd::TEXCOORD_3F, f(str.0), f(str.1), f(str.2)],
        colour,
    );
}

const COLOURS: [u32; 4] = [0xff00_00ff, 0x00ff_00ff, 0x0000_ffff, 0xffff_00ff];

/// Texel (x, y) of the RGBA8 level at `base`, 2 tiles wide.
fn texel(s: &Board, base: u32, x: u32, y: u32) -> u32 {
    level_texel(s, base, RGBA8_LEVEL | 2, x, y)
}

/// Texel (x, y) of the level at `base` whose descriptor word 1 is `word1`.
fn level_texel(s: &Board, base: u32, word1: u32, x: u32, y: u32) -> u32 {
    s.gpu_sync();
    let (surface, field) = level_surface(base, word1).unwrap();
    Rows::new(s.vram_ptr(), View::colour(&surface, field, MAX_DIM))
        .load_word(x as i32, y as i32)
        .unwrap_or(0)
}

/// Block 0x03b: a signed 3.12 scale and bias per channel, applied to the
/// filtered texel and then clamped.
#[test]
fn the_post_filter_scale_and_bias_apply_to_a_volume_texel() {
    let mut s = board();

    volume_upload(&mut s);
    volume_bind(&mut s);
    window(&mut s);
    push(&mut s, &[0x0001_1013, 0, 0, 0, 0]);
    point3(&mut s, (10, 10), (0.5, 0.5, 0.5), Some([ONE; 4]));
    assert_eq!(pixel(&s, 10, 10), 0xff00_00ff);
    // R scaled 2 biased -1, G -1 and 2, B 0 and 1, alpha 0 and 0: opaque red becomes clear white.
    push(
        &mut s,
        &[0x0001_203b, 0x2000, 0xf000, 0xf000, 0x2000, 0, 0x1000, 0, 0],
    );
    point3(&mut s, (11, 10), (0.5, 0.5, 0.5), Some([ONE; 4]));
    assert_eq!(pixel(&s, 11, 10), 0xffff_ff00);
}
