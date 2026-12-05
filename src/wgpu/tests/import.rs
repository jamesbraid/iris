//! Imported host memory end to end: kernels store and load whole words in
//! a host buffer across several buffer slices, and the CPU reads the
//! result straight from that buffer. They skip where the adapter cannot
//! import host memory (`IRIS_REQUIRE_GPU=1` makes that a failure).
//! `SGI_GPU_TEST_SOFTWARE=1` runs them on the software adapter.

use std::sync::Arc;
use std::time::Instant;

use super::super::device::set_bind_group;
use super::super::shader::Source;
use super::super::{library, ImportedMemory};
use super::{
    bbox, compare, triangle, ArchShaders, Batch, BatchPipelines, Board, Fragment, Full, Gpu, GpuOptions,
    skip, HostBuf, Lcg, Rec, RecWgsl, Reference, Slot, TileGrid, FLAT,
};

const SEED_STEP: u32 = 0x9E37_79B1;
const K: u32 = 0x5BD1_E995;

// Words with i % 3 == 1 are stored, == 2 copy the untouched word after
// them, == 0 are never touched. `copy` moves word 0 into the last word.
const KERNEL: Fragment = Fragment::new(
    "import_kernel.wgsl",
    "#include \"mem_imported.wgsl\"
const KEY: u32 = 0x5BD1E995u;
fn store_value(i: u32) -> u32 { return (i * 0x85EBCA6Bu) ^ 0xC2B2AE35u; }
@compute @workgroup_size(64) fn stores(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    let a = i * 4u;
    if a >= MEM_BYTES { return; }
    let k = i % 3u;
    if k == 1u { imp_store32(a, store_value(i)); }
    if k == 2u { imp_store32(a, imp_load32(a + 4u) ^ KEY); }
}
@compute @workgroup_size(1) fn copy() { imp_store32(MEM_BYTES - 4u, imp_load32(0u)); }
",
);

fn open(host_import: bool) -> Option<Arc<Gpu>> {
    let options = GpuOptions {
        backend: "vulkan".into(),
        software: std::env::var_os("SGI_GPU_TEST_SOFTWARE").is_some_and(|v| v == "1"),
        host_import,
        ..GpuOptions::default()
    };
    match Gpu::new(&options, Box::new(|_| {})) {
        Ok(g) => Some(g),
        Err(e) => {
            skip(&format!("no GPU: {e}"));
            None
        }
    }
}

fn import_gpu() -> Option<Arc<Gpu>> {
    let gpu = open(true)?;
    if gpu.caps.host_import.is_none() {
        skip(&format!("{} cannot import host memory", gpu.caps.adapter));
        return None;
    }
    Some(gpu)
}

/// A host buffer imported in `slice`-byte slices, and a bind group of it.
pub(super) struct Rig {
    // Declared before `buf` so the GPU buffers go first.
    pub(super) imported: ImportedMemory,
    pub(super) layout: wgpu::BindGroupLayout,
    pub(super) group: wgpu::BindGroup,
    pub(super) buf: HostBuf,
    pub(super) gpu: Arc<Gpu>,
}

impl Rig {
    pub(super) fn new(len: usize, slice: u64) -> Option<Rig> {
        let gpu = import_gpu()?;
        let hi = gpu.caps.host_import.unwrap();
        let slice = slice.max(hi.alignment).min(hi.slice_bytes);
        let len = len.div_ceil(slice as usize) * slice as usize;
        let buf = HostBuf::new(len, (hi.alignment as usize).max(4096));
        let imported = match unsafe { ImportedMemory::with_slice_bytes(&gpu, "import test", buf.ptr, len as u64, slice) } {
            Ok(Some(m)) => m,
            Ok(None) => {
                skip(&format!("{len} bytes in {slice}-byte slices do not import on {}", gpu.caps.adapter));
                return None;
            }
            Err(e) => panic!("import: {e}"),
        };
        assert!(imported.slice_count() > 1, "one slice cannot show a slice crossing");
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("import test"),
            entries: &[imported.layout_entry(0)],
        });
        let group = imported.bind_group("import test", &layout, 0);
        Some(Rig { imported, layout, group, buf, gpu })
    }

    fn kernel(&self, be: bool) -> Source {
        self.kernel_with(be, KERNEL)
    }

    pub(super) fn kernel_with(&self, be: bool, body: Fragment) -> Source {
        let mut s = Source::new("import test")
            .define("MEM_BIG_ENDIAN", be as u32)
            .define("MEM_IMPORTED_GROUP", 0)
            .define("MEM_IMPORTED_BINDING", 0)
            .library(library::MEM)
            .library(library::MEM_IMPORTED)
            .body(body);
        for (name, value) in self.imported.defines() {
            s = s.define(name, value);
        }
        s
    }

    /// Run `entry` over `groups` workgroups and wait, as a host-visible submission.
    fn run(&self, entry: &str, be: bool, groups: u32) {
        let pipeline = self
            .kernel(be)
            .compute_pipeline(&self.gpu.device, entry, &[&self.layout])
            .unwrap_or_else(|e| panic!("{e}"));
        self.dispatch(&pipeline, groups);
    }

    pub(super) fn dispatch(&self, pipeline: &wgpu::ComputePipeline, groups: u32) {
        let mut encoder = self.gpu.encoder("import test");
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(pipeline);
            set_bind_group(&mut pass, 0, &self.group);
            pass.dispatch_workgroups(groups, 1, 1);
        }
        let index = self.gpu.submit_host_visible(encoder);
        self.gpu.wait(Some(index)).unwrap();
    }
}

