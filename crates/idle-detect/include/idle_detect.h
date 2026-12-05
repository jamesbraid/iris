/*
 * C interface of idle-detect: nominate an idle loop at an external interrupt, prove it from
 * the processor's own registers, and say what a parked processor waits on. SPEC.md is the
 * contract; this header is its C form. Kept in step with src/ffi.rs by tools/check-header,
 * which also checks that the names below are the ones SPEC.md lists.
 *
 * FLOW, for one processor, one call at a time per engine (the BQL, or one thread):
 *   - idle_detect_nominate at each external interrupt, with the state it interrupts. On 1,
 *     arm a breakpoint at s->pc, the anchor, on that processor only, replacing any armed
 *     before. Disarm at the next exception of any kind and call idle_detect_breakpoint_not_hit if it
 *     was not hit.
 *   - idle_detect_prove when the processor reaches the anchor. IDLE_DETECT_RETRY: stay armed
 *     for the next visit. IDLE_DETECT_STOP: disarm. IDLE_DETECT_PARK: disarm, then park the
 *     processor so it resumes at the anchor with every register as it was, and wait on
 *     idle_detect_park_inputs. On several processors, wake a park within a bound when
 *     idle_detect_park_counters is not 0, and let it run a pass before it parks again.
 *   - Sleeper: publish "parked" with a full barrier, then compare every input with memory
 *     (the processor's own view) using idle_detect_input_differs; if any differs, do not
 *     sleep. Wake on any deliverable interrupt (Cause.IP & Status.IM becomes non-zero; a
 *     masked line is no wake), reset, stop or queued work, or when a poller that compares the
 *     inputs by value (not by store notification) finds one different.
 *   - The park ends at the next idle_detect_nominate or idle_detect_reset.
 *
 * POLICY. translate and word are the machine's whole contract with the proof, in the
 * processor's own view of memory and with no side effect on the guest. translate answers
 * 1 only for a cacheable access the processor would complete without an exception, and
 * answers 0 with IDLE_DETECT_FAULT (a TLB miss, an invalid page, a store to a clean page),
 * IDLE_DETECT_UNCACHED, or IDLE_DETECT_DEVICE (device, MMIO, ROM-device or staged-cache-line
 * pages, or anything not plain RAM) for the rest. A store is translated as a store. word
 * reads the aligned 8 bytes at pa as a little-endian uint64 of the bytes in memory order.
 * A NULL translate or word refuses everything. A NULL allow_park allows.
 *
 * STRUCTURES the caller builds carry the ABI version and their size first.
 *
 * CALLS. Pointer arguments must be non-NULL (idle_detect_engine_free accepts NULL): a NULL
 * is answered as a refusal and never dereferenced. One call at a time per engine. A call
 * made on the same engine from inside a callback (or from another thread meanwhile) is
 * refused without touching the engine, and answers as a NULL does: idle_detect_nominate 0,
 * idle_detect_prove IDLE_DETECT_STOP with the reason "denied", idle_detect_park_inputs and
 * idle_detect_park_counters 0.
 * A policy or configuration from another header version is answered the same way. Free an
 * engine only when no call on it is running. A panic inside the library aborts the process
 * in a build with panic=abort; otherwise the engine refuses every later call.
 */

#ifndef IDLE_DETECT_H
#define IDLE_DETECT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define IDLE_DETECT_ABI_VERSION 2

/* idle_detect_prove results */
#define IDLE_DETECT_PARK   0
#define IDLE_DETECT_RETRY  1
#define IDLE_DETECT_STOP   2

/* translate's kind */
#define IDLE_DETECT_FETCH  0
#define IDLE_DETECT_LOAD   1
#define IDLE_DETECT_STORE  2

/* The reasons a translate callback gives; SPEC.md numbers all of them. */
#define IDLE_DETECT_FAULT     8
#define IDLE_DETECT_UNCACHED  9
#define IDLE_DETECT_DEVICE    10

typedef struct IdleDetectEngine IdleDetectEngine;

