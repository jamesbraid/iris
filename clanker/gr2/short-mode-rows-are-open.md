# Which rows a short GR2 screen format shows is open

Status: open (2026-12-25). IRIX 6.5.22 on an emulated Indigo2 XZ, `setmon` to
`iris3k` (1024x768). The model composes 1280x1024 in every mode.

## Measured in the model

- The kernel text port fills composed rows 256..1023: its full-screen fill is
  `PUC_RECTI2D (0,0)-(1024,767)`, counted from the bottom, and the login box is
  centred in it. Inferred: the kernel treats frame-buffer rows 0..767 as the
  screen.
- After an X restart the root window is 1025x768 and sits in composed rows
  0..767: an override-redirect window at +0+0 is at (0,0), one at -0-0 ends at
  (1025,768). This is the model's doing: `hq2.rs` flips X tokens with a
  constant (`SCREEN_H`, 1024).
- Each `setmon` to this mode makes the kernel queue HQ2 slot 2 with
  `0x6c, 767`. The model ignores it.

## What the guest programs

- Display-ID frame table (VC1 register 0x40 to 0x42): the kernel's is at
  0x0D00..0x1300 and a restarted X server writes its own at 0x0B00..0x1100.
  Both are 768 entries, one a raster line. Inferred: it selects no
  frame-buffer rows.
  `setmon` under an X server with its own table leaves the kernel's start and
  the server's end, 512 entries.
- Width word, SRAM 0x9F2: 1025.
- Timing tables: 768 picture lines of 813 right after `setmon -n`. **After
  `stopgfx`/`startgfx` or an X restart the loaded timing is the 60 Hz one,
  1025 picture lines of 1065**, while the width word, the frame table and the
  X screen stay 768 high: the guest itself then drives a 1024-line raster.

## The pointer contradicts the obvious reading

The kernel writes the cursor's y register as timing offset - hot spot +
pointer y + max(0, pointer y + height - 1024), so with height 768 the cursor
is on raster line y - 256, clamped at 0.

- Running X server after `setmon` (still 1280x1024): right if the raster shows
  X rows 256..1023, which is rows 0..767 counted from the bottom.
- X restarted at 1025x768: X reports y in 0..767, and y below 256 all land on
  line 0. If the screen starts at X's line 0, the cursor is 256 lines above the
  pointer. If it shows the bottom rows, the two agree from line 256 down, but
  X's top 256 lines are not visible.

The reverse-engineering notes (gr2, devices/vc1-express/README.md, "Where
short pictures sit") read short CRT modes as the bottom rows and the pointer
as counted in a 1024-line space. The second half does not hold for the
restarted server here.

## What would settle it

- Whether the GE7 routines move X drawing by the slot 2 value (inferred role:
  the screen's top row), from the microcode.
- What the X server hands the kernel as pointer y in a 768-line mode, or a
  photograph of a real board at 1024x768.
