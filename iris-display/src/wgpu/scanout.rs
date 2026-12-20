//! The display's scanout on the GPU: a board's compose, one lane per screen
//! pixel, into a frame buffer that a presenter on the same device uses
//! directly or [`Scanout::show`] reads back. A board provides a fragment
//! defining `scanout_pixel(x, y) -> u32`, its display slot (group 1 binding
//! 0) and the layouts of its memory from group 2 up. Frames are 0xAABBGGRR.
//! Every error out of a [`Scanout`] has already failed the device.

use std::sync::Arc;

use super::device::Gpu;
use super::shader::{Fragment, Source};

/// `[("A", A as u32), ...]`: consts a kernel reads as defines, by name.
#[allow(unused_macros)]
macro_rules! defines {
    ($($name:ident),* $(,)?) => { [$((stringify!($name), $name as u32)),*] };
}
pub(crate) use defines;

const DRIVER: Fragment = Fragment::new("scanout.wgsl", include_str!("shaders/scanout.wgsl"));

/// A board's side of the scanout kernel.
pub struct ScanoutShaders<'a> {
    pub label: &'a str,
    /// Fragments defining `scanout_pixel` and declaring the display slot
    /// at group 1 binding 0.
    pub body: &'a [Fragment],
    pub library: &'a [Fragment],
    pub defines: &'a [(&'a str, u32)],
    /// Bind group layouts for groups 2 and up.
    pub layouts: &'a [&'a wgpu::BindGroupLayout],
}

/// The kernel and the layouts of groups 0 and 1.
pub struct ScanoutPipeline {
    label: String,
    pub frame_layout: wgpu::BindGroupLayout,
    pub slot_layout: wgpu::BindGroupLayout,
    pub pipeline: wgpu::ComputePipeline,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Header {
    width: u32,
    height: u32,
    stride: u32,
    /// 0: words are 0xAABBGGRR; 1: 0x00RRGGBB, as the board's kernel produces them; 2: the kernel's
    /// x2r10g10b10, ten bits a channel; 3: those ten bits as x2b10g10r10 (XB30, red low).
    format: u32,
}

fn entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

/// The layout of one storage buffer at binding 0, for a board's memory.
pub fn storage_layout(gpu: &Gpu, label: &str, read_only: bool) -> wgpu::BindGroupLayout {
    gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[entry(0, wgpu::BufferBindingType::Storage { read_only })],
    })
}

impl ScanoutPipeline {
    pub fn new(gpu: &Gpu, arch: &ScanoutShaders<'_>) -> Result<ScanoutPipeline, String> {
        let frame_layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scanout frame"),
            entries: &[entry(0, wgpu::BufferBindingType::Uniform), entry(1, wgpu::BufferBindingType::Storage { read_only: false })],
        });
        let slot_layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scanout slot"),
            entries: &[entry(0, wgpu::BufferBindingType::Storage { read_only: true })],
        });
        let mut layouts: Vec<&wgpu::BindGroupLayout> = vec![&frame_layout, &slot_layout];
        layouts.extend_from_slice(arch.layouts);
        let mut src = Source::new(&format!("{} scanout", arch.label));
        for (k, v) in arch.defines {
            src = src.define(k, *v);
        }
        for f in arch.library {
            src = src.library(*f);
        }
        src = src.body(DRIVER);
        for f in arch.body {
            src = src.body(*f);
        }
        let pipeline = src.compute_pipeline(&gpu.device, "scanout", &layouts)?;
        Ok(ScanoutPipeline { label: arch.label.to_string(), frame_layout, slot_layout, pipeline })
    }
}

/// A second frame buffer, header and slot, so a wide compose leaves the first's as they were.
struct Wide {
    frame: wgpu::Buffer,
    header: wgpu::Buffer,
    slot: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    slot_group: wgpu::BindGroup,
}

/// A frame on the GPU and the slot the kernel reads, with a readback.
pub struct Scanout {
    gpu: Arc<Gpu>,
    header_buf: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    slot_buf: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    slot_group: wgpu::BindGroup,
    max_pixels: u32,
    last_dimensions: Option<(u32, u32)>,
    slot_initialized: bool,
    /// The last caller's buffer composed into and the group that binds it (`compose_into`), with its
    /// own header so the lent output's cached one is not disturbed.
    into: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    into_header: wgpu::Buffer,
    /// What `run_wide` composes with, made on first use.
    wide: Option<Wide>,
    label: String,
    /// Frames composed so far, and bytes read back to the CPU.
    pub frames: u64,
    pub read_back_bytes: u64,
}

