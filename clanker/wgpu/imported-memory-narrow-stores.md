# Narrow pixel stores into imported memory: one invocation owns each word, and it costs no more per byte

Status: measure, 2026-12-04, `src/wgpu/shaders/mem_imported.wgsl`, `src/wgpu/tests/narrow.rs`.

**Rule.** A kernel that writes 8- or 16-bit pixels into imported guest
RAM gives every 32-bit word to one invocation and stores it with
`imp_store16x2` or `imp_store8x4`. `imp_store8`/`imp_store16` rewrite the
word, so pixels x and x+1 from two invocations lose one of them. The
accessors use no atomics on imported memory (a test checks), so ownership
is the fix.

**Owning a word.** Dispatch over words, not pixels: work out which lanes
of the word lie inside the span or tile, pass that as the mask. Only the
ends of a span have a partial mask, and only those read the word. The
rect kernels in `tests/narrow.wgsl` are the pattern. Two workgroups must
not share a word: 8-pixel tiles of 16-bit pixels hold whole words when
the row base is word aligned (inference, not tested), and do not at a
base that is 2 mod 4.

**Measured (RTX 4090 GPU 0, PCIe Gen 4 x16 in the one run sampled, host
1-minute load average 358 to 382, three runs of 15 interleaved rounds).**
`narrow_store_timing`, an ignored test: one fill of P pixels from address
0, in imported memory and in a video-memory buffer, submit to wait.
- Imported, 1280x1024 pixels: 32-bit stores 1.04 to 3.15 ms, word-owning
  16-bit 0.53 to 1.61 ms. The 16-bit fill takes 0.45 to 0.55 of the 32-bit
  time at every size tried (640x480, 1280x1024, 16 Mi pixels), which is the
  same time per byte: 3.8 to 4.8 GiB/s in runs 2 and 3, 1.5 to 1.7 GiB/s in
  run 1. Run 1 is three times slower throughout and the cause is unknown;
  the ratios hold in all three.
- Read-modify-write 16-bit stores, one invocation per pixel, took 1.00 to
  1.05 of the word-owning time and left one half of every word unwritten
  (every word wrong at every size on the 4090; all but at most 4 on lavapipe).
  They are not faster, only wrong.
- Video memory, same sizes: 0.01 to 0.24 ms, close to the 0.008 to
  0.045 ms of an empty dispatch at the small sizes, so those ratios (0.66
  to 0.91 for word-owning over 32-bit) are not reliable. Only the
  imported rows are evidence.

**Not measured.** A CPU writing the same words meanwhile; AMD, Intel and
Metal; a mask that is partial on every word (the cost of the reads).

Raw output and the host's GPU samples: `/storage/nvme/origami/evidence/graphics-round4-20261204/narrow-stores.md`.
