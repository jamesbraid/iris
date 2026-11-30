# idle-detect: specification

An emulated processor that waits in a loop for an interrupt costs a host core. This library
decides, from the processor's own registers and a read-only view of its memory, whether it is
in a loop that does nothing until memory or an interrupt changes, so the emulator can park
(halt) it and wake it when something changes. It never sleeps, spawns a thread, locks or reads
a clock. It parks nothing itself: it answers, and the emulator acts.

This file is the interface. The Rust API, the C header (`include/idle_detect.h`) and the tests
are checked against it (see [How the surface is checked](#how-the-surface-is-checked)). Every
name below except the crate name `idle-detect` is a working name awaiting the owner's approval.

## Guest assumptions

- A big-endian MIPS processor in 64-bit mode. The proof interprets the MIPS III integer
  instruction set (loads and stores, ALU, shifts, multiply and divide, branches and jumps with
  their delay slots, `SYNC`) and three MIPS IV instructions, `MOVZ`, `MOVN` and `PREF`.
  Everything else is refused, not guessed:
  CP0, TLB, `ERET`, `WAIT`, `CACHE`, `LL`/`SC`, floating point, traps, `SYSCALL`/`BREAK`,
  arithmetic overflow, unaligned halves (`LWL` and friends), misaligned addresses, unknown
  opcodes.
- A 32-bit operation (`ADD`, `SLL` and the like) uses the low 32 bits of its operands. The
  manual leaves the result undefined if an operand is not a sign-extended 32-bit value, so a
  loop that depends on one is proved with one answer where another processor model may give
  another. Register zero reads as zero whatever the caller passes.
- Only memory and interrupts end a wait. Reading the clock or any CP0 register is a refusal,
  so a loop that polls the time never parks.

## What the emulator calls, in order

One engine per processor (`Engine::new(Config)`), used by one thread at a time.

1. **Nominate** at each external interrupt: `nominate(policy, snapshot)`, with the state the
   interrupt interrupts, before the exception changes anything. `true` means arm a breakpoint
   at `snapshot.pc`, the anchor, on this processor only, replacing any armed before. Most
   interrupts return `false`: user mode, interrupts disabled, mask zero, EXL or ERL set, the
   machine said no (`Policy::allow_park`), or the back-off (below) is running. Disarm at the
   next exception of any kind, and call `breakpoint_not_hit` if the breakpoint was not hit.
2. **Prove** when the processor reaches the anchor: `prove(policy, regs, snapshot)`, with the
   registers and state there (`snapshot.pc` is the anchor). One pass of the loop runs on an
   interpreter that reads memory only through the policy. The result:
   - `Outcome::Park(inputs)`: disarm, then park the processor so that it resumes at the anchor
     with every register as it was. `inputs` is what it now waits on.
   - `Outcome::Retry(reason)`: stay armed and call `prove` at the next visit. After
     `Config::retries` retries (default 8) the answer is `Stop`.
   - `Outcome::Stop(reason)`: disarm and run on. The back-off starts.
3. **Sleep and wake.** The sleeper publishes "parked" with a full memory barrier, and only then
   compares every input with memory (`Input::differs`, 64-bit loads of the processor's own
   view). If any differs, it does not sleep. It re-reads every other wake condition too: a
   deliverable interrupt, reset, stop, queued work. While asleep the processor wakes on any of
   those, or when a poller that compares the inputs by value finds one different. By value,
   not by store notification: DMA and other processors store too, and a store that leaves an
   input as it was is no wake. Registers need no recheck: nothing else writes them. The
   Count/Compare timer is an interrupt source too: while its line is unmasked the sleeper must
   keep its expiry scheduled during the park, because nothing in the inputs changes when it
   fires.

   **Interrupt wake.** A line is deliverable when `Cause.IP & Status.IM` is nonzero (the proof
   already requires IE set and EXL and ERL clear). A park wakes when that goes from zero to
   nonzero. A pending line that is masked is no wake: the proof refuses every CP0 read and
   write, Status changes only by the processor's own instructions, and a parked processor runs
   none, so the mask cannot change. The engine sees only Cause.IP and Status.IM. A line the
   machine masks before it reaches Cause (an interrupt controller's own mask: a Hub, Bedrock
   or CRIME register) is not pending here; the machine must raise it in Cause.IP when
   it is delivered, whoever unmasks it, and that is a wake if Status.IM has it.
4. The park ends at the next `nominate` or `reset`, or when the processor wakes. `reset` (a
   machine reset or a snapshot load) also clears the back-off.

**Back-off.** After a `Stop` or a `breakpoint_not_hit`, `nominate` returns `false` for the next 2 kernel-mode
interrupts, then 4, doubling per failure in a row up to 64 (`Config::backoff_min`,
`backoff_max`). A park clears it. User-mode interrupts do not use it up.

## What the machine supplies (`Policy`)

The proof is only as good as these answers. Address calls use the processor's own view of
memory (node-local alias windows map differently per processor) and change nothing in the guest.

- `translate(va, kind) -> Result<pa, Reason>`: `Ok` only for a cacheable access the processor
  would complete without an exception. Refuse with `Reason::Fault` (TLB miss, invalid page, a
  store to a clean page), `Reason::Uncached`, or `Reason::Device` (device, MMIO, ROM-device or
  staged-cache-line pages, anything not plain RAM). Another reason is reported as given. `kind`
  is `Fetch`, `Load` or `Store`; translate a store as a store. The physical address must keep
  the virtual address's offset within the access size (an aligned access stays aligned); one
  that does not is refused as `device`.
- `word(pa) -> Option<u64>`: the aligned 8 bytes at `pa` as a little-endian `u64` (lane `i` is
  the byte at `pa + i`), or `None` if it is not plain RAM. No side effects.
- `allow_park(snapshot) -> bool`: false while the machine must not park this processor (boot
  holds, a debugger, deterministic-icount mode). It is asked last, only for a snapshot that
  passed every other check.
- When the mapping behind `translate` or `word` changes (a fabric or alias remap), wake every
  park. The library cannot see it.

Callbacks run on the caller's thread inside `nominate` and `prove` and must not call the engine.

## Guarantees

- **Soundness.** If `prove` returns `Park` and the machine kept the contract above, then from
  the anchor the processor would run the same instructions until a listed input changes or an
  interrupt is taken: no exception, and no change to any register the pass read before writing
  it, to HI or LO, or to memory. Every byte the pass read, instruction words included, is an
  input; a park lists at least one.
- **A refusal never costs correctness.** `Retry` and `Stop` change nothing in the guest and
  need no undo. A wrong "no" only wastes host time.
- **Idempotent stores.** A store must write what memory already holds, except within
  `Config::stack_window` bytes (default 1024) of `sp` at the anchor (the whole access inside
  `sp - window` up to, not including, `sp + window`), where a byte may change
  and be restored by the end of the pass (saving and restoring a stack slot).
- **Bounded work.** A proof runs at most `Config::max_insns` instructions (default 4096) and
  touches at most 512 words; more is refused (`no-repeat`, `over-capacity`).
- **No failure path.** Refusals are values. No call returns an error or allocates.

## Non-guarantees

- It does not find every loop. A loop that polls a device register, the clock or an uncached
  location, or leaves the integer subset, is never parked.
- It does not know the machine. A policy that answers wrongly (an MMIO page as RAM, a store
  translated as a load) can make a park unsound, and the library cannot tell.
- It does not schedule: when to wake is the emulator's. Inputs are memory as of the proof;
  nothing keeps them current.

## Threads, size and build

- `Engine` has no locks and no thread-locals and is `Send`. Calls take `&mut self`: one at a
  time. `Input::differs` is pure and may run on a poller thread with a copy of the inputs.
- The default build is `no_std`, has no dependencies, never allocates and has no `unsafe`. An
  `Engine` is 23 KB: it holds the proof's scratch and the last park's words, and a proof
  clears nothing, so a refusal at the first instruction costs about 0.1 microsecond (release,
  measured). A proof itself runs on the smallest thread stack (16 KiB, debug and release).
  Building an `Engine` moves it by value a few times and needed 64 to 96 KiB of stack in a debug
  build and 32 to 48 KiB in release (measured): build it on a thread with room, then box it.
- Features, all off by default: `ffi` (the C interface; needs `std`; the only `unsafe` code),
  `mutate` (test-only fault injection in a `#[doc(hidden)]` module, not part of the API),
  `header-check` (builds cbindgen for `tools/check-header`). A consumer's default or `ffi`
  build does not enable `mutate`: only this crate's own test build turns it on, through a
  dev-dependency on itself.

## Refusal reasons

`Reason` (Rust) and the reason number (C) are one list. Numbers are ABI: they never change and
new reasons are appended. `idle_detect_reason_name` gives the name; an unknown number in a
`translate` callback's `why` is `device`.

| n | name | meaning |
|---|------|---------|
| 0 | `user-mode` | not in kernel mode |
| 1 | `ie-off` | Status.IE clear |
| 2 | `mask-zero` | Status.IM zero, so no interrupt could end the wait |
| 3 | `pending` | a deliverable interrupt line is pending: `Snapshot::pending & im` is nonzero; a masked pending line does not refuse |
| 4 | `exception-level` | EXL or ERL set |
| 5 | `delay-slot` | the anchor is a branch delay slot |
| 6 | `watch` | a watch register or debugger watchpoint is armed |
| 7 | `denied` | the machine's `allow_park` said no, or (C only) the call was refused: a NULL pointer, a header version mismatch, a re-entrant call |
| 8 | `fault` | the access would take an exception (TLB miss, clean page) |
| 9 | `uncached` | an uncached access |
| 10 | `device` | device, ROM, staged line or otherwise not plain RAM |
| 11 | `k0k1` | k0 or k1 read before written |
| 12 | `cp0-read` | a CP0 read |
| 13 | `cp0-write` | a CP0 write |
| 14 | `tlb` | a TLB instruction |
| 15 | `eret` | `ERET` |
| 16 | `wait` | `WAIT` |
| 17 | `trap` | `SYSCALL`, `BREAK` or a taken conditional trap |
| 18 | `exception-arithmetic` | overflow, divide by zero, or the most negative value divided by -1 |
| 19 | `exception-address` | a misaligned address, or a pc that is not a multiple of 4 |
| 20 | `fp` | floating point |
| 21 | `unaligned` | `LWL`, `LWR` and the other unaligned halves |
| 22 | `load-linked` | `LL` |
| 23 | `store-conditional` | `SC` |
| 24 | `cache-instruction` | `CACHE` |
| 25 | `unknown-insn` | an opcode the interpreter does not know, or a form the manual leaves undefined: a branch or jump in a delay slot, `JALR` with rd = rs, a branch-and-link on r31 |
| 26 | `no-repeat` | the pass did not return to the anchor within `max_insns` |
| 27 | `regs-differ` | a register, HI or LO the pass read first came back different |
| 28 | `not-idempotent` | a store left a byte changed at the end of the pass, or changed a byte outside the stack window |
| 29 | `over-capacity` | the pass touched more than 512 words |

## API

Nothing else is public in a normal build. Stability: Rust items follow the crate version (0.x:
a breaking change bumps the minor version); C items follow the ABI version.

| Rust item | kind | members | purpose | stability |
|---|---|---|---|---|
| `Engine` | struct | `new`, `nominate`, `prove`, `breakpoint_not_hit`, `reset` | one processor's detector | 0.x |
| `Config` | struct | `max_insns`, `stack_window`, `retries`, `backoff_min`, `backoff_max` | tunables, with `Default`; a `backoff_max` below `backoff_min` is raised to it | 0.x |
| `Snapshot` | struct | `pc`, `kernel`, `ie`, `im`, `pending`, `exl`, `erl`, `delay_slot`, `watch` | processor state before the instruction at `pc`, the next to run | 0.x |
| `Regs` | struct | `gpr`, `hi`, `lo` | registers at the anchor | 0.x |
| `Policy` | trait | `translate`, `word`, `allow_park` | what only the machine can decide | 0.x |
| `AccessKind` | enum | `Fetch`, `Load`, `Store` | what a translated address is for | 0.x |
| `Outcome` | enum | `Park`, `Retry`, `Stop` | what to do after `prove`; `Park` carries `&[Input]` | 0.x |
| `Reason` | enum | `name` and the 30 variants of the table above | why a proof refused | 0.x |
| `Input` | struct | `word`, `mask`, `img`, `differs` | one 8-byte word a park waits on | 0.x |

| C item | kind | purpose | stability |
|---|---|---|---|
| `idle_detect_config_default` | function | fill an `IdleDetectConfig` with the defaults | ABI 1 |
| `idle_detect_engine_new` | function | make an engine; NULL for another header version | ABI 1 |
| `idle_detect_engine_free` | function | free it | ABI 1 |
| `idle_detect_nominate` | function | `Engine::nominate` | ABI 1 |
| `idle_detect_prove` | function | `Engine::prove`: `PARK`, `RETRY` or `STOP`, and a reason number | ABI 1 |
| `idle_detect_park_inputs` | function | the last park's words, valid until the next call on the engine | ABI 1 |
| `idle_detect_input_differs` | function | `Input::differs`; needs no engine | ABI 1 |
| `idle_detect_breakpoint_not_hit` | function | `Engine::breakpoint_not_hit` | ABI 1 |
| `idle_detect_reset` | function | `Engine::reset` | ABI 1 |
| `idle_detect_reason_name` | function | NUL-terminated name of a reason number, or NULL | ABI 1 |
| `IdleDetectEngine` | type | opaque engine | ABI 1 |
| `IdleDetectConfig` | type | `Config`, led by the ABI version and its size | ABI 1 |
| `IdleDetectPolicy` | type | `Policy` as callbacks and a `ctx`, led by the ABI version and its size | ABI 1 |
| `IdleDetectSnapshot` | type | `Snapshot` | ABI 1 |
| `IdleDetectRegs` | type | `Regs` | ABI 1 |
| `IdleDetectInput` | type | `Input` | ABI 1 |
| `IDLE_DETECT_ABI_VERSION` | macro | the version the header describes | ABI 1 |
| `IDLE_DETECT_PARK` | macro | `prove` result 0 | ABI 1 |
| `IDLE_DETECT_RETRY` | macro | `prove` result 1 | ABI 1 |
| `IDLE_DETECT_STOP` | macro | `prove` result 2 | ABI 1 |
| `IDLE_DETECT_FETCH` | macro | `translate` kind 0 | ABI 1 |
| `IDLE_DETECT_LOAD` | macro | `translate` kind 1 | ABI 1 |
| `IDLE_DETECT_STORE` | macro | `translate` kind 2 | ABI 1 |
| `IDLE_DETECT_FAULT` | macro | reason 8, for `translate` to give | ABI 1 |
| `IDLE_DETECT_UNCACHED` | macro | reason 9, for `translate` to give | ABI 1 |
| `IDLE_DETECT_DEVICE` | macro | reason 10, for `translate` to give | ABI 1 |

### C interface rules

- One call at a time per engine; different engines are independent. A NULL `translate` or
  `word` refuses everything; a NULL `allow_park` allows.
- Pointer arguments must be non-NULL (`engine_free` accepts NULL). A NULL is answered as a
  refusal and never dereferenced: `nominate` 0, `prove` `STOP` with reason `denied`,
  `park_inputs` 0 with `*out` NULL. A call made on an engine from inside one of its own
  callbacks, or from another thread while a call runs, is answered the same way and leaves
  the engine alone. A panic in the library aborts in a `panic=abort` build and otherwise
  disables that engine: every later call is refused. Free an engine only when no call on it
  is running.
- `idle_detect_engine_new` builds the 23 KB engine by value a few times before it is moved to
  the heap: call it on a thread with 48 KiB of stack in a release build and 160 KiB in a debug
  build (measured). Every other call needs far less (a proof runs on 16 KiB).
- Structures the caller builds and keeps (`IdleDetectConfig`, `IdleDetectPolicy`) lead with
  `abi_version` and `struct_size`. A mismatch makes `engine_new` return NULL, `nominate` return
  0 and `prove` return `STOP` with reason `denied`. `IdleDetectSnapshot`, `IdleDetectRegs` and
  `IdleDetectInput` carry no header: their layout is fixed for an ABI version.
- **Versioning.** `IDLE_DETECT_ABI_VERSION` rises on any incompatible change: a field, a
  signature, a macro value or a reason number moved or removed. Appending a reason or adding
  a function does not. Code built against one version must not link another.

## How the surface is checked

- `tests/surface.rs` builds the rustdoc of a default-features build and fails if its public
  items or their public members differ from the Rust table.
- `tools/check-header` compares the header with cbindgen's reading of `src/ffi.rs`, builds it
  as C and C++, and fails if the names it declares differ from the C table.
- `tests/c_abi.rs` builds the static library and runs `c-test/c_test.c` against it.
- A unit test in `src/types.rs` fails if a reason's number or name differs from the reason table.
