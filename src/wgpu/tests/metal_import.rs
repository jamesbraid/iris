//! Metal no-copy import: host memory becomes a storage buffer in place, and the host and a kernel
//! see each other's stores. macOS only; `--nocapture` prints the adapter and limits.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLBuffer, MTLDevice, MTLResourceOptions};

use super::super::device::set_bind_group;
use super::super::shader::Source;
use super::{skip, Fragment, Gpu, GpuOptions};

const KEY: u32 = 0xA5A5_A5A5;
const MIB: usize = 1 << 20;

const KERNEL: Fragment = Fragment::new(
    "metal_import_kernel.wgsl",
    "@group(0) @binding(0) var<storage, read_write> m: array<u32>;
@compute @workgroup_size(64) fn xor_all(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < arrayLength(&m) { m[id.x] = m[id.x] ^ 0xA5A5A5A5u; }
}
@compute @workgroup_size(1) fn swap_ends() {
    let n = arrayLength(&m);
    let a = m[0u];
    let b = m[n - 1u];
    m[0u] = b ^ 0xA5A5A5A5u;
    m[n - 1u] = a ^ 0xA5A5A5A5u;
}
",
);

/// An anonymous mapping, as guest RAM is: page-aligned, and its pages arrive on first touch.
struct Mapping {
    ptr: *mut u8,
    len: usize,
}

impl Mapping {
    fn new(len: usize) -> Mapping {
        // SAFETY: an anonymous private mapping; the result is checked.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_ANON | libc::MAP_PRIVATE, -1, 0) };
        assert_ne!(p, libc::MAP_FAILED, "mmap of {len:#x} bytes");
        Mapping { ptr: p.cast(), len }
    }

    fn word(&self, i: usize) -> u32 {
        assert!(i * 4 < self.len);
        // SAFETY: in range, and the mapping is live.
        unsafe { (self.ptr as *const u32).add(i).read_volatile() }
    }

    fn set_word(&self, i: usize, v: u32) {
        assert!(i * 4 < self.len);
        // SAFETY: in range, and the mapping is live.
        unsafe { (self.ptr as *mut u32).add(i).write_volatile(v) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: mapped by `new`, and the test waits for the GPU first.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// Metal's own buffer over `len` bytes at `ptr`, or None where it refuses.
///
/// # Safety
/// `ptr..ptr + len` stays mapped, and is not remapped (MAP_FIXED, mremap), until the buffer is gone
/// and the GPU is idle.
unsafe fn no_copy(device: &ProtocolObject<dyn MTLDevice>, ptr: *mut u8, len: usize) -> Option<Retained<ProtocolObject<dyn MTLBuffer>>> {
    device.newBufferWithBytesNoCopy_length_options_deallocator(NonNull::new(ptr.cast::<c_void>())?, len, MTLResourceOptions::StorageModeShared, None)
}

/// One storage binding over `raw`, which wgpu takes over.
fn wrap(gpu: &Gpu, raw: Retained<ProtocolObject<dyn MTLBuffer>>, len: usize) -> wgpu::Buffer {
    // SAFETY: `raw` is a live buffer of `len` bytes made on this device.
    unsafe {
        gpu.device.create_buffer_from_hal::<wgpu::hal::api::Metal>(
            wgpu::hal::metal::Device::buffer_from_raw(raw, len as u64),
            &wgpu::BufferDescriptor { label: Some("metal import"), size: len as u64, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false },
        )
    }
}

fn run(gpu: &Gpu, buffer: &wgpu::Buffer, entry: &str, groups: u32) {
    let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("metal import"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }],
    });
    let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("metal import"),
        layout: &layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
    });
    let pipeline = Source::new("metal import").body(KERNEL).compute_pipeline(&gpu.device, entry, &[&layout]).unwrap_or_else(|e| panic!("{e}"));
    let mut encoder = gpu.encoder("metal import");
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        set_bind_group(&mut pass, 0, &group);
        pass.dispatch_workgroups(groups, 1, 1);
    }
    let index = gpu.submit_host_visible(encoder);
    gpu.wait(Some(index)).unwrap();
    gpu.check().unwrap();
}

/// Destroy the buffer and let the GPU finish with it, before its memory is unmapped.
fn release(gpu: &Gpu, buffer: wgpu::Buffer) {
    buffer.destroy();
    gpu.wait(None).unwrap();
}

fn seed(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x9E37_79B1)
}

/// A Metal GPU with unified memory, or None after printing why the test is skipped.
fn metal_gpu() -> Option<(Arc<Gpu>, Retained<ProtocolObject<dyn MTLDevice>>, usize)> {
    let options = GpuOptions { backend: "metal".into(), ..GpuOptions::default() };
    let gpu: Arc<Gpu> = match Gpu::new(&options, Box::new(|_| {})) {
        Ok(g) => g,
        Err(e) => {
            skip(&format!("no Metal GPU: {e}"));
            return None;
        }
    };
    // SAFETY: only reads the device's properties.
    let raw_device = unsafe { gpu.device.as_hal::<wgpu::hal::api::Metal>() }.expect("a Metal device").raw_device().clone();
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    eprintln!(
        "metal import: {} page {page:#x} unified {} maxBufferLength {:#x} wgpu max_buffer {:#x} max_storage_binding {:#x}",
        gpu.caps, raw_device.hasUnifiedMemory(), raw_device.maxBufferLength(), gpu.caps.max_buffer, gpu.caps.max_storage_binding
    );
    if !raw_device.hasUnifiedMemory() {
        skip("the Metal device has no unified memory, so a shared no-copy buffer is not the host's memory");
        return None;
    }
    Some((gpu, raw_device, page))
}