fn seed(i: usize) -> u32 {
    (i as u32).wrapping_mul(SEED_STEP)
}

fn model(be: bool, words: usize) -> Vec<u32> {
    let sw = |v: u32| if be { v.swap_bytes() } else { v };
    let f = |i: u32| i.wrapping_mul(0x85EB_CA6B) ^ 0xC2B2_AE35;
    (0..words)
        .map(|i| match i % 3 {
            1 => sw(f(i as u32)),
            2 => sw(sw(seed(i + 1)) ^ K),
            _ => seed(i),
        })
        .collect()
}

fn bad_words(actual: &[u32], expected: &[u32], what: &str) -> usize {
    assert_eq!(actual.len(), expected.len(), "{what}: lengths");
    let mut bad = 0;
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        if a != e {
            if bad < 8 {
                eprintln!("{what}: word {i} host {a:08x} model {e:08x}");
            }
            bad += 1;
        }
    }
    bad
}

fn seeded(rig: &Rig) {
    for i in 0..rig.buf.layout.size() / 4 {
        rig.buf.set_word(i, seed(i));
    }
}

fn groups_for(rig: &Rig) -> u32 {
    (rig.buf.layout.size() as u32 / 4).div_ceil(64)
}

#[test]
fn a_kernel_stores_whole_words_across_every_slice() {
    let Some(rig) = Rig::new(4 << 20, 1 << 20) else { return };
    let words = rig.buf.layout.size() / 4;
    let mut outputs = Vec::new();
    for be in [false, true] {
        seeded(&rig);
        rig.run("stores", be, groups_for(&rig));
        let out = rig.buf.words();
        // Untouched words keep their seed: wgpu must not clear imported memory.
        let untouched = (0..words).step_by(3).filter(|&i| out[i] != seed(i)).count();
        let wrong = bad_words(&out, &model(be, words), &format!("be={be}"));
        eprintln!("be={be}: {words} words, {wrong} wrong, {untouched} seed words altered");
        assert_eq!(untouched, 0, "be={be}: {untouched} untouched words changed");
        assert_eq!(wrong, 0);
        outputs.push(out);
    }
    assert_ne!(outputs[0], outputs[1], "the byte order must change what is stored");
    rig.gpu.check().unwrap();
}

#[test]
fn the_host_and_the_gpu_see_each_others_stores() {
    let Some(rig) = Rig::new(256 << 10, 64 << 10) else { return };
    let pipeline = rig
        .kernel(false)
        .compute_pipeline(&rig.gpu.device, "copy", &[&rig.layout])
        .unwrap_or_else(|e| panic!("{e}"));
    let last = rig.buf.layout.size() / 4 - 1;
    rig.buf.set_word(0, 0x1234_5678);
    rig.dispatch(&pipeline, 1);
    assert_eq!(rig.buf.word(last), 0x1234_5678);
    rig.buf.set_word(0, 0x9ABC_DEF0);
    rig.dispatch(&pipeline, 1);
    assert_eq!(rig.buf.word(last), 0x9ABC_DEF0);
}

#[test]
fn a_wrong_expectation_is_reported() {
    let Some(rig) = Rig::new(256 << 10, 64 << 10) else { return };
    let words = rig.buf.layout.size() / 4;
    seeded(&rig);
    rig.run("stores", false, groups_for(&rig));
    let out = rig.buf.words();
    let mut expected = model(false, words);
    assert_eq!(bad_words(&out, &expected, "control"), 0);
    expected[words / 2] ^= 1 << 17;
    assert_eq!(bad_words(&out, &expected, "control"), 1);
}

