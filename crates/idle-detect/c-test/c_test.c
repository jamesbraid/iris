/*
 * The C side of the interface: a small big-endian RAM, a loop assembled by hand, and the
 * policy callbacks a machine would give. Built and run by tests/c_abi.rs.
 */
#include "idle_detect.h"

#include <stdio.h>
#include <string.h>

#define KSEG0 0xffffffff80000000ull
#define CODE  0x2000u
#define FLAGS 0x4000u
#define STACK 0x9000u

static uint8_t ram[0x10000];
static int failed, passed;

#define CHECK(c)                                                         \
    do {                                                                 \
        if (c) {                                                         \
            passed++;                                                    \
        } else {                                                         \
            failed++;                                                    \
            printf("FAIL line %d: %s\n", __LINE__, #c);                  \
        }                                                                \
    } while (0)

static void put32(uint32_t pa, uint32_t v)
{
    for (int i = 0; i < 4; i++) {
        ram[pa + i] = v >> (24 - 8 * i);
    }
}

#define ITYPE(op, rs, rt, imm) (((op) << 26) | ((rs) << 21) | ((rt) << 16) | ((imm) & 0xffffu))
#define LW(rt, base, off) ITYPE(35u, base, rt, off)
#define SW(rt, base, off) ITYPE(43u, base, rt, off)
#define BEQ(rs, rt, off) ITYPE(4u, rs, rt, off)
#define ADDIU(rt, rs, imm) ITYPE(9u, rs, rt, imm)
#define MFC0(rt, rd) ((16u << 26) | ((rt) << 16) | ((rd) << 11))
#define MTC0(rt, rd) ((16u << 26) | (4u << 21) | ((rt) << 16) | ((rd) << 11))
#define LL(rt, base, off) ITYPE(48u, base, rt, off)
#define SC(rt, base, off) ITYPE(56u, base, rt, off)
enum { A0 = 4, A1 = 5, T0 = 8, T1 = 9, T2 = 10, T3 = 11, S0 = 16, SP = 29 };
#define COUNTER 0x4200u

static uint8_t translate(void *ctx, uint64_t va, uint32_t kind, uint64_t *pa, uint32_t *why)
{
    (void)ctx;
    if (va < KSEG0 || va - KSEG0 >= sizeof(ram)) {
        *why = IDLE_DETECT_FAULT;
        return 0;
    }
    if (kind == IDLE_DETECT_STORE && va - KSEG0 >= 0xf000) {
        *why = IDLE_DETECT_FAULT; /* a clean page */
        return 0;
    }
    *pa = va - KSEG0;
    return 1;
}

static uint8_t word(void *ctx, uint64_t pa, uint64_t *out)
{
    (void)ctx;
    if (pa + 8 > sizeof(ram)) {
        return 0;
    }
    *out = 0;
    for (int i = 0; i < 8; i++) {
        *out |= (uint64_t)ram[pa + i] << (8 * i);
    }
    return 1;
}

/* The sleeper's recheck: does memory still hold every input? */
static int stale(const IdleDetectInput *in, size_t n)
{
    for (size_t i = 0; i < n; i++) {
        uint64_t now = 0;
        word(NULL, in[i].word, &now);
        if (idle_detect_input_differs(&in[i], now)) {
            return 1;
        }
    }
    return 0;
}

static IdleDetectPolicy policy(void)
{
    IdleDetectPolicy p = { IDLE_DETECT_ABI_VERSION, sizeof(IdleDetectPolicy), NULL, translate, word, NULL };
    return p;
}

static IdleDetectSnapshot snap(void)
{
    IdleDetectSnapshot s = { KSEG0 + CODE, 1, 1, 0x80, 0, 0, 0, 0, 0, 0x8001 };
    return s;
}

static IdleDetectRegs regs(void)
{
    IdleDetectRegs r;
    memset(&r, 0, sizeof(r));
    r.gpr[A0] = KSEG0 + FLAGS;
    r.gpr[SP] = KSEG0 + STACK;
    r.gpr[S0] = 0x1111;
    return r;
}

/* lw t0,0(a0); sw s0,8(sp); beq t0,zero,loop; nop */
static void idle_loop(void)
{
    memset(ram, 0, sizeof(ram));
    put32(CODE, LW(T0, A0, 0));
    put32(CODE + 4, SW(S0, SP, 8));
    put32(CODE + 8, BEQ(T0, 0, -3));
    put32(STACK + 8, 0x1111);
}

/* A machine that counts how often it is asked whether it may park. */
static int asked;

static uint8_t counting_allow(void *ctx, const IdleDetectSnapshot *state)
{
    (void)ctx;
    (void)state;
    asked++;
    return 1;
}

/* A callback that calls back into the engine that is running it. */
static IdleDetectEngine *reentered;
static uint8_t reentrant_result = 99;

static uint8_t reenter(void *ctx, const IdleDetectSnapshot *state)
{
    (void)ctx;
    reentrant_result = idle_detect_nominate(reentered, &(IdleDetectPolicy){ IDLE_DETECT_ABI_VERSION,
                                            sizeof(IdleDetectPolicy), NULL, translate, word, NULL },
                                            state);
    return 1;
}

int main(void)
{
    IdleDetectConfig cfg;
    IdleDetectPolicy p = policy();
    IdleDetectSnapshot s = snap();
    IdleDetectRegs r = regs();
    IdleDetectRegs fresh = regs();
    uint32_t why = 0;
    const IdleDetectInput *in;

    idle_detect_config_default(&cfg);
    CHECK(cfg.abi_version == IDLE_DETECT_ABI_VERSION && cfg.struct_size == sizeof(cfg));
    cfg.abi_version++;
    CHECK(idle_detect_engine_new(&cfg) == NULL);
    cfg.abi_version--;
    cfg.struct_size++;
    CHECK(idle_detect_engine_new(&cfg) == NULL);
    cfg.struct_size--;
    IdleDetectEngine *e = idle_detect_engine_new(&cfg);
    CHECK(e != NULL);

    /* The loop parks, and the park lists the words it read. */
    idle_loop();
    CHECK(idle_detect_nominate(e, &p, &s) == 1);
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_PARK);
    size_t n = idle_detect_park_inputs(e, &in);
    CHECK(n == 4); /* two code words, the polled word, the stored word */
    CHECK(idle_detect_park_counters(e) == 0);
    CHECK(in[0].word == CODE && in[0].mask == 0xff);
    CHECK(!stale(in, n));
    ram[FLAGS + 3] = 1;
    CHECK(stale(in, n));
    ram[FLAGS + 3] = 0;

    /* A pending line parks only if it is masked: pending & im decides. */
    s.pending = 0x80;
    s.im = 0x04;
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_PARK);
    s.pending = 0x84;
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_RETRY);
    CHECK(strcmp(idle_detect_reason_name(why), "pending") == 0);
    s = snap();
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_PARK);

    /* A proof that does not park, and a reset, each end the park. */
    IdleDetectRegs changed = r;
    changed.gpr[S0] = 0x2222;
    CHECK(idle_detect_prove(e, &p, &changed, &s, &why) == IDLE_DETECT_RETRY);
    CHECK(idle_detect_park_inputs(e, &in) == 0);
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_PARK);
    CHECK(idle_detect_park_inputs(e, &in) == 4);
    idle_detect_reset(e);
    CHECK(idle_detect_park_inputs(e, &in) == 0);
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_PARK);

    /* The next nomination ends the park. */
    CHECK(idle_detect_nominate(e, &p, &s) == 1);
    CHECK(idle_detect_park_inputs(e, &in) == 0);

    /* A store that changes memory refuses, is retried, then stops. */
    r.gpr[S0] = 0x2222;
    for (int i = 0; i < cfg.retries; i++) {
        CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_RETRY);
    }
    CHECK(idle_detect_prove(e, &p, &r, &s, &why) == IDLE_DETECT_STOP);
    CHECK(strcmp(idle_detect_reason_name(why), "not-idempotent") == 0);

    /* The back-off skips two interrupts. */
    CHECK(idle_detect_nominate(e, &p, &s) == 0);
    CHECK(idle_detect_nominate(e, &p, &s) == 0);
    CHECK(idle_detect_nominate(e, &p, &s) == 1);
    idle_detect_reset(e);

    /* A CP0 read refuses by name; a machine that refuses everything parks nothing. */
    put32(CODE, MFC0(T0, 9));
    CHECK(idle_detect_nominate(e, &p, &s) == 1);
    CHECK(idle_detect_prove(e, &p, &fresh, &s, &why) == IDLE_DETECT_RETRY);
    CHECK(strcmp(idle_detect_reason_name(why), "cp0-read") == 0);
    p.translate = NULL;
    CHECK(idle_detect_prove(e, &p, &fresh, &s, &why) == IDLE_DETECT_RETRY);
    CHECK(strcmp(idle_detect_reason_name(why), "device") == 0);
    p.struct_size++;
    CHECK(idle_detect_nominate(e, &p, &s) == 0);
    CHECK(idle_detect_prove(e, &p, &fresh, &s, &why) == IDLE_DETECT_STOP);

    CHECK(idle_detect_reason_name(1000) == NULL);

    /* A NULL is a refusal, never a crash. */
    CHECK(idle_detect_engine_new(NULL) == NULL);
    CHECK(idle_detect_nominate(NULL, &p, &s) == 0);
    p.struct_size--;
    CHECK(idle_detect_nominate(e, NULL, &s) == 0);
    CHECK(idle_detect_nominate(e, &p, NULL) == 0);
    CHECK(idle_detect_prove(NULL, &p, &fresh, &s, &why) == IDLE_DETECT_STOP);
    CHECK(strcmp(idle_detect_reason_name(why), "denied") == 0);
    CHECK(idle_detect_prove(e, &p, NULL, &s, &why) == IDLE_DETECT_STOP);
    CHECK(idle_detect_prove(e, &p, &fresh, &s, NULL) == IDLE_DETECT_STOP);
    CHECK(idle_detect_park_inputs(NULL, &in) == 0 && in == NULL);
    CHECK(idle_detect_park_inputs(e, NULL) == 0);
    CHECK(idle_detect_park_counters(NULL) == 0);
    CHECK(idle_detect_input_differs(NULL, 0) == 0);
    idle_detect_breakpoint_not_hit(NULL);
    idle_detect_reset(NULL);
    idle_detect_config_default(NULL);
    idle_detect_engine_free(NULL);

    /* The machine is asked last: never for a state that failed an earlier check. */
    IdleDetectPolicy counting = policy();
    IdleDetectSnapshot user = snap();
    counting.allow_park = counting_allow;
    user.kernel = 0;
    idle_detect_reset(e);
    CHECK(idle_detect_nominate(e, &counting, &user) == 0 && asked == 0);
    CHECK(idle_detect_prove(e, &counting, &fresh, &user, &why) == IDLE_DETECT_RETRY && asked == 0);
    CHECK(idle_detect_nominate(e, &counting, &s) == 1 && asked == 1);
    CHECK(idle_detect_prove(e, &counting, &fresh, &s, &why) == IDLE_DETECT_RETRY && asked == 2);

    /* A callback that re-enters the engine is refused, and the outer call is unharmed. */
    idle_detect_reset(e);
    reentered = e;
    p = policy();
    p.allow_park = reenter;
    CHECK(idle_detect_nominate(e, &p, &s) == 1 && reentrant_result == 0);

    /* The stock-kernel rules: Status read and written back, an LL/SC counter. Off by default;
       the two switches and the Status field reach the engine through the C structures. */
    memset(ram, 0, sizeof(ram));
    put32(CODE + 0, MFC0(T0, 12));
    put32(CODE + 4, MTC0(T0, 12));
    put32(CODE + 8, LL(T1, A1, 0));
    put32(CODE + 12, ADDIU(T2, T1, 8));
    put32(CODE + 16, SC(T2, A1, 0));
    put32(CODE + 20, LW(T3, A0, 0));
    put32(CODE + 24, BEQ(T3, 0, -7));
    IdleDetectRegs rc = regs();
    rc.gpr[A1] = KSEG0 + COUNTER;
    s = snap();
    idle_detect_reset(e);
    CHECK(idle_detect_prove(e, &p, &rc, &s, &why) == IDLE_DETECT_RETRY);
    CHECK(strcmp(idle_detect_reason_name(why), "not-idempotent") == 0);
    idle_detect_engine_free(e);
    cfg.transient_stores = 1;
    cfg.counters = 1;
    e = idle_detect_engine_new(&cfg);
    CHECK(e != NULL);
    p = policy();
    CHECK(idle_detect_prove(e, &p, &rc, &s, &why) == IDLE_DETECT_PARK);
    n = idle_detect_park_inputs(e, &in);
    int counter_listed = 0;
    for (size_t i = 0; i < n; i++) {
        counter_listed |= in[i].word == COUNTER && in[i].mask == 0x0f;
    }
    CHECK(counter_listed);
    CHECK(idle_detect_park_counters(e) == 1);
    idle_detect_reset(e); /* the park ended */
    CHECK(idle_detect_park_counters(e) == 0);
    CHECK(idle_detect_prove(e, &p, &rc, &s, &why) == IDLE_DETECT_PARK);
    p.abi_version++; /* refused before the engine sees it, so the engine's own count is stale */
    CHECK(idle_detect_prove(e, &p, &rc, &s, &why) == IDLE_DETECT_STOP);
    CHECK(idle_detect_park_counters(e) == 0);
    p.abi_version--;
    s.status = 0; /* a Status that disagrees with ie and im cannot be read */
    CHECK(idle_detect_prove(e, &p, &rc, &s, &why) == IDLE_DETECT_RETRY);
    CHECK(strcmp(idle_detect_reason_name(why), "status-mismatch") == 0);
    CHECK(idle_detect_park_counters(e) == 0);

    idle_detect_engine_free(e);
    printf("%d passed, %d failed\n", passed, failed);
    return failed != 0;
}
