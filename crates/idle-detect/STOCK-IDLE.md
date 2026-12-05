# Parking a stock kernel's idle pass

What one trip around Linux's own idle loop does on an R10000 with no `WAIT` instruction, why
the proof refused it, which rules make it provable, and why those rules are sound. The
interface is [SPEC.md](SPEC.md); this is the argument behind its "Stock kernel idle passes"
section.

## What the pass does

Source: a capture of Linux 7.2.0-rc7 (the default command line, `NO_HZ_IDLE`, HZ 1000) idling
on a single-processor Origin 200 (R10000, IP27): 25 consecutive passes of `do_idle` between two
interrupts, recorded by the idle-trace plugin. The tick is already stopped, `arch_cpu_idle` is
empty (no `cpu_wait` on this processor), so each trip runs the whole of `do_idle`:
`tick_nohz_idle_stop_tick` and what it calls, `ct_idle_enter` and `ct_idle_exit`, the
interrupt-enable toggles, and back.

All 25 passes run the same 1060 instructions, in the same order, with the same data addresses
and the same loaded values. The pass is a fixed point of the processor except for the items
below. Interrupts are on for about 40 of the 1060 instructions (from the `mtc0` at the end of
`default_idle_call` to the `mtc0` in the next `arch_local_irq_disable`; 45 instructions sit in the
ten blocks that start with interrupts on), so an anchor is in that stretch.

| What | Per pass | Notes |
|---|---|---|
| Instructions | 1060 (1006 distinct) | 301 immediate ALU, 180 register ALU, 92 shifts, 83 branches, 64 jumps and calls, 174 loads, 87 stores, 48 nops, 13 Status accesses, 5 `ll`, 5 `sc`, 3 `sync`, 3 `movz`/`movn`, 2 multiply or HI/LO |
| Instruction words read | 519 (8-byte words), 61 lines of 128 bytes | each is a park input |
| Data words read | 86 (27 lines) | 43 outside the stack |
| Loads | 172 plain, 5 `ll` | 109 outside the stack |
| Stores | 87 plain, 5 `sc` | 71 on the stack (40 words, all within 372 bytes below sp, restored), 21 elsewhere (14 words) |
| Status | 6 `mfc0`, 6 `mtc0`, 1 more `mfc0` | clear the low five bits, or set IE and clear them again; every other bit written back as read |
| `LL`/`SC` | 5 pairs | three spin locks (two timer-base locks, one hrtimer lock: 0 to 1, released by a byte store of 0), two on the context-tracking state word |
| Clock reads | none | no access outside cached RAM; the expiry it computes comes from `jiffies` and timer words, which only an interrupt moves |
| `sync` | 3 | before each lock release |

The 14 non-stack words that are stored to, by what happens to them in one pass:

- 5 are stored with the value they already hold.
- 6 change and come back: the three locks, two context-tracking words (a nesting count and a
  state flag, stored 0 then 1 and 1 then 0), and one `tick_sched` temporary.
- 3 end different, and differ by the same step each pass: two `tick_sched` statistics (+1 each)
  and the RCU context-tracking state word (+8). These are the only state that is not back where
  it started, and no instruction of the pass uses their values for anything but computing their
  next value (checked below, not assumed).

The engine before this change (23d753e9) refused every one of the 230 anchors of the capture
with `cp0-read`, the first `mfc0` of Status. Behind it stand the `LL`, the lock and counter
stores (`not-idempotent`), and a pass that touches 605 words against a capacity of 512.

## What makes it a park

A park is correct if, from the anchor, the processor would run the same instructions until an
input changes or an interrupt is taken, and nothing a peer could tell apart from "this
processor has not run those passes yet". The engine keeps its old argument (the pass is a
deterministic function of its registers and the bytes it reads; if it returns to the anchor
with the same live registers, those bytes are the inputs, and a store never changes memory,
the passes repeat identically) and adds four things.

### 1. Status read and written back

Status is a register only this processor writes (exception entry and `ERET` end a park, and a
parked processor runs neither). The pass is interpreted on the whole value the machine gives
(`Snapshot::status`). Two conditions keep it sound:

- a write differs from the anchor's Status in IE alone, so no other mode, mask or enable bit is
  ever different, however briefly, and
- the pass ends with the anchor's value (the same closure check as for any live register).

