//! The host ISA for the mounted IMPACT JIT: iris's `host_simd` also caps x86
//! features with `IRIS_SIMD`, which this crate does not carry.

#[cfg(feature = "gr4-jit")]
pub fn jit_isa(flags: cranelift_codegen::settings::Builder) -> cranelift_codegen::isa::OwnedTargetIsa {
    cranelift_native::builder()
        .expect("host ISA not supported")
        .finish(cranelift_codegen::settings::Flags::new(flags))
        .expect("Cranelift target")
}
