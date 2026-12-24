//! The screen a graphics board hands the display thread: a finished frame
//! and the copy of it screenshots, VNC and frame requests read.

/// Row stride of every display buffer, in pixels.
pub const FB_STRIDE: usize = 2048;
/// Rows of the display buffers and output textures: the tallest frame a
/// board can hand over (Newport and GR2 use the first 1024; IMPACT's
/// 1600x1200 modes need more).
pub const FB_MAX_H: usize = 2048;

/// A board's composed frame. Every board composes its own picture into
/// `fb_rgb` (rows of `FB_STRIDE` words, `0xAABBGGRR` with R in the low
/// byte); the display thread shows it through the installed renderer and
/// copies it to `rgba` for the readers that ask.
pub struct Screen {
    /// Visible size of the frame in `fb_rgb`.
    pub width:  usize,
    pub height: usize,
    /// The finished frame.
    pub fb_rgb: Vec<u32>,
    /// The last frame a reader asked for (screenshots, VNC, CI pixel reads),
    /// in the same layout.
    pub rgba: Vec<u32>,
    /// The picture did not change since the last present: only the status
    /// bar may be new, and a renderer that still holds the picture need not
    /// upload it again.
    pub status_bar_only: bool,
    /// Bumped each time `rgba` is rewritten with a composed frame, so frame
    /// consumers (VNC) can skip unchanged ones without comparing pixels.
    pub frame_seq: u64,
    /// The head's overlay (introspection drawn over the picture), stride
    /// `FB_STRIDE`, 0xAABBGGRR with alpha: transparent where nothing is
    /// shown. A window blends it over the frame; screenshots and VNC never
    /// see it. Empty until a head first draws one.
    pub overlay: Vec<u32>,
    /// The head drew an overlay for this frame (`Head::overlay`).
    pub overlay_on: bool,
}

impl Screen {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            fb_rgb: vec![0u32; FB_STRIDE * FB_MAX_H],
            rgba: vec![0u32; FB_STRIDE * FB_MAX_H],
            status_bar_only: false,
            frame_seq: 0,
            overlay: Vec::new(),
            overlay_on: false,
        }
    }

    /// The overlay to blend over this frame, when the head drew one.
    pub fn overlay(&self) -> Option<&[u32]> {
        (self.overlay_on && !self.overlay.is_empty()).then_some(&self.overlay[..])
    }

    /// The overlay buffer for a head to draw into, made on first use.
    pub fn overlay_buffer(&mut self) -> &mut Vec<u32> {
        if self.overlay.is_empty() {
            self.overlay = vec![0u32; FB_STRIDE * FB_MAX_H];
        }
        &mut self.overlay
    }
}

/// Blend `overlay` (0xAABBGGRR, source alpha) over `frame` into `out`,
/// `width` x `height` of rows of `FB_STRIDE`, as the windows blend the
/// overlay texture. For front ends that compose on the CPU.
pub fn blend_overlay(frame: &[u32], overlay: &[u32], width: usize, height: usize, out: &mut [u32]) {
    for y in 0..height {
        let row = y * FB_STRIDE..y * FB_STRIDE + width;
        for ((o, f), d) in overlay[row.clone()].iter().zip(&frame[row.clone()]).zip(&mut out[row]) {
            let a = o >> 24;
            *d = match a {
                0 => *f,
                0xFF => *o,
                _ => {
                    let mix = |shift: u32| {
                        let (s, d) = ((o >> shift) & 0xFF, (f >> shift) & 0xFF);
                        ((s * a + d * (255 - a) + 127) / 255) << shift
                    };
                    0xFF00_0000 | mix(16) | mix(8) | mix(0)
                }
            };
        }
    }
}

impl Default for Screen {
    fn default() -> Self { Self::new() }
}

