# idle-detect

An emulated processor that waits in a loop costs a host core. This crate decides whether a
processor is in a loop that does nothing until memory or an interrupt changes, so the emulator
can park it. `no_std` with `alloc`, no dependencies, never sleeps, spawns or locks, and
allocates only when an engine is built.

[SPEC.md](SPEC.md) is the interface: the calls an emulator makes and in what order, what the
machine must supply, the guarantees and non-guarantees, the refusal reasons and the API tables.
The Rust API is `src/lib.rs`; the C interface is `include/idle_detect.h` (feature `ffi`).

## How the proof works

`Engine::prove` runs one pass of the loop from the anchor on a small MIPS integer interpreter,
reading memory through `Policy::word` and writing nothing. It parks when the pass comes back
to the anchor with every register it read before writing unchanged, HI and LO unchanged, and
every byte it stored holding what memory held before (or restored, on the processor's own
stack). Everything it cannot judge is a refusal with a reason.

A stock kernel's idle pass does more than poll: it masks interrupts through Status, takes and
releases locks with LL/SC and bumps statistics. Status toggles and LL/SC pairs are accepted
always; two opt-in rules (`Config::transient_stores`, `Config::counters`) let a pass restore
words outside the stack and leave counters nothing depends on. [STOCK-IDLE.md](STOCK-IDLE.md)
has what Linux's pass does, the argument that the rules are sound and what they cost.

## Tests

`cargo nextest run -p idle-detect` runs the proof on synthetic loops, including an idle loop
shaped like the ones IRIX shows (kernel code polling ten lines with two idempotent stack
stores), and the interpreter against values worked out from the MIPS manual. No guest code is
in the tree.

- `tests/fuzz.rs` runs random loops on a separate, smaller simulator (`tests/common/sim.rs`)
  and replays every park through an oracle that knows nothing of the proof: three passes in a
  row must run the same instructions, hit no hazard, leave memory as it was and read only
  listed inputs. `cargo test --release -p idle-detect --test fuzz -- --ignored` runs a million
  loops; `FUZZ_CASES=N` sets the count.
- `tests/mutation.rs` (feature `mutate`) weakens each refusal in turn and checks that the case
  table or the fuzz fails.
- `tests/stock.rs` has the stock-kernel rules on loops shaped like Linux's pass: each accepted
  form, each refused form and its reason, and a capture of such a loop (from the simulator, in
  the idle-trace format) replayed through the engine.
- `examples/replay_trace.rs` runs the engine on a real idle-trace capture
  (`cargo run --release -p idle-detect --example replay_trace -- TRACE`).
- `tools/mutate` changes the interpreter's source one line at a time (arithmetic, branches,
  link values, alignment, the stack window, the closure, Status, LL/SC, the counter tracking,
  the back-off) and fails if any leaves the tests green. It takes a while, so it is not part of
  `nextest`.
- `tests/surface.rs`, `tools/check-header` and `tests/c_abi.rs` hold the public surface to
  SPEC.md; the last also builds the static library and runs `c-test/c_test.c` (needs `cc`).
