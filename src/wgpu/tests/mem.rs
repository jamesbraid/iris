//! The guest-memory accessors in `mem.wgsl`, `mem_imported.wgsl` and
//! `mem_buffer.wgsl`. One probe kernel runs every accessor over a seeded
//! byte array, in both byte orders and in both spaces (a plain buffer and
//! imported host memory), and the results are checked against a
//! byte-at-a-time Rust model. The imported-memory text is checked without
//! a GPU. Needs a GPU (or lavapipe with `SGI_GPU=software`); skips without one, and the imported
//! space skips where the device cannot import.

use std::sync::Arc;

use super::super::device::Gpu;
use super::super::shader::{Fragment, Source};
use super::super::{library, ImportedMemory};
use super::{skip, HostBuf};

const PROBE: Fragment = Fragment::new("mem_probe.wgsl", include_str!("mem_probe.wgsl"));
const PROBE_BUF: Fragment = Fragment::new("mem_probe_space.wgsl", include_str!("mem_probe_buf.wgsl"));
const PROBE_IMP: Fragment = Fragment::new("mem_probe_space.wgsl", include_str!("mem_probe_imp.wgsl"));

/// Words of guest data, then the probe's output words. The last word of
/// the guest's memory is a sentinel nothing may write, and words the probe
/// never touches keep FILL.
const DATA_WORDS: usize = 16;
const OUT_WORDS: usize = 64;
const TOTAL: usize = DATA_WORDS + OUT_WORDS;
const FILL: u32 = 0xdead_beef;
const SENTINEL: u32 = 0xa5a5_a5a5;

fn seed() -> Vec<u8> {
    let mut ram = vec![0u8; DATA_WORDS * 4];
    ram[..16].copy_from_slice(&[
        0x11, 0x22, 0x33, 0x44, 0x85, 0x96, 0xa7, 0xf8, 0x09, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f, 0x80,
    ]);
    for i in 32..48 {
        ram[i] = 0xf0 ^ ((i as u8).wrapping_mul(17));
    }
    ram
}

/// The memory before the probe runs: `total` words, of which the first `limit` are the guest's.
fn image(total: usize, limit: usize) -> Vec<u32> {
    let mut words = vec![FILL; total];
    for (i, c) in seed().chunks(4).enumerate() {
        words[i] = u32::from_le_bytes(c.try_into().unwrap());
    }
    words[limit - 1] = SENTINEL;
    words
}

/// Guest RAM as bytes, in guest address order.
struct Ram {
    bytes: Vec<u8>,
    big: bool,
    /// The addressable size, as the shader sees it.
    limit: u64,
}

impl Ram {
    fn in_range(&self, a: u32, size: u64) -> bool {
        a as u64 + size <= self.limit
    }

    fn load(&self, a: u32, size: usize) -> u32 {
        if !self.in_range(a, size as u64) {
            return 0;
        }
        let b = &self.bytes[a as usize..a as usize + size];
        let mut v = 0u32;
        for i in 0..size {
            let byte = if self.big { b[i] } else { b[size - 1 - i] };
            v = v << 8 | byte as u32;
        }
        v
    }

    fn store(&mut self, a: u32, size: usize, v: u32) {
        if !self.in_range(a, size as u64) {
            return;
        }
        for i in 0..size {
            let shift = if self.big { 8 * (size - 1 - i) } else { 8 * i };
            self.bytes[a as usize + i] = (v >> shift) as u8;
        }
    }

