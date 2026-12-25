//! Code memory on macOS: one `MAP_JIT` region, all that an app with only the
//! `allow-jit` entitlement may have and run unsigned code from.

use std::io;
use std::sync::Mutex;

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
use cranelift_module::ModuleResult;

/// The region's size: address space, backed only where code is written.
const REGION: usize = 64 << 20;

/// The process's region, once mapped, and how much of it is taken. Code is
/// never freed.
static CODE: Mutex<Option<(usize, usize)>> = Mutex::new(None);

extern "C" {
    fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
}

/// Make `MAP_JIT` memory executable or writable for this thread. Intel Macs
/// have no such switch, and before macOS 11 no such function.
fn protect(executable: bool) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: changes only what this thread may do with `MAP_JIT` memory.
    unsafe {
        libc::pthread_jit_write_protect_np(executable as libc::c_int)
    };
    #[cfg(not(target_arch = "aarch64"))]
    let _ = executable;
}

pub struct MapJit {
    data: SystemMemoryProvider,
    /// Code written since the last `finalize`: address and length.
    written: Vec<(usize, usize)>,
}

impl MapJit {
    pub fn new() -> Self {
        MapJit { data: SystemMemoryProvider::new(), written: Vec::new() }
    }

    fn code(&mut self, size: usize, align: usize) -> io::Result<*mut u8> {
        let mut code = CODE.lock().unwrap();
        let (base, used) = match *code {
            Some(c) => c,
            None => {
                let prot = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
                let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT;
                // SAFETY: a new anonymous mapping, never unmapped.
                let p = unsafe { libc::mmap(std::ptr::null_mut(), REGION, prot, flags, -1, 0) };
                if p == libc::MAP_FAILED {
                    return Err(io::Error::last_os_error());
                }
                (p as usize, 0)
            }
        };
        let at = (base + used).next_multiple_of(align);
        let end = at + size - base;
        if end > REGION {
            return Err(io::Error::new(io::ErrorKind::OutOfMemory, "the MAP_JIT region is full"));
        }
        *code = Some((base, end));
        self.written.push((at, size));
        Ok(at as *mut u8)
    }
}

impl JITMemoryProvider for MapJit {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        if !matches!(kind, JITMemoryKind::Executable) {
            return self.data.allocate(size, align, kind);
        }
        let at = self.code(size, align as usize)?;
        // This thread runs no compiled code before `finalize`.
        protect(false);
        Ok(at)
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        if !self.written.is_empty() {
            protect(true);
        }
        for (at, len) in self.written.drain(..) {
            // SAFETY: code this provider handed out.
            unsafe { sys_icache_invalidate(at as *mut libc::c_void, len) };
        }
        self.data.finalize(branch_protection)
    }

    unsafe fn free_memory(&mut self) {
        // SAFETY: the caller's. The code stays, as the region is shared.
        unsafe { self.data.free_memory() }
    }
}
