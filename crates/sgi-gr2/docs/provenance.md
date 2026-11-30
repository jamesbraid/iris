# sgi-gr2: where each fact comes from

iris wrote its GR2 with the vendor's register headers as its stated reference, so no hardware fact in
the mounted files counts as grounded until a published document, a public driver or a shipped binary
states it. This note records, for the engine and the board file, what was dropped or replaced for that
reason, and what stays and on what support. It carries no vendor text.

Sources, by the gr2 survey's tags (the gr2 reverse-engineering repository's `origami-re` branch, commits
`f95a965`, `ad3ff54`, `62eb003` and `f1af046`; pages `platforms/express/host-contract.md`,
`devices/*/registers.toml`, `questions/*.md`). "Survey request" names below are that survey's list of what
must still be settled, spelled out in the last table:

- **[public]** NetBSD's `grtwo` driver, the Elan Graphics Technical Report, the Brooktree datasheets, Usenet
  `gfxinfo` and `hinv` postings.
- **[binary]** the IRIX IP20 kernel's graphics objects, the IP20 PROMs 4.0.5D and 4.0.5G, the diagnostic
  program, the X server driver and the GL core. A software expectation, not a hardware measurement.
- **approximation** iris's own policy, found by running guests on iris, with the symptom named.
- **header-only** nothing but the vendor headers states it; kept in iris's files until the survey grounds
  it, and listed at the end.