/// Write tightly packed 8-bit `color` rows of `w` x `h` as a PNG, through a temporary name, so a
/// reader never sees half a file and a failed write (seen by `finish`) keeps the old one.
pub fn write_png(path: &std::path::Path, w: u32, h: u32, color: png::ColorType, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let written = (|| -> std::io::Result<()> {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&tmp)?), w, h);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        let mut out = enc.write_header()?;
        out.write_image_data(data)?;
        out.finish()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Write `w` x `h` words from `px`, rows `stride` words apart, as an RGB PNG.
/// Each word is `0xAABBGGRR`: red is the low byte.
pub fn write_png_words(path: impl AsRef<std::path::Path>, px: &[u32], stride: usize, w: usize, h: usize) -> std::io::Result<()> {
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for &p in &px[y * stride..y * stride + w] {
            rgb.extend_from_slice(&[p as u8, (p >> 8) as u8, (p >> 16) as u8]);
        }
    }
    write_png(path.as_ref(), w as u32, h as u32, png::ColorType::Rgb, &rgb)
}

/// Save the composited rgba buffer as a PNG file.
/// `rgba` uses 0xFFBBGGRR (GL-native); swap R↔B when writing PNG.
pub fn save_screenshot(path: &str, rgba: &[u32], width: usize, height: usize) -> Result<(), String> {
    let mut rows: Vec<u8> = Vec::with_capacity(height * width * 3);
    for y in 0..height {
        for x in 0..width {
            let px = rgba[y * 2048 + x];
            rows.push(( px        & 0xFF) as u8);
            rows.push(((px >>  8) & 0xFF) as u8);
            rows.push(((px >> 16) & 0xFF) as u8);
        }
    }
    write_png(std::path::Path::new(path), width as u32, height as u32, png::ColorType::Rgb, &rows).map_err(|e| e.to_string())
}

/// Save tight `0xAABBGGRR` pixels (row length `w`) as an RGB PNG, cropped to
/// `crop` (x, y, w, h) when given.
pub fn save_png(path: &str, px: &[u32], w: usize, h: usize, crop: Option<(usize, usize, usize, usize)>) -> Result<(usize, usize), String> {
    let (cx, cy, cw, ch) = crop.unwrap_or((0, 0, w, h));
    if cw == 0 || ch == 0 || cx + cw > w || cy + ch > h {
        return Err(format!("crop {cx},{cy} {cw}x{ch} is outside the {w}x{h} screen"));
    }
    let mut rgb = Vec::with_capacity(cw * ch * 3);
    for y in cy..cy + ch {
        for &p in &px[y * w + cx..y * w + cx + cw] {
            rgb.extend_from_slice(&[p as u8, (p >> 8) as u8, (p >> 16) as u8]);
        }
    }
    write_png(std::path::Path::new(path), cw as u32, ch as u32, png::ColorType::Rgb, &rgb)
        .map_err(|e| format!("{path}: {e}"))?;
    Ok((cw, ch))
}

#[cfg(all(test, target_os = "linux"))]
mod png_tests {
    use super::*;

    // /dev/full behind the temporary name fails the last buffered write.
    #[test]
    fn a_write_that_fails_at_the_last_flush_keeps_the_old_file() {
        let path = std::env::temp_dir().join(format!("iris-png-full-{}.png", std::process::id()));
        let tmp = std::path::PathBuf::from(format!("{}.tmp", path.display()));
        std::fs::write(&path, b"old").unwrap();
        std::os::unix::fs::symlink("/dev/full", &tmp).unwrap();
        let written = write_png(&path, 1, 1, png::ColorType::Rgb, &[0, 0, 0]);
        // Never read through a symlink: /dev/full returns zeros without end.
        let regular = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file());
        let kept = regular.then(|| std::fs::read(&path).unwrap());
        let left = std::fs::symlink_metadata(&tmp).is_ok();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&tmp);
        assert!(written.is_err(), "the failed flush is reported");
        assert_eq!(kept.as_deref(), Some(&b"old"[..]));
        assert!(!left, "no temporary behind");
    }
}