    /// Output word `i`, which the kernel writes raw.
    fn put(&mut self, i: usize, v: u32) {
        let at = (DATA_WORDS + i) * 4;
        self.bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// What the probe kernel must leave in `total` words of memory, the first `limit` of them the guest's.
fn reference(big: bool, total: usize, limit: usize) -> Vec<u32> {
    let n = (limit * 4) as u32;
    let bytes = image(total, limit).iter().flat_map(|w| w.to_le_bytes()).collect();
    let mut ram = Ram { bytes, big, limit: n as u64 };
    ram.store(n, 4, 0x0102_0304);
    ram.store(0xffff_fffc, 4, 0x0102_0304);
    ram.store(n + 1, 1, 0x55);
    ram.store(0xffff_ffff, 1, 0x55);
    ram.store(n + 2, 2, 0x5555);
    ram.store(0xffff_fffe, 2, 0x5555);

    for i in 0..16 {
        ram.put(i, ram.load(i as u32, 1));
    }
    for i in 0..8 {
        ram.put(16 + i, ram.load(2 * i as u32, 2));
    }
    for i in 0..4 {
        ram.put(24 + i, ram.load(4 * i as u32, 4));
    }
    ram.put(28, ram.load(n, 1));
    ram.put(29, ram.load(n, 2));
    ram.put(30, ram.load(n, 4));
    ram.put(31, ram.load(0xffff_ffff, 1));
    ram.put(32, ram.load(0xffff_fffe, 2));
    ram.put(33, ram.load(0xffff_fffc, 4));

    ram.store(32, 4, 0xaabb_ccdd);
    ram.store(35, 1, 0x1111);
    ram.store(37, 1, 0x1ef);
    ram.store(38, 1, 0x77);
    ram.store(40, 2, 0x1beef);
    ram.store(42, 2, 0x1122);
    ram.store(46, 2, 0x1234);
    ram.store(0, 4, 0xaabb_ccdd);

    ram.store(n - 8, 4, 0xcafe_f00d);
    ram.store(n - 12, 2, 0x1234);
    ram.store(n - 9, 1, 0x16b);
    ram.put(34, ram.load(n - 8, 4));
    ram.put(35, ram.load(n - 12, 2));
    ram.put(36, ram.load(n - 9, 1));

    ram.bytes.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
}

/// The probe kernel, dispatched once with `group` bound at group 0.
fn dispatch(gpu: &Arc<Gpu>, src: &Source, layout: &wgpu::BindGroupLayout, group: &wgpu::BindGroup) -> wgpu::CommandEncoder {
    let pipeline = src.compute_pipeline(&gpu.device, "main", &[layout]).unwrap_or_else(|e| panic!("{e}"));
    let mut enc = gpu.encoder("mem probe");
    {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("mem probe"), timestamp_writes: None });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc
}

fn storage_entry(count: Option<std::num::NonZeroU32>) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
        count,
    }
}

/// Memory after a probe run, `limit` words of it the guest's.
struct Probed {
    space: &'static str,
    words: Vec<u32>,
    limit: usize,
}

/// The probe over a plain word buffer: memory afterwards.
fn run_probe(gpu: &Arc<Gpu>, big: bool) -> Probed {
    let src = Source::new("mem probe")
        .define("MEM_BIG_ENDIAN", big as u32)
        .define("MEM_BUFFER_GROUP", 0)
        .define("MEM_BUFFER_BINDING", 0)
        .library(library::MEM)
        .library(library::MEM_BUFFER)
        .library(PROBE_BUF)
        .body(PROBE);
    let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("mem probe"), entries: &[storage_entry(None)] });
    let storage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
    let buf = gpu.buffer("mem probe", (TOTAL * 4) as u64, storage);
    gpu.write(&buf, 0, bytemuck::cast_slice(&image(TOTAL, TOTAL)));
    let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mem probe"),
        layout: &layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
    });
    gpu.submit(dispatch(gpu, &src, &layout, &group));
    let bytes = gpu.read_vec(&buf, &[(0, buf.size())]).unwrap_or_else(|e| panic!("{e}"));
    gpu.check().unwrap_or_else(|e| panic!("{e}"));
    Probed { space: "buffer", words: bytemuck::cast_slice(&bytes).to_vec(), limit: TOTAL }
}

/// The probe over imported host memory: memory afterwards, or None where the device cannot import.
/// Three import units cut in two make the last slice short. The guest's memory ends 16 words
/// before the import does, so an access the guard misses lands in memory the kernel may not touch.
fn run_probe_imported(gpu: &Arc<Gpu>, big: bool) -> Option<Probed> {
    let Some(h) = gpu.caps.host_import else {
        skip(&format!("{} cannot import host memory", gpu.caps.adapter));
        return None;
    };
    let (len, slice) = (3 * h.alignment, (2 * h.alignment).min(h.slice_bytes));
    let host = HostBuf::new(len as usize, h.alignment as usize);
    let total = len as usize / 4;
    let limit = total - 16;
    for (i, w) in image(total, limit).into_iter().enumerate() {
        host.set_word(i, w);
    }
    // SAFETY: `host` is declared before `imp`, so it outlives the import.
    let imp = unsafe { ImportedMemory::with_slice_bytes(gpu, "mem probe", host.ptr, len, slice) }.unwrap_or_else(|e| panic!("{e}"));
    let Some(imp) = imp else {
        skip(&format!("no coherent memory for host pointers on {}", gpu.caps));
        return None;
    };
    let mut src = Source::new("mem probe imported")
        .define("MEM_BIG_ENDIAN", big as u32)
        .define("MEM_IMPORTED_GROUP", 0)
        .define("MEM_IMPORTED_BINDING", 0)
        .library(library::MEM)
        .library(library::MEM_IMPORTED)
        .library(PROBE_IMP)
        .body(PROBE);
    for (name, value) in imp.defines() {
        src = src.define(name, if name == "MEM_BYTES" { limit as u32 * 4 } else { value });
    }
    let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("mem probe"), entries: &[imp.layout_entry(0)] });
    let group = imp.bind_group("mem probe", &layout, 0);
    let done = gpu.submit_host_visible(dispatch(gpu, &src, &layout, &group));
    gpu.wait(Some(done)).unwrap_or_else(|e| panic!("{e}"));
    gpu.check().unwrap_or_else(|e| panic!("{e}"));
    Some(Probed { space: "imported", words: host.words(), limit })
}