#[test]
fn page_aligned_host_memory_imports_without_a_copy() {
    let Some((gpu, raw_device, page)) = metal_gpu() else { return };
    let len = 4 * MIB;
    let words = len / 4;
    let mem = Mapping::new(len);
    assert_eq!(mem.ptr as usize % page, 0);
    for i in 0..words {
        mem.set_word(i, seed(i));
    }

    // SAFETY: `mem` is declared first, so it outlives the buffer, which `release` ends.
    let raw = unsafe { no_copy(&raw_device, mem.ptr, len) }.expect("Metal refused a page-aligned, page-multiple region");
    assert_eq!(raw.contents().as_ptr().cast::<u8>(), mem.ptr, "the buffer is a copy, not the host's memory");
    assert_eq!(raw.length(), len);
    let buffer = wrap(&gpu, raw, len);

    // The kernel sees the host's stores, and the host sees the kernel's.
    run(&gpu, &buffer, "xor_all", (words / 64) as u32);
    for i in 0..words {
        assert_eq!(mem.word(i), seed(i) ^ KEY, "word {i} after the first dispatch");
    }

    // The import is a window, not a snapshot: a later host store reaches the next dispatch.
    mem.set_word(7, 0xDEAD_BEEF);
    mem.set_word(words - 1, 0x0BAD_F00D);
    run(&gpu, &buffer, "xor_all", (words / 64) as u32);
    for i in 0..words {
        let want = match i {
            7 => 0xDEAD_BEEF ^ KEY,
            _ if i == words - 1 => 0x0BAD_F00D ^ KEY,
            _ => seed(i),
        };
        assert_eq!(mem.word(i), want, "word {i} after the second dispatch");
    }
    release(&gpu, buffer);

    // A larger region: the kernel touches only its two ends.
    let big = (1usize << 30).min(gpu.caps.max_storage_binding as usize).min(gpu.caps.max_buffer as usize) / page * page;
    assert_eq!(big, 1 << 30, "this Metal device cannot bind 1 GiB: {:#x} / {:#x}", gpu.caps.max_storage_binding, gpu.caps.max_buffer);
    {
        let mem = Mapping::new(big);
        mem.set_word(0, 0x1234_5678);
        mem.set_word(big / 4 - 1, 0x9ABC_DEF0);
        // SAFETY: as above.
        let raw = unsafe { no_copy(&raw_device, mem.ptr, big) }.unwrap_or_else(|| panic!("Metal refused {big:#x} bytes"));
        let buffer = wrap(&gpu, raw, big);
        run(&gpu, &buffer, "swap_ends", 1);
        assert_eq!(mem.word(0), 0x9ABC_DEF0 ^ KEY);
        assert_eq!(mem.word(big / 4 - 1), 0x1234_5678 ^ KEY);
        release(&gpu, buffer);
        eprintln!("metal import: {big:#x} bytes imported and written at both ends");
    }
}

/// Metal documents a page-aligned pointer and a page-multiple length, but takes these in place.
#[test]
#[ignore = "pins macOS 15.8 laxness about alignment that the importer must not rely on"]
fn unaligned_regions_are_accepted_in_place() {
    let Some((gpu, raw_device, page)) = metal_gpu() else { return };
    let len = 4 * MIB;
    let mem = Mapping::new(len);
    // (offset, length): the 4-byte-aligned ones also run a kernel, as a storage buffer needs word alignment.
    let cases = [(1, len - page), (4, len - page), (0x1000, len - page), (0, len - 0x1000), (0, len - 4)];
    for (off, l) in cases {
        for i in 0..len / 4 {
            mem.set_word(i, seed(i));
        }
        // SAFETY: inside the mapping, which outlives the buffer.
        let want = unsafe { mem.ptr.add(off) };
        // SAFETY: as above; the buffer is released before the next case.
        let raw = unsafe { no_copy(&raw_device, want, l) }.unwrap_or_else(|| panic!("Metal refused offset {off:#x} length {l:#x}"));
        assert_eq!(raw.contents().as_ptr().cast::<u8>(), want, "offset {off:#x} length {l:#x} was copied");
        assert_eq!(raw.length(), l);
        if off % 4 == 0 {
            let buffer = wrap(&gpu, raw, l);
            run(&gpu, &buffer, "xor_all", l.div_ceil(4).div_ceil(64) as u32);
            release(&gpu, buffer);
            let (first, end) = (off / 4, (off + l) / 4);
            assert_eq!(mem.word(first), seed(first) ^ KEY, "offset {off:#x}: first word");
            assert_eq!(mem.word(end - 1), seed(end - 1) ^ KEY, "offset {off:#x}: last word");
            if first > 0 {
                assert_eq!(mem.word(first - 1), seed(first - 1), "offset {off:#x}: word before the region");
            }
            if end < len / 4 {
                assert_eq!(mem.word(end), seed(end), "offset {off:#x}: word after the region");
            }
        }
    }
}
