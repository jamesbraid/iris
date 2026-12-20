//! The files of `src/dev/kona` the engine is made of, in place: the host
//! interface front end, the token layer and what it drives. The board
//! (`mod.rs`: the thread, the ring, the bus) and its tests stay with iris.

#[path = "../../../../iris-kona/src/defs.rs"]
pub mod defs;
#[path = "../../../../iris-kona/src/dma.rs"]
pub mod dma;
#[path = "../../../../iris-kona/src/flash.rs"]
pub mod flash;
#[path = "../../../../iris-kona/src/frame.rs"]
pub mod frame;
#[path = "../../../../iris-kona/src/front.rs"]
pub mod front;
#[path = "../../../../iris-kona/src/handle.rs"]
pub mod handle;
#[path = "../../../../iris-kona/src/ident.rs"]
pub mod ident;
#[path = "../../../../iris-kona/src/job.rs"]
pub mod job;
#[path = "../../../../iris-kona/src/pipe.rs"]
pub mod pipe;
#[path = "../../../../iris-kona/src/regs.rs"]
pub mod regs;
#[path = "../../../../iris-kona/src/stream.rs"]
pub mod stream;
#[path = "../../../../iris-kona/src/tables.rs"]
pub mod tables;
#[path = "../../../../iris-kona/src/back/mod.rs"]
pub mod back;

pub mod api;
pub mod engine;
pub mod rig;

// What iris's `snapshot` manifest names, as iris's `mod.rs` re-exports it.
pub use back::snapshot::KonaChunk;
