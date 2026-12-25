//! The display composed on the host GPU (`iris_display::wgpu::scanout`):
//! `gr2comp::compose` as a kernel, so a wgpu window shows the frame without
//! the CPU composing it. The raster stays on the CPU: every new frame takes
//! the frame buffer (5 MB) and the display tables, resolved here as the CPU
//! compose resolves them, to the GPU.

use std::sync::Arc;

use iris_display::wgpu::{Fragment, Gpu, Scanout, ScanoutPipeline, ScanoutShaders};

use crate::bt457::Bt457;
use crate::re3::{FB_H, FB_W};
use crate::vc1::Vc1;
use crate::xmap5::{Xmap5, CLUT_SIZE};

const SCANOUT: Fragment = Fragment::new("gr2_scanout.wgsl", include_str!("shaders/scanout.wgsl"));

// Word offsets in the slot (`shaders/scanout.wgsl` reads them as defines).
const S_CURSOR_ON: usize = 0;
const S_CURSOR_X: usize = 1;
const S_CURSOR_Y: usize = 2;
/// Per Bt457, the level for each input value: read mask, then gamma.
const S_DAC: usize = 3;
/// Per XMAP5, the mode word of each window ID.
const S_MODE: usize = S_DAC + 3 * 256;
/// Per XMAP5, the blackout colour, 0x00RRGGBB.
const S_MISC: usize = S_MODE + 5 * 32;
/// The cursor glyph: 32 rows of two words, 2 bits a pixel from bit 0 up.
const S_GLYPH: usize = S_MISC + 5;
/// Per row, the index of its first window-ID run; one more ends the last.
const S_ROWS: usize = S_GLYPH + 64;
const S_CLUT: usize = S_ROWS + FB_H + 1;
/// Every row's window-ID runs in order (x | ID << 16).
const S_RUNS: usize = S_CLUT + 5 * CLUT_SIZE;
const SLOT_WORDS: usize = S_RUNS + FB_H * Vc1::MAX_DID_RUNS;

/// The scan-out and what it reads, on the window's device.
pub(crate) struct Gr2Scanout {
    pipeline: ScanoutPipeline,
    scanout: Scanout,
    vram: wgpu::Buffer,
    group: wgpu::BindGroup,
    slot: Vec<u32>,
}

impl Gr2Scanout {
    pub fn new(gpu: &Arc<Gpu>) -> Result<Gr2Scanout, String> {
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gr2 scanout vram"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        macro_rules! defines {
            ($($name:ident),*) => { [$((stringify!($name), $name as u32)),*] };
        }
        let defines = defines![FB_W, FB_H, CLUT_SIZE, S_CURSOR_ON, S_CURSOR_X, S_CURSOR_Y, S_DAC, S_MODE, S_MISC, S_GLYPH, S_ROWS, S_CLUT, S_RUNS];
        let pipeline = ScanoutPipeline::new(gpu, &ScanoutShaders { label: "gr2", body: &[SCANOUT], library: &[], defines: &defines, layouts: &[&layout] })?;
        let scanout = Scanout::new(gpu, &pipeline, (FB_W * FB_H) as u32, (SLOT_WORDS * 4) as u64);
        let vram = gpu.buffer("gr2 vram", (FB_W * FB_H * 4) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gr2 scanout vram"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: vram.as_entire_binding() }],
        });
        gpu.check()?;
        Ok(Gr2Scanout { pipeline, scanout, vram, group, slot: vec![0; SLOT_WORDS] })
    }

    /// Fill the slot from the display state; the words of it in use.
    fn fill_slot(&mut self, vc1: &Vc1, xmap: &[Xmap5; 5], dac: &[Bt457; 3]) -> usize {
        let s = &mut self.slot;
        s[S_CURSOR_ON] = vc1.cursor_visible() as u32;
        let (cx, cy) = vc1.cursor_pos();
        s[S_CURSOR_X] = cx as u32;
        s[S_CURSOR_Y] = cy as u32;
        for (c, d) in dac.iter().enumerate() {
            for v in 0..256 {
                s[S_DAC + c * 256 + v] = d.lookup(v as u8) as u32;
            }
        }
        for (k, x) in xmap.iter().enumerate() {
            s[S_MODE + k * 32..][..32].copy_from_slice(&x.mode);
            s[S_MISC + k] = (x.misc[0] as u32) << 16 | (x.misc[1] as u32) << 8 | x.misc[2] as u32;
            s[S_CLUT + k * CLUT_SIZE..][..CLUT_SIZE].copy_from_slice(&x.clut);
        }
        s[S_GLYPH..S_ROWS].fill(0);
        for y in 0..32 {
            for x in 0..32 {
                s[S_GLYPH + y * 2 + x / 16] |= (vc1.cursor_pixel(x, y) as u32) << (x % 16 * 2);
            }
        }
        let mut runs = [(0u16, 0u8); Vc1::MAX_DID_RUNS];
        let mut n = 0;
        for y in 0..FB_H {
            s[S_ROWS + y] = n as u32;
            let count = vc1.line_did_runs(y, &mut runs);
            for &(x, did) in &runs[..count] {
                s[S_RUNS + n] = x as u32 | (did as u32) << 16;
                n += 1;
            }
        }
        s[S_ROWS + FB_H] = n as u32;
        S_RUNS + n
    }

    /// Compose what `gr2comp::compose` would and submit it; the buffer the
    /// frame is in (0x00RRGGBB, rows of `FB_W`).
    pub fn compose(&mut self, vram: &[u32], vc1: &Vc1, xmap: &[Xmap5; 5], dac: &[Bt457; 3]) -> Result<wgpu::Buffer, String> {
        let n = self.fill_slot(vc1, xmap, dac);
        self.scanout.gpu().write(&self.vram, 0, bytemuck::cast_slice(&vram[..FB_W * FB_H]));
        self.scanout.compose(&self.pipeline, FB_W as u32, FB_H as u32, bytemuck::cast_slice(&self.slot[..n]), &[&self.group])?;
        Ok(self.scanout.output().clone())
    }
}

#[cfg(test)]
mod tests;
