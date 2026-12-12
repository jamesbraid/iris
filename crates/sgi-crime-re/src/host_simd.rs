//! The ISA the JIT compiles for: the host's, unless the embedding emulator
//! installs a cap (iris's `IRIS_SIMD`).

#[cfg(feature = "jit")]
pub type IsaFn = fn(cranelift_codegen::settings::Builder) -> cranelift_codegen::isa::OwnedTargetIsa;

#[cfg(feature = "jit")]
static ISA: std::sync::OnceLock<IsaFn> = std::sync::OnceLock::new();

/// Build JIT targets with `f` instead of the plain host ISA. Before the first kernel compiles.
#[cfg(feature = "jit")]
pub fn set_jit_isa(f: IsaFn) {
    let _ = ISA.set(f);
}

#[cfg(feature = "jit")]
pub(crate) fn jit_isa(flags: cranelift_codegen::settings::Builder) -> cranelift_codegen::isa::OwnedTargetIsa {
    match ISA.get() {
        Some(f) => f(flags),
        None => cranelift_native::builder()
            .expect("host ISA not supported")
            .finish(cranelift_codegen::settings::Flags::new(flags))
            .expect("Cranelift target"),
    }
}