IE off for part of a pass is not a difference a park can lose: an interrupt that arrives in that
stretch waits for the next point with IE on, and the anchor is such a point (the gate already
requires IE on, EXL and ERL clear, a deliverable line absent). Waking when a line becomes
deliverable at the anchor is one of the executions the real processor could have had. A Status
the machine fills in inconsistently with `ie`, `im`, `exl`, `erl` (or with a mode bit set) makes
every use of Status a refusal (`status-mismatch`), so an old caller that passes zero loses the
rule and nothing else.

### 2. LL/SC pairs

An `SC` is accepted only if the same pass executed an `LL` of the same address and size, with
no load, store or second `LL` in between, and is taken to succeed. Failure repeats the pair,
which is the same pass again. The link state at the anchor is never relied on. A pass that ends
with a link open is refused, because the next pass would start with a link it does not own.
The words are ordinary inputs; a peer that takes the lock or moves the counter changes the
bytes the poller compares and wakes the park.

### 3. Transient stores (`Config::transient_stores`)

A store outside the stack window may change a byte if the pass restores it by its end. The
park never holds the lock, so a peer sees the lock free, which is a state it could see between
two passes; no observer can wait for the held state to finish, because the pass never leaves
it in the middle (the processor is parked at the anchor, not inside). The same argument is what
already allows a saved and restored stack slot. It needs a switch because the stack window is
the part a processor owns alone; any other memory is shared, and a machine may prefer the old
rule. A fetch from bytes the pass changed is refused (`store-to-code`): MIPS leaves a fetch
after a store with no cache operation undefined.

### 4. Counters (`Config::counters`)

The proof runs twice. The first run is the old proof with transient stores allowed; if it fails
only because words end the pass changed, those words (at most 8) are the counter candidates. The
second run follows each value that came from a candidate word (taint). The proof holds if:

- Such a value is stored only to a candidate word, and a candidate word is stored only such a
  value (a plain constant stored over a changing word is not a count).
- It never decides control flow: not a branch, a jump or call target (`JR`, `JALR`), not a
  conditional move's condition or value, not the pass's own poll.
- It is never an address (load, store, `LL`, `SC`).
- It is never an operand of an instruction that traps on some values (`ADD`, `SUB`, `DADD`,
  `DSUB`, `ADDI`, `DADDI`, `DIV` and its kin, `TGE`, `TEQ`, the immediate trap forms), since
  another counter value could trap.
- It is not written to Status, and does not end the pass in a register, HI or LO that the next
  pass reads first.
- At the end the only words differing from the anchor are the candidates.

Then the instruction sequence, the data addresses, and every non-counter byte stored are the
same for every counter value; the counters follow `c' = f(c)` of values and constants alone.
Every later pass is the same pass with other counter values, and parking the processor leaves
it at "the same pass, with fewer completed than the real run would have".

Taint is conservative in three ways: it is per 8-byte word (any load from a candidate word is
tainted, even from an unrelated field), it propagates through every ALU result, and it ends
only when a register is overwritten by something untainted (`SC` writes 1 to its register, so
the success flag is clean).

The honest limit of this rule is not that the pass depends on a counter: the proof shows it
does not. It is that a counter's value is visible to the rest of the system, and a park freezes
it. The park is indistinguishable from a processor that ran fewer passes in the same time,
which hardware allows (the per-pass rate is not architected, and the processor may be
descheduled by anything). It is distinguishable from a processor that provably ran at some
rate, and a guest could in principle depend on that: a peer that polls the RCU state word of an
idle processor and expects it to move. In Linux, that peer is the grace-period machinery.

On several processors this is expensive. The park starts after `ct_idle_exit`, so the frozen
word says "RCU is watching this processor". Mainline `rcu_watching_snap_recheck` (in
`kernel/rcu/tree.c`) kicks a watching processor whose word has not moved with `resched_cpu()`
only after `rcu_state.jiffies_resched`, which `kernel/rcu/tree_stall.h` sets to the grace
period's start plus half the stall timeout. The timeout defaults to 21 s
(`RCU_CPU_STALL_TIMEOUT`) and `ip27_defconfig` leaves it, so the kick comes about 10.5 s in.
MIPS defines no `TIF_POLLING_NRFLAG`, so the kick is an IPI, which wakes the park. Every normal
grace period that starts while another processor is parked therefore takes about 10.5 s
instead of a few milliseconds, and each `synchronize_rcu()` caller blocks that long.
Expedited grace periods send the IPI at once and are not slowed. This is read from the
source (Linux 7.2-rc7), not measured: no SMP guest has run with the rule on.

