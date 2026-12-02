//! A tiny MIPS assembler for test programs: encodings only, no labels.
#![allow(dead_code)]

pub const ZERO: u32 = 0;
pub const A0: u32 = 4;
pub const A1: u32 = 5;
pub const A2: u32 = 6;
pub const A3: u32 = 7;
pub const T0: u32 = 8;
pub const T1: u32 = 9;
pub const T2: u32 = 10;
pub const T3: u32 = 11;
pub const S0: u32 = 16;
pub const S1: u32 = 17;
pub const K0: u32 = 26;
pub const K1: u32 = 27;
pub const SP: u32 = 29;
pub const RA: u32 = 31;

pub fn r(rs: u32, rt: u32, rd: u32, sh: u32, f: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | (sh << 6) | f
}

pub fn i(op: u32, rs: u32, rt: u32, imm: i32) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xffff)
}

/// `name(rd, rs, rt)`: SPECIAL instructions with three registers.
macro_rules! special {
    ($($name:ident = $f:literal,)*) => {
        $(pub fn $name(rd: u32, rs: u32, rt: u32) -> u32 { r(rs, rt, rd, 0, $f) })*
    };
}
special! {
    dsllv = 20, dsrlv = 22, dsrav = 23, movz = 10, movn = 11,
    add = 32, addu = 33, subu = 35, and = 36, or = 37, xor = 38, nor = 39,
    slt = 42, sltu = 43, dadd = 44, daddu = 45, dsub = 46, dsubu = 47, sub = 34,
}

/// `name(rd, rt, sa)`: shifts by an immediate.
macro_rules! shift {
    ($($name:ident = $f:literal,)*) => {
        $(pub fn $name(rd: u32, rt: u32, sa: u32) -> u32 { r(0, rt, rd, sa, $f) })*
    };
}
shift! {
    sll = 0, srl = 2, sra = 3, dsll = 56, dsrl = 58, dsra = 59,
    dsll32 = 60, dsrl32 = 62, dsra32 = 63,
}

/// `name(rs, rt)`: multiply and divide, results in HI and LO.
macro_rules! muldiv {
    ($($name:ident = $f:literal,)*) => {
        $(pub fn $name(rs: u32, rt: u32) -> u32 { r(rs, rt, 0, 0, $f) })*
    };
}
muldiv! {
    mult = 24, multu = 25, div = 26, divu = 27, dmult = 28, dmultu = 29, ddiv = 30, ddivu = 31,
}

/// `name(rt, rs, imm)`: immediates, loads and stores (`rs` is the base).
macro_rules! itype {
    ($($name:ident = $op:literal,)*) => {
        $(pub fn $name(rt: u32, rs: u32, imm: i32) -> u32 { i($op, rs, rt, imm) })*
    };
}
itype! {
    addi = 8, addiu = 9, daddi = 24, daddiu = 25, slti = 10, sltiu = 11, andi = 12, ori = 13, xori = 14,
    lb = 32, lh = 33, lwl = 34, lw = 35, lbu = 36, lhu = 37, sb = 40, sh = 41, sw = 43,
    lwu = 39, ll = 48, lwc1 = 49, lld = 52, ld = 55, sc = 56, scd = 60, sd = 63,
}

pub fn nop() -> u32 {
    0
}
pub fn jr(rs: u32) -> u32 {
    r(rs, 0, 0, 0, 8)
}
pub fn jalr(rd: u32, rs: u32) -> u32 {
    r(rs, 0, rd, 0, 9)
}
pub fn mfhi(rd: u32) -> u32 {
    r(0, 0, rd, 0, 16)
}
pub fn mflo(rd: u32) -> u32 {
    r(0, 0, rd, 0, 18)
}
pub fn mthi(rs: u32) -> u32 {
    r(rs, 0, 0, 0, 17)
}
pub fn mtlo(rs: u32) -> u32 {
    r(rs, 0, 0, 0, 19)
}
pub fn syscall() -> u32 {
    12
}
pub fn brk() -> u32 {
    13
}
pub fn sync() -> u32 {
    15
}
pub fn lui(rt: u32, imm: i32) -> u32 {
    i(15, 0, rt, imm)
}
pub fn j(target_word: u32) -> u32 {
    (2 << 26) | (target_word & 0x03ff_ffff)
}
pub fn jal(target_word: u32) -> u32 {
    (3 << 26) | (target_word & 0x03ff_ffff)
}
pub fn beq(rs: u32, rt: u32, off: i32) -> u32 {
    i(4, rs, rt, off)
}
pub fn bne(rs: u32, rt: u32, off: i32) -> u32 {
    i(5, rs, rt, off)
}
pub fn beql(rs: u32, rt: u32, off: i32) -> u32 {
    i(20, rs, rt, off)
}
pub fn blez(rs: u32, off: i32) -> u32 {
    i(6, rs, 0, off)
}
pub fn bgtz(rs: u32, off: i32) -> u32 {
    i(7, rs, 0, off)
}
pub fn bltz(rs: u32, off: i32) -> u32 {
    i(1, rs, 0, off)
}
pub fn bgez(rs: u32, off: i32) -> u32 {
    i(1, rs, 1, off)
}
pub fn bgezal(rs: u32, off: i32) -> u32 {
    i(1, rs, 17, off)
}
pub fn teq(rs: u32, rt: u32) -> u32 {
    r(rs, rt, 0, 0, 52)
}
pub fn pref(base: u32, off: i32) -> u32 {
    i(51, base, 0, off)
}
pub fn cache(op: u32, base: u32, off: i32) -> u32 {
    i(47, base, op, off)
}
pub fn mfc0(rt: u32, rd: u32) -> u32 {
    (16 << 26) | (rt << 16) | (rd << 11)
}
pub fn mtc0(rt: u32, rd: u32) -> u32 {
    (16 << 26) | (4 << 21) | (rt << 16) | (rd << 11)
}
pub fn tlbp() -> u32 {
    (16 << 26) | (16 << 21) | 8
}
pub fn eret() -> u32 {
    (16 << 26) | (16 << 21) | 24
}
pub fn wait() -> u32 {
    (16 << 26) | (16 << 21) | 32
}