/// The probe in each space this device can run.
fn probes(gpu: &Arc<Gpu>, big: bool) -> Vec<Probed> {
    let mut all = vec![run_probe(gpu, big)];
    all.extend(run_probe_imported(gpu, big));
    all
}

#[test]
fn accessors_match_the_byte_array_model() {
    let Some(gpu) = super::gpu() else { return };
    for big in [false, true] {
        for Probed { space, words: got, limit } in probes(&gpu, big) {
            let want = reference(big, got.len(), limit);
            let bad: Vec<_> = (0..got.len()).filter(|&i| got[i] != want[i]).collect();
            for &i in bad.iter().take(8) {
                eprintln!("{space} big={big}: word {i} gpu {:08x} model {:08x}", got[i], want[i]);
            }
            assert!(bad.is_empty(), "{space} big={big}: {} words differ", bad.len());
        }
    }
}

/// Bytes 11 22 33 44 at addresses 0..3 and a store of 0xAABBCCDD at 0.
#[test]
fn fixed_vectors() {
    let Some(gpu) = super::gpu() else { return };
    for (big, load16, load32, stored) in [
        (false, [0x2211, 0x4433], 0x4433_2211, 0xaabb_ccdd),
        (true, [0x1122, 0x3344], 0x1122_3344, 0xddcc_bbaa),
    ] {
        for Probed { space, words: got, .. } in probes(&gpu, big) {
            let out = &got[DATA_WORDS..];
            assert_eq!(out[1], 0x22, "{space} big={big} load8(1)");
            assert_eq!(out[16], load16[0], "{space} big={big} load16(0)");
            assert_eq!(out[17], load16[1], "{space} big={big} load16(2)");
            assert_eq!(out[24], load32, "{space} big={big} load32(0)");
            assert_eq!(got[0], stored, "{space} big={big} store32(0) host word");
        }
    }
}

#[test]
fn out_of_range_loads_are_zero_and_stores_leave_the_sentinel() {
    let Some(gpu) = super::gpu() else { return };
    for big in [false, true] {
        for Probed { space, words: got, limit } in probes(&gpu, big) {
            assert_eq!(&got[DATA_WORDS + 28..DATA_WORDS + 34], &[0; 6], "{space} big={big}");
            assert_eq!(got[limit - 1], SENTINEL, "{space} big={big}");
        }
    }
}

fn composed(f: Fragment) -> String {
    Source::new("mem text")
        .define("MEM_BIG_ENDIAN", 0)
        .define("MEM_IMPORTED_GROUP", 0)
        .define("MEM_IMPORTED_BINDING", 0)
        .define("MEM_SLICE_SHIFT", 20)
        .define("MEM_SLICES", 4)
        .define("MEM_BYTES", 1 << 22)
        .define("MEM_BUFFER_GROUP", 1)
        .define("MEM_BUFFER_BINDING", 0)
        .library(library::MEM)
        .library(library::MEM_IMPORTED)
        .library(library::MEM_BUFFER)
        .body(f)
        .text()
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn every_fragment_resolves_its_includes() {
    let mem = composed(library::MEM);
    assert!(mem.contains("fn mem_extract16"));
    for (f, entry) in [(library::MEM_IMPORTED, "fn imp_load32"), (library::MEM_BUFFER, "fn buf_load32")] {
        let t = composed(f);
        assert_eq!(t.matches("fn mem_bswap32").count(), 1, "{}", f.name);
        assert!(t.contains(entry), "{}", f.name);
    }
}

#[test]
fn imported_memory_accessors_use_no_atomics() {
    for t in [library::MEM_IMPORTED.text, library::MEM.text] {
        assert!(!t.to_lowercase().contains("atomic"));
    }
    assert!(!composed(library::MEM_IMPORTED).to_lowercase().contains("atomic"));
}