On a single processor nothing reads the words. On several, the fix is not to hide the freeze
but to bound it. A frozen counter is a stall, and any stall a peer can see is one a processor
the host does not schedule shows too, so a short one is a legal schedule; what is not
acceptable is a stall that lasts until a 10.5 s kick. `Engine::park_counters` says how many
counter words a park froze. When it is not 0 on a machine with several processors, the machine
ends the park after a bound, lets the processor run at least one real pass (which moves every
counter by its step) and only then parks it again. A peer that waits for a counter to move then
waits at most the bound plus a pass. Parks that freeze no counter, the bare polling loops, need
no bound. Other ways out were weighed and dropped: waking on a peer's load of a counter word
(a load is not visible to the machine's poller without trapping every peer's reads of the
page), adding the skipped passes to the counters on wake (it cannot help a peer that waits
during the park, and the number of skipped passes is an estimate) and treating counter words as
dead stores (a per-processor proof cannot show that no peer reads them).

The QEMU glue uses a bound of 10 ms of virtual time. Its effect on grace-period latency in a
two-processor Linux guest has not been measured yet.

## What was not needed

The task brief asked about monotonic clock reads (the Hub real-time counter, uncached). None
occur in the 25 captured passes: with the tick stopped, the expiry the pass recomputes depends
on `jiffies` and the timer wheel, which change only in interrupts. An uncached read stays a
refusal (`uncached`). A pass that reads the clock and compares it with a deadline is not a
fixed point (the answer changes with time) and parking it would need a wake by time, not by
value: a different mechanism, not built.

## Alternatives considered

- **Treat every write as dead and park on the read set alone.** A write that nothing in the
  pass reads again is invisible to the pass, but the proof cannot tell that without following
  the values, and it can be seen by a peer or a device. Following the values is the counter
  rule; limiting it to words that were provably never an input is what makes it sound. A
  blanket rule would park a loop that stores a doorbell or a flag a peer waits on.
- **Fast-forward the counters on wake.** Park, and on wake add `k` times the step to each
  counter, with `k` estimated from the time parked. It makes the counters look as if the loop
  ran, at the cost of recognising an affine step per word, an estimate of the pass time, and a
  guest-visible number that is wrong in a different way. Not built; the rule above can be
  extended to it later without changing the proof.
- **Recognise `do_idle` by address.** Rejected by the brief: the proof stays a property of the
  instructions and bytes, not of an operating system.
- **Run the pass until it leaves and measure.** No guarantee and a host core spent, which is
  the problem.

## Result on the captured words

`examples/replay_trace.rs` reads an idle-trace capture, rebuilds memory from its accesses, and
runs the engine at every block start with interrupts on, under each rule set. On the 25
captured passes (230 anchors: 10 block starts with IE on, 23 passes with the memory seen):

| Rules | Parks | Refusal |
|---|---|---|
| default | 0 | `not-idempotent` (the lock) |
| `transient_stores` only | 0 | `not-idempotent` (the counters) |
| `counters` only | 0 | `not-idempotent` (the lock) |
| both | 230 | |

The park lists 605 input words (519 of instructions). Planting a different counter value in
each of the three counter words leaves all 230 parks; setting the flag the loop polls
(`need_resched`) makes none: the pass leaves the captured path and the proof refuses `device`
where it reaches bytes the capture does not hold. The same replay on the
OpenBSD capture is unchanged (190 of 193 anchors park under the default rules; 3 refuse
`device` where the capture lacks the bytes). The nohlt capture has no anchor with interrupts
on at a block start in this format, so it was not replayed here.

## What the machine glue must do

- Fill `Snapshot::status` from the processor's Status register on every `nominate` and
  `prove`, consistent with `ie`, `im`, `exl` and `erl`. The engine cannot tell an unfilled
  field from a real one, so a pass that touches Status while the field disagrees is refused
  with `status-mismatch`; a glue that leaves the field zero loses the Status rule and every
  pass of a stock kernel with it.
- `transient_stores` may be on for every machine. The one risk found is liveness: a peer that
  waits to see a transient value (a lock held) waits until something else wakes the park. No
  such peer was found in Linux's pass.
- `counters` on any machine. On one with several processors, end a park for which
  `park_counters` is not 0 within a bound, and park that processor again only after a pass has
  moved its counters (see the limit above). The engine cannot see the guest's operating
  system, so tie the bound to the processor count, not to the OS.

## What the engine does not decide

- Whether an interrupt that the machine masks in an interrupt controller (Hub, Bedrock) wakes
  the park: unchanged from the existing contract (`Cause.IP` must be raised by the machine).
- Anything about the guest's own use of time: a park freezes the counters, and guest time
  has not been measured with the rules on.