/* The state at one instruction, before any exception changes it. */
typedef struct IdleDetectSnapshot {
    uint64_t pc;        /* the address of the next instruction to run */
    uint8_t kernel;     /* kernel mode: not supervisor or user */
    uint8_t ie;         /* Status.IE */
    uint8_t im;         /* Status.IM */
    uint8_t pending;    /* Cause.IP, raw; a line also in im refuses a park */
    uint8_t exl;
    uint8_t erl;
    uint8_t delay_slot; /* the instruction at pc is a branch delay slot: no loop can be
                           anchored there */
    uint8_t watch;      /* a CP0 watch register or a debugger watchpoint is armed */
    uint32_t status;    /* the whole Status register; must agree with ie, im, exl and erl for a
                           pass that reads or writes it */
} IdleDetectSnapshot;

typedef struct IdleDetectRegs {
    uint64_t gpr[32];
    uint64_t hi;
    uint64_t lo;
} IdleDetectRegs;

typedef struct IdleDetectConfig {
    uint32_t abi_version;   /* IDLE_DETECT_ABI_VERSION */
    uint32_t struct_size;   /* sizeof(IdleDetectConfig) */
    uint64_t stack_window;  /* bytes each side of sp where a store may change and restore a byte */
    uint32_t max_insns;     /* instructions one pass may run */
    uint32_t backoff_min;   /* kernel-mode interrupts skipped after the first refusal... */
    uint32_t backoff_max;   /* ...doubling up to this */
    uint8_t retries;        /* more proofs at later visits to the anchor */
    uint8_t transient_stores; /* a store may change a byte anywhere in RAM and restore it */
    uint8_t counters;       /* park a pass that changes counters nothing in it depends on */
} IdleDetectConfig;

typedef struct IdleDetectPolicy {
    uint32_t abi_version;   /* IDLE_DETECT_ABI_VERSION */
    uint32_t struct_size;   /* sizeof(IdleDetectPolicy) */
    void *ctx;              /* passed to every callback */
    /* (ctx, va, kind, pa, why): 1 and *pa, or 0 and *why */
    uint8_t (*translate)(void *, uint64_t, uint32_t, uint64_t *, uint32_t *);
    /* (ctx, pa, out): 1 and *out, or 0 */
    uint8_t (*word)(void *, uint64_t, uint64_t *);
    /* (ctx, state) */
    uint8_t (*allow_park)(void *, const IdleDetectSnapshot *);
} IdleDetectPolicy;

/* One word the park waits on: lane i of img (bits 8i..8i+7) is the byte at word + i. The
 * fields are in the order of the Rust type. */
typedef struct IdleDetectInput {
    uint64_t word;  /* physical address, a multiple of 8 */
    uint64_t img;   /* what memory held */
    uint8_t mask;   /* the byte lanes the pass read */
} IdleDetectInput;

void idle_detect_config_default(IdleDetectConfig *out);

/* NULL if cfg is NULL or from another version of this header. */
IdleDetectEngine *idle_detect_engine_new(const IdleDetectConfig *cfg);
void idle_detect_engine_free(IdleDetectEngine *e);

/* 1 to arm a breakpoint at s->pc, or 0. */
uint8_t idle_detect_nominate(IdleDetectEngine *e, const IdleDetectPolicy *p,
                             const IdleDetectSnapshot *s);
void idle_detect_breakpoint_not_hit(IdleDetectEngine *e);
void idle_detect_reset(IdleDetectEngine *e);

/* IDLE_DETECT_PARK, IDLE_DETECT_RETRY or IDLE_DETECT_STOP; for the last two *reason is a
 * reason number. The anchor is s->pc. */
uint32_t idle_detect_prove(IdleDetectEngine *e, const IdleDetectPolicy *p,
                           const IdleDetectRegs *r, const IdleDetectSnapshot *s,
                           uint32_t *reason);

/* The words the last park waits on, valid until the next call on e; returns their count,
 * 0 if not parked (a park always lists at least one word). */
size_t idle_detect_park_inputs(IdleDetectEngine *e, const IdleDetectInput **out);

/* How many of the last park's words are counters it leaves frozen; 0 if not parked or none.
 * A peer that reads one sees this processor stall: on several processors, bound the park. */
size_t idle_detect_park_counters(IdleDetectEngine *e);

/* 1 if memory no longer holds what the park saw in this word. now is the 8 bytes at
 * i->word as a little-endian uint64. Takes no engine: a poller thread may call it. */
uint8_t idle_detect_input_differs(const IdleDetectInput *i, uint64_t now);

/* A NUL-terminated name for a reason number, or NULL. */
const char *idle_detect_reason_name(uint32_t reason);

#ifdef __cplusplus
}
#endif

#endif