impl Scanout {
    /// Room for `max_pixels` and a slot of `slot_bytes`.
    pub fn new(gpu: &Arc<Gpu>, pipeline: &ScanoutPipeline, max_pixels: u32, slot_bytes: u64) -> Scanout {
        let header_buf = gpu.buffer("scanout header", 16, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
        let out_buf = gpu.buffer("scanout frame", max_pixels.max(1) as u64 * 4, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let slot_buf = gpu.buffer("scanout slot", slot_bytes.max(16), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let frame_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scanout frame"),
            layout: &pipeline.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: header_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: out_buf.as_entire_binding() },
            ],
        });
        let slot_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scanout slot"),
            layout: &pipeline.slot_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: slot_buf.as_entire_binding() }],
        });
        let into_header = gpu.buffer("scanout header into", 16, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
        Scanout {
            gpu: Arc::clone(gpu), header_buf, out_buf, slot_buf, frame_group, slot_group,
            max_pixels, last_dimensions: None, slot_initialized: false, into: None, into_header, wide: None,
            label: pipeline.label.clone(), frames: 0, read_back_bytes: 0,
        }
    }

    /// The device the scan-out runs on.
    pub fn gpu(&self) -> &Arc<Gpu> {
        &self.gpu
    }

    /// Compose a `width` x `height` frame under `slot` with `groups` bound
    /// from group 2 up, and read it back into `out` (0xAABBGGRR, rows of
    /// `width`).
    /// Ordered after every submission so far, so it shows whole batches.
    pub fn run(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], out: &mut [u32]) -> Result<(), String> {
        if out.len() < (width as u64 * height as u64) as usize {
            return Err(self.fail(format!("a {width} x {height} frame does not fit")));
        }
        self.compose(pipeline, width, height, slot, groups)?;
        self.read_output(width, height, out)
    }

    /// As `run`, for a board kernel whose pixels are x2r10g10b10 (ten bits a channel): `out` takes those
    /// words, rows of `width`. Composed with a frame buffer, header and slot of its own, so the frame
    /// `compose` lends and the cached slot of `compose_cached` are not disturbed.
    pub fn run_wide(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], out: &mut [u32]) -> Result<(), String> {
        let pixels = width as u64 * height as u64;
        if pixels == 0 {
            return Ok(());
        }
        if out.len() < pixels as usize || pixels > self.max_pixels as u64 {
            return Err(self.fail(format!("a {width} x {height} frame does not fit")));
        }
        self.run_wide_inner(pipeline, width, height, slot, groups, &mut out[..pixels as usize]).map_err(|e| self.fail(e))
    }

    fn run_wide_inner(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], out: &mut [u32]) -> Result<(), String> {
        if slot.len() as u64 > self.slot_buf.size() {
            return Err(format!("a slot of {} bytes does not fit {}", slot.len(), self.slot_buf.size()));
        }
        if self.wide.is_none() {
            let frame = self.gpu.buffer("scanout frame wide", self.max_pixels.max(1) as u64 * 4, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
            let header = self.gpu.buffer("scanout header wide", 16, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
            let slot = self.gpu.buffer("scanout slot wide", self.slot_buf.size(), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
            let frame_group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scanout frame wide"),
                layout: &pipeline.frame_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: header.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: frame.as_entire_binding() },
                ],
            });
            let slot_group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scanout slot wide"),
                layout: &pipeline.slot_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: slot.as_entire_binding() }],
            });
            self.wide = Some(Wide { frame, header, slot, frame_group, slot_group });
        }
        let wide = self.wide.as_ref().expect("set above");
        self.gpu.write(&wide.header, 0, bytemuck::bytes_of(&Header { width, height, stride: width, format: 2 }));
        self.gpu.write(&wide.slot, 0, slot);
        let mut enc = self.gpu.encoder("scanout wide");
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("scanout wide"), timestamp_writes: None });
            pass.set_pipeline(&pipeline.pipeline);
            super::device::set_bind_group(&mut pass, 0, &wide.frame_group);
            super::device::set_bind_group(&mut pass, 1, &wide.slot_group);
            for (i, g) in groups.iter().enumerate() {
                super::device::set_bind_group(&mut pass, 2 + i as u32, *g);
            }
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        self.gpu.submit(enc);
        self.gpu.check()?;
        self.gpu.read(&wide.frame, &[(0, width as u64 * height as u64 * 4)], bytemuck::cast_slice_mut(out))
    }

    /// Fail the device with `why`, as every error out of a scan-out does.
    fn fail(&self, why: String) -> String {
        self.gpu.fail(&format!("{} scan-out: {why}", self.label));
        why
    }

    /// Read the last composed output, without composing or observing board
    /// memory. `out` changes only after the copy, map and device check succeed.
    pub fn read_output(&mut self, width: u32, height: u32, out: &mut [u32]) -> Result<(), String> {
        self.read_inner(width, height, out).map_err(|e| self.fail(e))?;
        self.read_back_bytes += width as u64 * height as u64 * 4;
        Ok(())
    }

    fn read_inner(&mut self, width: u32, height: u32, out: &mut [u32]) -> Result<(), String> {
        let pixels = width as u64 * height as u64;
        if pixels == 0 || self.last_dimensions != Some((width, height)) || self.frames == 0 {
            return Err("no composed frame with these dimensions".into());
        }
        if pixels > self.max_pixels as u64 || out.len() < pixels as usize {
            return Err(format!("a {width} x {height} frame does not fit"));
        }
        self.gpu.check()?;
        self.gpu.read(&self.out_buf, &[(0, pixels * 4)], bytemuck::cast_slice_mut(&mut out[..pixels as usize]))
    }

    /// The buffer frames are composed into: 0xAABBGGRR words, rows of the
    /// last frame's width.
    pub fn output(&self) -> &wgpu::Buffer {
        &self.out_buf
    }

    /// Compose a frame as `run` does into [`output`](Self::output) and
    /// submit it, with no readback: a renderer on the same device presents
    /// it from there.
    pub fn compose(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup]) -> Result<(), String> {
        self.compose_inner(pipeline, width, height, Some(slot), groups, true).map_err(|e| self.fail(e))
    }

    /// Compose a frame as `compose` does, but into `dst` (a storage buffer on this device) as 0x00RRGGBB
    /// words, `stride_words` a row, rows from the top: the buffer a display exports is the compose
    /// target, with no second pass. `dst` must hold `(height - 1) * stride_words + width` words and the
    /// stride must be at least the width.
    pub fn compose_into(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], dst: &wgpu::Buffer, stride_words: u32) -> Result<(), String> {
        self.compose_into_format(pipeline, width, height, slot, groups, dst, stride_words, 1)
    }

    /// As `compose_into`, for a board kernel whose pixels are x2r10g10b10: `dst` takes them as x2b10g10r10
    /// (XB30, red in the low ten bits).
    pub fn compose_into10(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], dst: &wgpu::Buffer, stride_words: u32) -> Result<(), String> {
        self.compose_into_format(pipeline, width, height, slot, groups, dst, stride_words, 3)
    }

    fn compose_into_format(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], dst: &wgpu::Buffer, stride_words: u32, format: u32) -> Result<(), String> {
        // A destination that cannot hold the frame is the caller's mistake: refused with the device
        // left as it was (`check_into`). Only what the GPU does wrong fails the device.
        Self::check_into(width, height, dst, stride_words)?;
        self.compose_into_inner(pipeline, width, height, slot, groups, dst, stride_words, format).map_err(|e| self.fail(e))
    }

    /// Whether `dst` can take a `width` by `height` frame of `stride_words` a row: the stride at least the
    /// width, `(height - 1) * stride + width` words of room, and storage usage.
    pub fn check_into(width: u32, height: u32, dst: &wgpu::Buffer, stride_words: u32) -> Result<(), String> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if stride_words < width {
            return Err(format!("a stride of {stride_words} words under the width {width}"));
        }
        let need = ((height as u64 - 1) * stride_words as u64 + width as u64) * 4;
        if dst.size() < need || !dst.usage().contains(wgpu::BufferUsages::STORAGE) {
            return Err(format!("a destination of {} bytes (storage: {}) for a frame of {need}", dst.size(), dst.usage().contains(wgpu::BufferUsages::STORAGE)));
        }
        Ok(())
    }

    fn compose_into_inner(&mut self, pipeline: &ScanoutPipeline, width: u32, height: u32, slot: &[u8], groups: &[&wgpu::BindGroup], dst: &wgpu::Buffer, stride_words: u32, format: u32) -> Result<(), String> {
        let pixels = width as u64 * height as u64;
        if pixels == 0 {
            return Ok(());
        }
        if pixels > self.max_pixels as u64 {
            return Err(format!("a {width} x {height} frame does not fit"));
        }
        if slot.len() as u64 > self.slot_buf.size() {
            return Err(format!("a slot of {} bytes does not fit {}", slot.len(), self.slot_buf.size()));
        }
        if self.into.as_ref().is_none_or(|(b, _)| b != dst) {
            let group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scanout frame into"),
                layout: &pipeline.frame_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.into_header.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: dst.as_entire_binding() },
                ],
            });
            self.into = Some((dst.clone(), group));
        }
        self.gpu.write(&self.into_header, 0, bytemuck::bytes_of(&Header { width, height, stride: stride_words, format }));
        self.gpu.write(&self.slot_buf, 0, slot);
        let mut enc = self.gpu.encoder("scanout into");
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("scanout into"), timestamp_writes: None });
            pass.set_pipeline(&pipeline.pipeline);
            super::device::set_bind_group(&mut pass, 0, &self.into.as_ref().expect("set above").1);
            super::device::set_bind_group(&mut pass, 1, &self.slot_group);
            for (i, g) in groups.iter().enumerate() {
                super::device::set_bind_group(&mut pass, 2 + i as u32, *g);
            }
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        self.gpu.submit(enc);
        self.frames += 1;
        self.slot_initialized = true;
        self.gpu.check()
    }

    /// Reuse an already submitted slot, and only update the frame header when
    /// its dimensions change. The first nonempty frame must supply a slot.
    /// A `slot` shorter than the buffer rewrites only its first bytes: a
    /// board whose slot starts with a small, often-changing header sends
    /// just that.
    pub fn compose_cached(
        &mut self,
        pipeline: &ScanoutPipeline,
        width: u32,
        height: u32,
        slot: Option<&[u8]>,
        groups: &[&wgpu::BindGroup],
    ) -> Result<(), String> {
        self.compose_inner(pipeline, width, height, slot, groups, false).map_err(|e| self.fail(e))
    }

    fn compose_inner(
        &mut self,
        pipeline: &ScanoutPipeline,
        width: u32,
        height: u32,
        slot: Option<&[u8]>,
        groups: &[&wgpu::BindGroup],
        always_write_header: bool,
    ) -> Result<(), String> {
        let pixels = width as u64 * height as u64;
        if pixels == 0 {
            return Ok(());
        }
        if pixels > self.max_pixels as u64 {
            return Err(format!("a {width} x {height} frame does not fit"));
        }
        if let Some(slot) = slot {
            if slot.len() as u64 > self.slot_buf.size() {
                return Err(format!("a slot of {} bytes does not fit {}", slot.len(), self.slot_buf.size()));
            }
        } else if !self.slot_initialized {
            return Err("no previously submitted slot".into());
        }
        if always_write_header || self.last_dimensions != Some((width, height)) {
            self.gpu.write(&self.header_buf, 0, bytemuck::bytes_of(&Header { width, height, stride: width, format: 0 }));
        }
        if let Some(slot) = slot {
            self.gpu.write(&self.slot_buf, 0, slot);
        }
        let mut enc = self.gpu.encoder("scanout");
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("scanout"), timestamp_writes: None });
            pass.set_pipeline(&pipeline.pipeline);
            super::device::set_bind_group(&mut pass, 0, &self.frame_group);
            super::device::set_bind_group(&mut pass, 1, &self.slot_group);
            for (i, g) in groups.iter().enumerate() {
                super::device::set_bind_group(&mut pass, 2 + i as u32, *g);
            }
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        self.gpu.submit(enc);
        self.frames += 1;
        self.gpu.check()?;
        self.last_dimensions = Some((width, height));
        self.slot_initialized |= slot.is_some();
        Ok(())
    }
}
