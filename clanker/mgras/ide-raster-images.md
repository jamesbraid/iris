# IMPACT: the diagnostic's images put triangle row j at y = j + 1

The Octane diagnostic (IP30 `ide`, `mg_color_tri`) stores what its triangles must read back. The stored images fit
row j sampled at y = j + 1, columns at pixel centres, and the colour start value at pixel xs of the top scanline. This
is a fit to the images (inferred), not a documented rule; ties on the left, top and bottom edges are unknown. The GE11
stand-in (`gl.rs`) compensates the half pixel so OpenGL drawing keeps pixel centres. A pixel exactly on an edge can
differ from before (rounding of the half-row x start); shared edges still draw once. A change to triangle setup must
keep the diagnostic triangle test in `rss.rs`.

Source: gr4 `devices/mgras/ide-raster-tests.md`, "What the stored images show".