#[test]
fn flat_triangles_on_imported_memory_match_the_reference() {
    let (width, height) = (320u32, 200u32);
    let stride = (width + 15) & !15;
    let Some(rig) = Rig::new((stride * height * 4) as usize, 64 << 10) else { return };
    let mut defines = vec![
        ("MEM_BIG_ENDIAN", 0),
        ("MEM_IMPORTED_GROUP", 2),
        ("MEM_IMPORTED_BINDING", 0),
        ("WIDTH", width),
        ("HEIGHT", height),
        ("STRIDE", stride),
    ];
    defines.extend(rig.imported.defines());
    let vram = Fragment::new("flat_vram.wgsl", include_str!("flat_vram_imported.wgsl"));
    let pipelines = BatchPipelines::new(
        &rig.gpu,
        &ArchShaders {
            label: "flat imported",
            raster: &[FLAT],
            bin_accept: None,
            library: &[vram, library::MEM, library::MEM_IMPORTED],
            defines: &defines,
            layouts: &[&rig.layout],
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let mut batch: Batch<RecWgsl, Slot> = Batch::new(&rig.gpu, &pipelines, TileGrid::new(width, height), 64);
    batch.set_host_visible_writes(true);
    let mut reference = Reference { plane: vec![0; (stride * height) as usize], width, height, stride };
    let mut rng = Lcg(11);
    let masks = [0xffff_ffff, 0x00ff_ffff, 0xff00_ff00, 0x0000_00ff];
    for b in 0..8 {
        let slots: Vec<u32> = masks.iter().map(|&mask| batch.slot(Slot { mask, pad: [0; 3] }).unwrap()).collect();
        for _ in 0..400 {
            let mut r = triangle(&mut rng, width, height, 16 * if b % 4 == 3 { 100 } else { 12 });
            let s = (rng.next() % 4) as usize;
            r.slot = slots[s];
            let (x0, y0, x1, y1) = bbox(&r);
            match batch.prim(r.wgsl(), x0, y0, x1, y1) {
                Ok(_) => reference.draw(&r, masks[s]),
                Err(Full) => panic!("batch full"),
            }
        }
        let index = batch.flush(&pipelines, &[&rig.group]).expect("a batch with primitives submits");
        rig.gpu.wait(Some(index)).unwrap();
        compare(&rig.buf.words(), &reference, &format!("after batch {b}"));
    }
    rig.gpu.check().unwrap();
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
#[ignore = "measurement: prints one line"]
fn import_one_gib_timing() {
    let Some(gpu) = import_gpu() else { return };
    let hi = gpu.caps.host_import.unwrap();
    let len = 1usize << 30;
    // Untouched, so the time is the import, not the page faults.
    let buf = HostBuf::new(len, (hi.alignment as usize).max(4096));
    let start = Instant::now();
    let imported = unsafe { ImportedMemory::new(&gpu, "1 GiB", buf.ptr, len as u64) };
    let took = start.elapsed();
    match imported {
        Ok(Some(m)) => println!("import_one_gib_timing: {} 1 GiB in {} slices of {} bytes: {took:?}", gpu.caps.adapter, m.slice_count(), m.slice_bytes()),
        Ok(None) => println!("import_one_gib_timing: {} cannot import 1 GiB ({took:?})", gpu.caps.adapter),
        Err(e) => panic!("import: {e}"),
    }
}

#[test]
#[ignore = "measurement: prints one line"]
fn batch_throughput_with_and_without_import_features() {
    const RUNS: usize = 20;
    const BATCHES: usize = 8;
    const PER_BATCH: usize = 1000;
    let (width, height) = (640u32, 480u32);
    let (Some(on), Some(off)) = (open(true), open(false)) else { return };
    let masks = [0xffff_ffff, 0x00ff_ffff, 0xff00_ff00, 0x0000_00ff];
    let mut rng = Lcg(5);
    let recs: Vec<Rec> = (0..BATCHES * PER_BATCH).map(|_| triangle(&mut rng, width, height, 16 * 12)).collect();
    let mut boards = [Board::new(on, width, height), Board::new(off, width, height)];
    let mut rates: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
    // Run 0 warms the pipelines and is dropped.
    for run in 0..=RUNS {
        for (board, rates) in boards.iter_mut().zip(rates.iter_mut()) {
            let start = Instant::now();
            for chunk in recs.chunks(PER_BATCH) {
                let slots: Vec<u32> = masks.iter().map(|&mask| board.batch.slot(Slot { mask, pad: [0; 3] }).unwrap()).collect();
                for (n, r) in chunk.iter().enumerate() {
                    let mut r = *r;
                    r.slot = slots[n % 4];
                    let (x0, y0, x1, y1) = bbox(&r);
                    board.batch.prim(r.wgsl(), x0, y0, x1, y1).unwrap();
                }
                let index = board.batch.flush(&board.pipelines, &[&board.vram_group]).unwrap();
                board.gpu.wait(Some(index)).unwrap();
            }
            if run > 0 {
                rates.push((BATCHES * PER_BATCH) as f64 / start.elapsed().as_secs_f64());
            }
        }
    }
    let [mut on_rates, mut off_rates] = rates;
    let line = |name: &str, v: &mut Vec<f64>| {
        let m = median(v);
        format!("{name} {m:.0} prims/s (min {:.0}, max {:.0})", v[0], v[v.len() - 1])
    };
    let on_line = line("host_import on", &mut on_rates);
    let off_line = line("off", &mut off_rates);
    println!("batch_throughput: {} {RUNS} interleaved runs: {on_line}; {off_line}", boards[0].gpu.caps.adapter);
}
