//! Code memory for macOS's hardened runtime, which runs only `MAP_JIT` pages.
//! The compiler thread is writable from an allocation to `finalize`; draw threads stay executable.

use std::io;
use std::ptr;

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
use cranelift_module::ModuleResult;

const CHUNK: usize = 1 << 20;
const PAGE: usize = 16 << 10;

#[cfg(target_arch = "aarch64")]
extern "C" {
    fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
}

pub struct MapJitProvider {
    data: SystemMemoryProvider,
    next: *mut u8,
    left: usize,
    dirty: Vec<(*mut u8, usize)>,
}

// SAFETY: the mappings are only reached through the module that owns this.
unsafe impl Send for MapJitProvider {}

fn write_protect(on: bool) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: affects the calling thread's view of `MAP_JIT` pages only.
    unsafe {
        libc::pthread_jit_write_protect_np(on as libc::c_int)
    };
    #[cfg(not(target_arch = "aarch64"))]
    let _ = on;
}

impl MapJitProvider {
    pub fn new() -> Self {
        MapJitProvider { data: SystemMemoryProvider::new(), next: ptr::null_mut(), left: 0, dirty: Vec::new() }
    }

    fn code(&mut self, size: usize, align: usize) -> io::Result<*mut u8> {
        let pad = (self.next as usize).wrapping_neg() & (align - 1);
        if self.next.is_null() || pad + size > self.left {
            let len = (size + align).max(CHUNK).next_multiple_of(PAGE);
            let prot = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
            // SAFETY: a fresh anonymous mapping; it is never unmapped.
            let p = unsafe { libc::mmap(ptr::null_mut(), len, prot, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT, -1, 0) };
            if p == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            (self.next, self.left) = (p.cast(), len);
            return self.code(size, align);
        }
        // SAFETY: inside the chunk, as `pad + size <= left`.
        let at = unsafe { self.next.add(pad) };
        self.next = unsafe { at.add(size) };
        self.left -= pad + size;
        self.dirty.push((at, size));
        Ok(at)
    }
}

impl JITMemoryProvider for MapJitProvider {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        if !matches!(kind, JITMemoryKind::Executable) {
            return self.data.allocate(size, align, kind);
        }
        // Toggling without a `MAP_JIT` mapping (or the entitlement) traps, so map first.
        let at = self.code(size, align as usize)?;
        write_protect(false);
        Ok(at)
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        #[cfg(target_arch = "aarch64")]
        for &(p, len) in &self.dirty {
            // SAFETY: a range this provider mapped.
            unsafe { sys_icache_invalidate(p.cast(), len) };
        }
        self.dirty.clear();
        write_protect(true);
        self.data.finalize(branch_protection)
    }

    /// The code stays mapped: kernels already handed out stay valid.
    unsafe fn free_memory(&mut self) {
        // SAFETY: forwarded to the caller's contract.
        unsafe { self.data.free_memory() }
    }
}
