//! KONA (InfiniteReality) on a player frame: a video picture drawn with `glDrawPixels` and blending on, then the
//! frame composed.
//!
//! Inferno 6.2.5's Play draws each picture through the general GL pixel path with blending enabled (the engine
//! profile of a guest Play, where the plain-byte path was not taken). The picture's size and byte format were not
//! captured: 720 x 486 is a standard-definition picture and 1280 x 1024 fills the managed area, both RGBA
//! bytes. The stream is built from the crate's `Rig`, the same calls its drawing tests make.

use std::sync::Arc;
use std::time::Instant;

use sgi_kona::dev::kona::defs::gl::{BLEND, ONE_MINUS_SRC_ALPHA, PROJECTION, SRC_ALPHA};
use sgi_kona::dev::kona::defs::pixel::{FORMAT_RGBA, TYPE_UNSIGNED_BYTE};
use sgi_kona::dev::kona::defs::*;
use sgi_kona::dev::kona::ident::KonaConfig;
use sgi_kona::dev::kona::job::{Grammar, Job};
use sgi_kona::dev::kona::rig::Rig;
use sgi_gpu_core::Gpu;

use crate::harness::{measure, note_compose, Budget, Compose, Path, Row};

const SCREEN: (u32, u32) = (1280, 1024);

/// A picture of `w` x `h` RGBA bytes with every alpha from opaque to nearly clear, so the blend works.
fn picture(w: u32, h: u32) -> Vec<u32> {
    let mut seed = 0x2468_ace1u32;
    (0..w * h)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed & 0xffff_ff00 | (seed >> 3 & 0xff).max(0x20)
        })
        .collect()
}

/// A GL window over the whole managed area with a window-sized orthographic projection and blending on.
fn window(r: &mut Rig) {
    let (w, h) = SCREEN;
    r.x(WINDOW_CLIP_SETUP, &[0, 0, w, h, 0, 0, w, h, 0, 13, 0]);
    r.command(Grammar::Gl, CONFIGURE_FRAME_BUFFER_LAYOUT, &[0, 8, 0, 1, 0, 0, 24, 0, 0, 0]);
    r.command(Grammar::Gl, SET_VIEWPORT, &[0, 0, w, h]);
    r.command(Grammar::Gl, SET_CURRENT_COLOUR_4_COMPONENTS_SINGLE_FLOAT, &[1.0f32.to_bits(); 4]);
    r.command(Grammar::Gl, SELECT_CURRENT_MATRIX_STACK, &[PROJECTION]);
    let mut m = [0.0f32; 16];
    (m[0], m[5], m[10], m[15], m[12], m[13]) = (2.0 / w as f32, 2.0 / h as f32, -1.0, 1.0, -1.0, -1.0);
    r.command(Grammar::Gl, LOAD_MATRIX_16_FLOATS, &m.map(f32::to_bits));
    r.command(Grammar::Gl, ENABLE_CAPABILITY, &[BLEND]);
    r.command(Grammar::Gl, SET_BLEND_FACTORS, &[SRC_ALPHA, ONE_MINUS_SRC_ALPHA]);
}

fn draw(r: &mut Rig, w: u32, h: u32, image: &[u32]) {
    r.command(Grammar::Gl, SET_RASTER_POSITION_2_COMPONENTS_32_BIT_INTEGER, &[0, 0]);
    let hdr = [w, h, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 0, 0, 0, 0];
    r.command(Grammar::Gl, DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA, &hdr);
    r.send(Job::Data { grammar: Grammar::Gl, selector: DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA, args: &hdr, words: image });
}

/// Compose once and check the picture has the managed area's pixel count, so a frame the bench times is a whole picture.
fn check_compose(r: &mut Rig, gpu: Option<&Arc<Gpu>>, name: &str, label: &str) {
    let want = (SCREEN.0 * SCREEN.1) as usize;
    let got = match gpu {
        Some(g) => {
            let (_, w, h) = r.back.lend_frame().expect("the GPU composes").expect("a GPU scan-out");
            g.wait(None).expect("the GPU finishes the frame");
            (w * h) as usize
        }
        None => r.pixels().frame().len(),
    };
    assert_eq!(got, want, "{name} on {label}: the composed picture is not the managed area");
}

pub fn run(b: Budget, paths: &[Path]) -> Vec<Row> {
    let mut rows = Vec::new();
    assert_eq!(KonaConfig::default().managed, SCREEN, "the bench window is the managed area");
    eprintln!("gfx-bench: kona tile workers: {}", KonaConfig::default().threads);
    for (name, (w, h)) in [("inferno player 720x486 blend", (720, 486)), ("inferno player 1280x1024 blend", SCREEN)] {
        let image = picture(w, h);
        for path in paths {
            let mut r = Rig::on(KonaConfig::default(), path.gpu.clone());
            window(&mut r);
            draw(&mut r, w, h, &image);
            assert!(r.read(10, 10, 2) != 0, "{name} on {}: the picture did not land", path.label);
            check_compose(&mut r, path.gpu.as_ref(), name, &path.label);
            let mut frame = || {
                let t = Instant::now();
                draw(&mut r, w, h, &image);
                r.back.drain();
                let drew = t.elapsed();
                match &path.gpu {
                    Some(g) => {
                        r.back.lend_frame().expect("the GPU composes").expect("a GPU scan-out");
                        g.wait(None).expect("the GPU finishes the frame");
                        note_compose(Compose::Lent);
                    }
                    None => {
                        drop(r.pixels().frame());
                        note_compose(Compose::Copied);
                    }
                }
                drew
            };
            rows.push(measure("kona", name, &path.label, b, &mut frame));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_is_sized_deterministic_and_never_clear() {
        let p = picture(720, 486);
        assert_eq!(p.len(), 720 * 486);
        assert_eq!(p, picture(720, 486));
        assert!(p.iter().all(|px| px & 0xff >= 0x20));
    }
}