Ratings are Origami's six (established, observed, software expectation, inferred, approximation,
unknown). The survey says "established" for a fact it read in full in a shipped binary; for the record
here that is a *software expectation* (a program's expectation, not a hardware measurement), and
"established" is kept for what a datasheet or the hardware's own documentation states. Each row below uses
the six words; the survey's tag in brackets says where the fact came from.

## Dropped or replaced

| What | Was | Now | Why |
|---|---|---|---|
| Window at +0x6c1c0 to +0x6c1fc | iris decoded one word at +0x6c1c0 that read back its store, and zeros after, on every board | `Gr2Probe.aux_window`: `None` (an Indigo: unmapped, stores logged, reads 0), `Legacy` (iris's Xz and Extreme: exactly as before), `Bytes` (sixteen byte cells that hold their last byte; off for iris) | The IP20 kernel, PROMs, X driver and GL core never touch the range (survey question on the +0x6c1c0 range, `questions/re3.md`). The IP22 kernel's flat-panel interface object does (survey commit f1af046, [binary]): its probe stores 0, 0x55 and 0xaa at +0x6c1e0 + idx and reads each back expecting the same byte, with byte routines at +0x6c1c0, +0x6c1c4 and +0x6c1e0 + idx. *Software expectation*: a byte there holds its value, no richer. `Bytes` is off for iris because a probe that stores and reads back sees a device the board is not configured with: iris's old zero-reading CC1 made that probe fail, and iris reports no panel (its port 1 corona bits are header-only, below). Nothing says what the compare decides, and no IP22 guest was run. Turn it on only after a run shows the guest still boots and reaches X. |
| Board revision, monitor code and fitted-board bytes of the four configuration ports | constants of the engine for iris's Xz (revision 4) and Extreme (6) | `Gr2Probe.ports`, given by the shell; iris's values live in `variant.rs` | The decoding is [binary] (`Gr2Probe`, PROM probe), established; the values belong to the machine. An Indigo reports revision 2 [public], port 0 byte 0xdd, one engine for XS and XS24, two for XZ, four for Elan (inferred from the decode and the postings). |
| HQ2 revision in the status word and in `hq_gepc` | constant 2 | `Gr2Probe.hq_rev` | The Indigo's HQ2 revision answers 0 in the survey's table (inferred); iris keeps 2, and its test needs it non-zero. |
| Geometry engine count | `Gr2Variant::ges` in the engine | `Gr2Probe.ges` | As the ports. XS and XS24 one, XZ two, Elan four, iris's Extreme eight; absent slots answer zero without a bus error [binary]. |
| Host clock in the two stall limits | `Instant` | the shell's time (`Gr2::set_time`) | Not a hardware fact: a paused machine must not time a guest out. |

## Kept, with their support

| Constants | Tag | Support |
|---|---|---|
| Slot window layout: shared RAM at 0, FIFO window +0x40000, microcode RAM +0x60000, HQ2 registers +0x6a000, finish-3 port +0x6b000, board ports +0x6c000, clock data +0x6c020, VC1 +0x6c040, DACs +0x6c0a0 (stride 0x20), XMAPs +0x6c100 (stride 0x20), broadcast +0x6c1a0, GE windows +0x68000 | software expectation ([binary]) | `devices/{hq2,ge7,clock,vc1-express,xmap5,bt457}/registers.toml`. The first GE window (`slot0_ram`) is inferred; the DAC and XMAP instance strides and the slot size are not in the tables read. |
| HQ2 registers: status, numge, fin1, fin2, dmasync, fifo_full_timeout, fifo_empty_timeout, fifo_full, fifo_empty, ge7loaducode, gedma, gepc, unstall, probe word 0xdeadbeef, refresh | software expectation ([binary]) | `devices/hq2/registers.toml` |
| `hq_gepc` (+0x6a06c) and `intr` (+0x6a074) | inferred ([binary]) | as above |
| NetBSD's finish-3 offset +0x6a100 | unknown ([public] NetBSD only) | Kept: iris answers it. No shipped program uses it; the binaries use +0x6b000. |
| Finish flags in status bits 0, 1, 2; `fin1`/`fin2` clear ports; FIN2 raised by pixel-DMA completion and context save | software expectation ([binary]) | host-contract section 1 and 3 |
| Shared-RAM word 0x7fff = "textport microcode running" (`TP_PROBE_ID`) | software expectation ([binary]) | `ge7` `ucode_ready` at +0x1fffc |
| GE7 load and read-back path: staging registers, `ge7loaducode` mask 0x03df_ffff, revision byte at the GE window's word 0xfd (bits 7:5, iris reports 1 = rev B) | software expectation ([binary]; the mask was corrected in the survey review) | `devices/ge7/registers.toml` |
| VC1 ports (command, sram, testreg, addrlo, addrhi, sysctl) and revision 1 | software expectation ([binary]) | `devices/vc1-express/registers.toml`; `xmapmode` (+0x6c044) is unknown and iris stores a byte there |
| XMAP5 ports (mode, clut, addrlo, addrhi, fifostatus), five instances and the broadcast port | software expectation ([binary]) | `devices/xmap5`; `crc` and `bytecount` unknown, `misc` inferred |
| Bt457 ports and the 256-entry palette, read mask | established ([public] datasheet) | `devices/bt457` |
| Pixel clock load on the data port: 17-byte (revision below 4) and 56-bit (revision 4 and up) sequences, recorded only | software expectation ([binary]) | `devices/clock/README.md`; the part and the frequencies are unknown, so the clock is not modelled |
| Slot 417, the R3000 Indigo PROM console image's pixel transfer: direction token, x0, y0, x1, y1, pixels on HQ2_GEDMA, FIN1 | software expectation ([binary]) for the five words and the host's sequence; approximation for the effect | gr2 repository `origami-re` 801e1f9, `platforms/express/pipeline.md` and `questions/hq2.md` entry 12. A word is one pixel (low byte a colour index, rows up from y0), read back as stored, FIN1 raised with the fifth word: where the pixels land, what a transfer does to the textport colour (the model leaves it at the last pixel) and when FIN1 rises on hardware are unknown. |
| Slot 303, the X driver's point list: token 0, an (x, y) pair per point, closed by slot 490 | software expectation ([binary]) for the words the driver sends, the RE3 write order and its constants; inferred that the token word is not an operand, that the two value formulas below hold, that it draws a pixel and that the colour comes from the slot 332 state; approximation for the position | gr2 repository `origami-re` c1028044, `platforms/express/pipeline.md` ("Slots 303 and 354: operands, RE3 writes, flags and senders") and `platforms/express/x-server-tokens.md`. The routine reads two data words, x then y, and the token word is not an operand: slots 304 to 306 read 4, 3 and 3 words, the data words of one element each, so no read is left for the token (inferred from those counts; it settles the operand-role risk the first version of this row carried). RE3 is written in the order `0x08` = `0x8000`, `0x00` = 0, `0x21` and `0x22` = `((state31 - y) XOR 0x800) << 11`, `0x5f` = 2, then after a stall `0x20` = `((state30 + x) XOR 0x800) << 11`. Both formulas are inferred and rest on different stepper options (`--advance` for `0x21`, `0x22`; `--regalu` for `0x20`): each reproduces its value alone, and the two together give a different result, so the combination is unresolved. `state30` and `state31` are probably 0 and 1023 from the X reset routine (the setter, slot 334, is never sent), which gives x placed as sent and y as `1023 - y`: the implemented (x, 1023 - y) placement agrees with this, and stays an approximation. No clip is applied (the line clip box is not used). Neither slot 303 nor 354 raises `fin1` or `fin2`: no reachable microcode word is a finish word and neither slot calls the finish helper (established for the walks; a flag raised by the HQ2 sequencer is not excluded). The only senders are the X server's `expDrawPoints`, `expPolyPoint` and `expZeroPolyArc`. The page's token table still says to consume slot 303 only; its later section says it draws one pixel, and this follows the later section. The first use is logged once (a runtime-only bit, not in snapshots). One X point drawn on a board and read back, with `state30` and `state31` at their reset values, would settle the position and the formulas. |
| Slot 354, the X driver's start-up and fast-line token: six words (the token, dropped, then pattern, x1, y1, x2, y2), consumed with no effect | software expectation ([binary]) for the six-word count, the operand order and the RE3 write order of a first pass; inferred for the stipple reading of `0x6d`; unknown for the other writes and the effect | gr2 repository `origami-re` c1028044, `platforms/express/pipeline.md` ("Slots 303 and 354: operands, RE3 writes, flags and senders"). The token is read and dropped, then the pattern goes to RAM0 `0x24` and x1, y1, x2, y2 to `0x20` to `0x23`. A first pass writes RE3 `0x20`, `0x6d` three times, `0x21`, `0x08` three times, `0x00`, `0x22`, `0x5f` = 2, then `0x6d`; the code from the second `0x6d` onward loops, and the pass count is not fixed. The first and last `0x6d` write is `((pattern << 8) AND 0xffff00) OR 1`, so pattern `0xffff` gives `0x00ffff01`, the reset value (inferred; read as line stipple state). The two middle `0x6d` writes, the end-point values and the pass count are not derived (a gap in the stepper's data path, not in the routine), so no line is drawn and the engine keeps consuming the six words. Neither slot raises `fin1` or `fin2` (see the slot 303 row). The senders are the X server's `expFastLineSD` (a pattern and four coordinates per segment) and `expInitHW`, whose start-up call sends `0xffff` and four zeros, a zero-length solid segment that restores `0x6d`. A short stippled line and a long one, read back, would give the role of `0x6d` and the pass count. |
| RE3 mode word `0x63` bit 21: not decoded; `write_mode_reg` blends from the two factor fields alone (ONE over ZERO is off; codes 6 and 7 count as ONE) | software expectation ([binary]): the driver expects blending with bit 21 clear; RE3's behaviour is inferred; bit 21's own effect is unknown (the IrisGL alpha-test reading is inferred, weak) | gr2 repository `origami-re` c1028044, `platforms/express/arithmetic.md` ("What bit 21 gates"). The GL core sets bit 21 only for source alpha with one minus source alpha, and other factor pairs go out with it clear while the driver still expects blending, so the factor codes alone drive blending. With blending off the core sends the identity factors (ONE, ZERO). The IrisGL alpha function also writes the bit (1 for function 5, 0 for 7, with no reference value), which reads as a reject of source alpha 0; polarity and compare are not shown, so the model ignores the bit. Open: the slot 38 operand (`T_BLEND_FAST`, the bit's only sender) still enables source alpha over one minus source alpha in the model, and tests rely on it, while the reading above makes it at most an alpha-0 reject for the IrisGL alpha function (function 5 sends 1, 7 sends 0, with no slot 37 factors); its effect is unknown and the model is unchanged. Nothing in the engine writes `0x63` (guest blending goes through the private blend operation), so no guest sees the register decode. Supersedes the earlier decode of bit 21 as the blend enable, rated unknown. |
| Lighting and fog use the eye position as the matrix product sends it, with no divide by w: the lit position is `(M x, M y, M z)` of `(x, y, z, w)` and the fog distance is its third component | inferred (static analysis of the 6.5 geometry microcode, no numeric run) | gr2 repository `origami-re` c1028044, `platforms/express/fog.md` ("Lighting, fog and w"). The vertex routine multiplies all four vertex words by four matrix rows, so a w other than 1 reaches it; the lighting code then forms the position from only three rows and no routine reads the reciprocal seed on that vector, and the fog distance is the same vector's third component. For w = 1 and an affine modelview this equals the true eye position; for a four-component vertex with another w, or a projective modelview, a local light's distance and direction and the fog distance differ from the divided values. The shared lighting core divides, so `gl_light::light_vertex` passes it w = 1 (fog already used the undivided z). What the board does for the two- and three-component vertex forms, and whether OpenGL expects the divide, are not settled; a lit `glVertex4f(0, 0, 0, 1)` against `glVertex4f(0, 0, 0, 2)` with a local attenuated light on a board would settle it. |
| Read port and data port are one address, HQ2_GEDMA (+0x6a068) | software expectation ([binary]) | host-contract section 3 |
| Picture size: width from VC1 SRAM half-word 0x9f2 (a 1024-wide mode is stored as 1025), height from registers 0x40 and 0x42 (2 bytes a line), else the monitor code: 1024 by 768 for code 6, 1280 by 1024 otherwise | software expectation ([binary]) for the stores and the code decode; the size from the code is inferred | `devices/vc1-express/README.md` (init steps, timing files), host-contract section 4, `platforms/express/display.md`. A mode smaller than 1280 by 1024 shows the top left corner of iris's composition; where the hardware places it is unknown (approximation). |
| Frame rate in `head_timing`: 72 Hz for monitor codes 1 and 9, 60 Hz for the others except 6 and 14, only while a built-in timing is loaded (VC1 register 0x14 clear, progressive) | inferred | The built-in sets are byte-identical to the shipped `72hz.u` and `60hz.u` (survey, confirmed) and the file names and format ids give the rates. A loaded file, an interlaced mode and codes 6 and 14 give no timing and the shell keeps its own. |
| `HeadTiming`'s clock: a 3.6 MHz virtual clock (50,000 clocks a frame at 72 Hz, 60,000 at 60), `lines` 0 (the total with blanking, unknown), `epoch_ns` -1 | approximation | No pixel clock, line total or blanking is established, and the model has no blanking. Only the frame period is meant. The test `the_size_and_timing_follow_the_vc1_and_the_monitor_code` checks the decode and the rates, not the approximation; a discriminating test needs the survey's line program decoded. |
| Monitor code 6 gives 1024 by 768 at any board revision | inferred | The survey states it for revisions below 4 and elsewhere only "code 6"; harmless for iris (code 0). It matters only before the VC1 is programmed, and the shell sees the size change when the mode registers are written. |
| FIFO window depth 65,536 entries, RE3 queue 65,536, read-port ring 16,384 words | approximation | The hardware FIFO is 64 words [binary]. iris's is deep so a producer never stalls on it; each finish flag is kept honest by the pending-finish counter (clanker/gr2/fin3-must-track-pending-finish.md). |
| FIN2 poll stall and read-port stall limits, 2 s each, in shell time | approximation | Found against IRIX 5.3 and 6.5.22 on iris: the kernel's 100,000 x 1 us poll gives up before a large pixel DMA finishes (clanker/gr2/fin2-wait-must-stall.md). |
| No interrupt line: `irq_levels` is 0 | approximation | The FIFO level drives GIO line 0 (software expectation, [binary]; the level rule inferred). A model that executes no microcode has no fill count to compare, so the PROM's wait for the line to clear never waits. |

## Kept with only the headers behind them

These stay in iris's mounted files until the survey answers the request named. None is in the engine
file, the state file or the C interface.

| Where | What | Survey request that settles it |
|---|---|---|
| `hq2.rs` | Operand layouts of the console tokens; the kernel's context-save and swap tokens and the shared-RAM words they read back; the X server's token names and layouts (the slot numbers come from the X driver) | context switch and swap; token catalogue |
| `gl.rs`, `gl_light.rs` | The token-address modifier bits; the window-clip token's layout; the colour fixed-point format; "blending runs in microcode, no alpha test" | token catalogue |
| `re3.rs`, `re3_jit/` | The register layout and meaning. No shipped program touches +0x6c200 to +0x6c7ff [binary, negative search], so RE3 is an internal interface under iris's names; the window stays for iris's tests and the shell should not map it. Pixel rules (coverage, iterator precision, dither) are approximations. | display composition; RE3 exposure |
| `vc1.rs` | Display-ID table format, cursor encoding and its timing-table offsets, control bits | VC1 |
| `xmap5.rs` | Mode-word fields, colour-map layout and size, cursor colour entries | XMAP5 |
| `gr2comp.rs` | Plane priority and the per-pixel plane layout | display composition |
| `board.rs` | The command FIFO's 63-word depth and the full-line compare, from a shipped developer header (software expectation); the drain rate is an approximation for scale only; the low-water flag and the empty threshold keep no meaning | HQ2 status and interrupts |
| `hq2.rs` | Status bits other than those above | HQ2 status and interrupts |
| `variant.rs`, `Gr2Probe` | iris's board revisions 4 (Xz) and 6 (Extreme), eight engines on the Extreme, HQ2 revision 2, monitor code 0, and port 1 as `0x3e`, whose bits 3:2 are iris's old "no corona" reading, which the survey does not decode; ports 2 and 3 as absent | iris variants (survey request 13: the IP22 and Indy boards) |
| `hq2.rs` | Status bit 13 (a FIFO low-water flag) set on every board, as iris always set it. No IP20 program reads it; the IP22 kernel is not covered by that finding | HQ2 status and interrupts |
| Comment scrub done for the QEMU copy | The comments that named a vendor header, a header section, a vendor source file or an `ignore/` path now say what they mean and cite none of them. The facts they carried are unchanged and still rest on the headers alone where this table says so. What remains are comments naming the shipped GL library and its FIFO layout, which are software expectations from shipped binaries, and iris notes under `clanker/`. | |

Not covered: the HQ2 and GE7 instruction sets (the interpreter is a high-level model, and GE7 microcode is
stored and read back, never run); the identity check of the loaded microcode against the survey's image
hashes (survey request: microcode identity) is not built.

## Vendor names in the mounted files

Kernel, X server and GL library function and field names were looked up in the Library's public roots (NetBSD,
OpenBSD, Linux/MIPS, gxemul, Mesa, published manuals, Usenet, the IRIX artifact and extract roots). A name stays
only where a published document carries it; the rest were replaced with a description of what the code does.

| Name | Where kept | Published source |
|---|---|---|
| `Gr2PixelDma` | `board.rs`, `hq2_tests.rs` | Usenet, message `37416097.182B86B3@northrock.bm` (comp.sys.sgi.hardware): the kernel's "Gr2PixelDma: TIMEOUT gfx DMA did not complete" line |
| `Gr2PcxSwap` | `board.rs`, `gl.rs`, `hq2.rs`, `hq2_tests.rs` | Usenet, messages `3ls3ld$1p16@news.doit.wisc.edu` (comp.sys.sgi.admin) and `1993Nov21.202712.16224@bert.eecs.uic.edu` (comp.sys.sgi.bugs): "Gr2PcxSwap: TIMEOUT gfx context switch did not complete (Start)" |
| `Gr2DestroyDDRN` | `gl.rs`, `hq2_tests.rs` | Usenet, message `1993Nov21.202712.16224@bert.eecs.uic.edu` (comp.sys.sgi.bugs): "Gr2DestroyDDRN: TIMEOUT gfx Context Switch did not complete (Kill)" |
| `Xsgi` | `board.rs`, `gl.rs`, `gr2comp.rs`, `hq2.rs`, `hq2_tests.rs`, `re3.rs`, `vc1.rs`, `xmap5.rs` | the X server's process name, in the crash log of Usenet message `37416097.182B86B3@northrock.bm` |
| `gr_osview` | `gl.rs`, `hq2_tests.rs` | a shipped program: `usr/sbin/gr_osview` in the IRIX 6.5 base media, row `KMM06382` of `library/graphics-missing-acquisition-20260813-metadata/kona-missing-acquisition-cache-manifest.tsv` in origami-docs |
| `libgl.so` | `gl.rs`, `gl_light.rs` | shipped library file name; no symbol of it is named |
| `libglcore` | `gl.rs`, `gl_light.rs`, `gr2comp.rs`, `hq2.rs`, `hq2_tests.rs`, `re3.rs` | shipped library file name; no symbol of it is named |

Removed because no published source was found: about 60 kernel, X server and GL library function, field and
routine names, two clock-table labels, and a vendor header's name and section titles. Where a comment gave a
structure offset or a field path, it now says "block offset" or describes the state in plain words. The
register, token and field constants in code carry names written for this crate; their values are unchanged,
and the table above ("Kept with only the headers behind them") says what each family of values rests on.
