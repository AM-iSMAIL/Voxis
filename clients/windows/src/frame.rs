//! Captured pixels to the frame that is sent, pure: D3D11 readback rows to a
//! packed BGRA image, the full-screen crop, the Private-mode composite (only
//! the target's own window captures on black, nothing else), downscaling,
//! and the 24-bit BGR rows the JPEG encoder takes.

/// Packed 8-bit BGRA, `width * 4` bytes per row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Limit the longer edge before encoding so Windows capture matches the
/// Python brain's 1280px cap and never diverges from model coordinate space.
pub const MAX_EDGE: u32 = 1280;

/// Scale down until neither edge is over `max_edge` (box filter, aspect kept).
pub fn fit(src: Bgra, max_edge: u32) -> Bgra {
    let edge = max_edge.max(1);
    if src.height <= src.width.max(edge) || src.width == 0 {
        return downscale(src, edge);
    }
    // Fix the height directly. A narrow crop may already be one pixel wide.
    let width = ((src.width as u64 * edge as u64) / src.height as u64).max(1) as u32;
    resize(src, width, edge)
}

/// Whether a captured frame's content size has pixels to read. Windows
/// Graphics Capture sends 0x0 (or negative) sizes while a window is
/// minimized or being resized; such a frame is skipped.
pub fn has_pixels(width: i32, height: i32) -> bool {
    width > 0 && height > 0
}

impl Bgra {
    pub fn black(width: u32, height: u32) -> Bgra {
        let mut data = vec![0u8; width as usize * height as usize * 4];
        for px in data.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Bgra { width, height, data }
    }

    /// Rows of a mapped staging texture (`row_pitch` bytes apart, padded).
    pub fn from_rows(width: u32, height: u32, row_pitch: usize, src: &[u8]) -> Result<Bgra, String> {
        let row = width as usize * 4;
        if row_pitch < row || src.len() < row_pitch * (height as usize).saturating_sub(1) + row {
            return Err("capture: short texture readback".into());
        }
        let mut data = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            data.extend_from_slice(&src[y * row_pitch..y * row_pitch + row]);
        }
        Ok(Bgra { width, height, data })
    }

    fn px(&self, x: u32, y: u32) -> &[u8] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        &self.data[i..i + 4]
    }
}

fn clamp_rect(r: [f64; 4], w: u32, h: u32) -> Option<[u32; 4]> {
    let x0 = r[0].floor().max(0.0) as i64;
    let y0 = r[1].floor().max(0.0) as i64;
    let x1 = ((r[0] + r[2]).ceil() as i64).min(w as i64);
    let y1 = ((r[1] + r[3]).ceil() as i64).min(h as i64);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

/// The part of `src` (whose top-left pixel is at global `origin`) inside
/// `region` (global pixels).
pub fn crop(src: &Bgra, origin: [f64; 2], region: [f64; 4]) -> Result<Bgra, String> {
    let local = [region[0] - origin[0], region[1] - origin[1], region[2], region[3]];
    let [x, y, w, h] = clamp_rect(local, src.width, src.height).ok_or("capture: region outside the display")?;
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let start = (row as usize * src.width as usize + x as usize) * 4;
        data.extend_from_slice(&src.data[start..start + w as usize * 4]);
    }
    Ok(Bgra {
        width: w,
        height: h,
        data,
    })
}

/// One captured window of the target: its pixels and where they sit
/// (global pixels, top-left), and the parts of it the plan keeps.
pub struct Layer<'a> {
    pub image: &'a Bgra,
    pub origin: [f64; 2],
    pub keep: [f64; 4],
}

/// Private mode: a black frame of `region`, with each layer's own pixels
/// painted inside its `keep` rect, bottom layer first. Pixels from anything
/// but these per-window captures never enter it.
pub fn composite(region: [f64; 4], layers: &[Layer]) -> Bgra {
    let w = region[2].round().max(1.0) as u32;
    let h = region[3].round().max(1.0) as u32;
    let mut out = Bgra::black(w, h);
    for l in layers {
        let local = [l.keep[0] - region[0], l.keep[1] - region[1], l.keep[2], l.keep[3]];
        let Some([x, y, kw, kh]) = clamp_rect(local, w, h) else {
            continue;
        };
        // Find contiguous source columns, then reuse each span across rows.
        let src_x = |ox: u32| region[0] + ox as f64 - l.origin[0];
        let mut ox = x;
        while ox < x + kw {
            let gx = src_x(ox);
            if !(0.0..l.image.width as f64).contains(&gx) {
                ox += 1;
                continue;
            }
            let sx = gx as u32;
            // Usually one run. With fractional origins the global-to-window
            // calculation can repeat or skip a column at a rounding boundary.
            let limit = (x + kw - ox).min(l.image.width - sx);
            let len = (1..limit).find(|&i| src_x(ox + i) as u32 != sx + i).unwrap_or(limit);
            let bytes = len as usize * 4;
            for oy in y..y + kh {
                let gy = region[1] + oy as f64 - l.origin[1];
                if !(0.0..l.image.height as f64).contains(&gy) {
                    continue;
                }
                let s = (gy as usize * l.image.width as usize + sx as usize) * 4;
                let d = (oy as usize * w as usize + ox as usize) * 4;
                let src = &l.image.data[s..s + bytes];
                let dst = &mut out.data[d..d + bytes];
                for (to, from) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    to[..3].copy_from_slice(&from[..3]); // keep the frame opaque
                }
            }
            ox += len;
        }
    }
    out
}

/// Scale down to at most `max_width` wide (box filter), keeping the aspect.
pub fn downscale(src: Bgra, max_width: u32) -> Bgra {
    if src.width <= max_width {
        return src;
    }
    let w = max_width;
    let h = ((src.height as u64 * w as u64) / src.width as u64).max(1) as u32;
    resize(src, w, h)
}

fn resize(src: Bgra, w: u32, h: u32) -> Bgra {
    let mut data = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        let y0 = y as u64 * src.height as u64 / h as u64;
        let y1 = ((y as u64 + 1) * src.height as u64 / h as u64).max(y0 + 1);
        for x in 0..w {
            let x0 = x as u64 * src.width as u64 / w as u64;
            let x1 = ((x as u64 + 1) * src.width as u64 / w as u64).max(x0 + 1);
            let mut acc = [0u64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = src.px(sx as u32, sy as u32);
                    for c in 0..4 {
                        acc[c] += p[c] as u64;
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let i = (y as usize * w as usize + x as usize) * 4;
            for c in 0..4 {
                data[i + c] = (acc[c] / n) as u8;
            }
        }
    }
    Bgra {
        width: w,
        height: h,
        data,
    }
}

/// 24-bit BGR rows (GUID_WICPixelFormat24bppBGR), each padded to 4 bytes.
/// Returns the stride and the buffer.
pub fn to_bgr24(src: &Bgra) -> (u32, Vec<u8>) {
    let stride = (src.width as usize * 3).div_ceil(4) * 4;
    let mut out = vec![0u8; stride * src.height as usize];
    for y in 0..src.height as usize {
        for x in 0..src.width as usize {
            let s = (y * src.width as usize + x) * 4;
            let d = y * stride + x * 3;
            out[d..d + 3].copy_from_slice(&src.data[s..s + 3]);
        }
    }
    (stride as u32, out)
}

/// 256x160 luma sample grid diff for change gating and 1.0s quiet-stream
/// heartbeats. Matches the macOS `FrameGate` contract (`threshold = 6`).
#[derive(Debug, Clone)]
pub struct FrameGate {
    pub threshold: u8,
    last: Option<Vec<u8>>,
    last_sent_s: Option<f64>,
    heartbeat_s: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameGateDecision {
    Changed([i64; 4]),
    Heartbeat,
    Skip,
}

impl Default for FrameGate {
    fn default() -> Self {
        Self::new(Self::DEFAULT_THRESHOLD)
    }
}

impl FrameGate {
    pub const COLS: usize = 256;
    pub const ROWS: usize = 160;
    pub const DEFAULT_THRESHOLD: u8 = 6;
    pub const DEFAULT_HEARTBEAT_S: f64 = 1.0;

    pub fn new(threshold: u8) -> Self {
        FrameGate {
            threshold,
            last: None,
            last_sent_s: None,
            heartbeat_s: Self::DEFAULT_HEARTBEAT_S,
        }
    }

    pub fn with_heartbeat(mut self, heartbeat_s: f64) -> Self {
        self.heartbeat_s = heartbeat_s.max(0.0);
        self
    }

    pub fn last(&self) -> Option<&[u8]> {
        self.last.as_deref()
    }

    /// Sample a 256x160 luma grid from 32-bit BGRA pixels.
    pub fn grid(bytes: &[u8], width: u32, height: u32, bytes_per_row: usize) -> Vec<u8> {
        let mut out = vec![0u8; Self::COLS * Self::ROWS];
        if width == 0 || height == 0 || bytes_per_row < width as usize * 4 {
            return out;
        }
        let w = width as usize;
        let h = height as usize;
        let required = (h - 1) * bytes_per_row + w * 4;
        if bytes.len() < required {
            return out;
        }
        let xs: Vec<usize> = (0..Self::COLS)
            .map(|c| (w - 1).min((c * w + w / 2) / Self::COLS) * 4)
            .collect();
        for r in 0..Self::ROWS {
            let sy = (h - 1).min((r * h + h / 2) / Self::ROWS);
            let row = &bytes[sy * bytes_per_row..sy * bytes_per_row + w * 4];
            for c in 0..Self::COLS {
                let o = xs[c];
                // BGRA order: B*29 + G*150 + R*77 >> 8
                let luma = ((row[o] as u32 * 29) + (row[o + 1] as u32 * 150) + (row[o + 2] as u32 * 77)) >> 8;
                out[r * Self::COLS + c] = luma as u8;
            }
        }
        out
    }

    pub fn grid_of(img: &Bgra) -> Vec<u8> {
        Self::grid(&img.data, img.width, img.height, img.width as usize * 4)
    }

    /// Feed a luma grid; returns `None` when unchanged, else `[x, y, w, h]`
    /// in `width` x `height` frame pixels. Keeps the previous baseline while
    /// unchanged so small cumulative changes are not lost.
    pub fn feed(&mut self, grid: &[u8], width: u32, height: u32) -> Option<[i64; 4]> {
        if grid.len() != Self::COLS * Self::ROWS {
            return None;
        }
        let Some(prev) = &self.last else {
            self.last = Some(grid.to_vec());
            return Some([0, 0, width as i64, height as i64]);
        };
        if prev.len() != grid.len() {
            self.last = Some(grid.to_vec());
            return Some([0, 0, width as i64, height as i64]);
        }
        let mut min_c = usize::MAX;
        let mut min_r = usize::MAX;
        let mut max_c = 0usize;
        let mut max_r = 0usize;
        let mut changed = false;
        for (i, (&cur, &old)) in grid.iter().zip(prev.iter()).enumerate() {
            if cur.abs_diff(old) > self.threshold {
                let r = i / Self::COLS;
                let c = i % Self::COLS;
                min_c = min_c.min(c);
                max_c = max_c.max(c);
                min_r = min_r.min(r);
                max_r = max_r.max(r);
                changed = true;
            }
        }
        if !changed {
            return None;
        }
        self.last = Some(grid.to_vec());
        let cw = width as f64 / Self::COLS as f64;
        let rh = height as f64 / Self::ROWS as f64;
        let x = (min_c as f64 * cw) as i64;
        let y = (min_r as f64 * rh) as i64;
        let w = ((max_c + 1) as f64 * cw) as i64 - x;
        let h = ((max_r + 1) as f64 * rh) as i64 - y;
        Some([x, y, w.max(1), h.max(1)])
    }

    /// Evaluate whether `img` at timestamp `now_s` should be emitted due to
    /// pixel change or the 1.0s quiet-stream heartbeat.
    pub fn evaluate(&mut self, img: &Bgra, now_s: f64) -> FrameGateDecision {
        let grid = Self::grid_of(img);
        if let Some(rect) = self.feed(&grid, img.width, img.height) {
            self.last_sent_s = Some(now_s);
            return FrameGateDecision::Changed(rect);
        }
        let due = match self.last_sent_s {
            None => true,
            Some(prev) => now_s - prev >= self.heartbeat_s,
        };
        if due {
            self.last_sent_s = Some(now_s);
            FrameGateDecision::Heartbeat
        } else {
            FrameGateDecision::Skip
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.last_sent_s = None;
    }
}

/// Map a screen-space rectangle `[x, y, w, h]` into frame pixels for `region`
/// and `frame_size`, expanded by `pad_px` on each side and clipped to the
/// frame bounds. Returns `None` if it falls outside the frame.
pub fn screen_rect_to_frame_px(
    rect_screen: [f64; 4],
    region: [f64; 4],
    frame_size: [u32; 2],
    pad_px: i64,
) -> Option<[i64; 4]> {
    if region[2] <= 0.0 || region[3] <= 0.0 || frame_size[0] == 0 || frame_size[1] == 0 {
        return None;
    }
    if !rect_screen.iter().all(|v| v.is_finite()) || rect_screen[2] <= 0.0 || rect_screen[3] <= 0.0 {
        return None;
    }
    let sx = frame_size[0] as f64 / region[2];
    let sy = frame_size[1] as f64 / region[3];
    let x0 = ((rect_screen[0] - region[0]) * sx).floor() as i64 - pad_px;
    let y0 = ((rect_screen[1] - region[1]) * sy).floor() as i64 - pad_px;
    let x1 = ((rect_screen[0] + rect_screen[2] - region[0]) * sx).ceil() as i64 + pad_px;
    let y1 = ((rect_screen[1] + rect_screen[3] - region[1]) * sy).ceil() as i64 + pad_px;
    let cx0 = x0.clamp(0, frame_size[0] as i64);
    let cy0 = y0.clamp(0, frame_size[1] as i64);
    let cx1 = x1.clamp(0, frame_size[0] as i64);
    let cy1 = y1.clamp(0, frame_size[1] as i64);
    (cx1 > cx0 && cy1 > cy0).then_some([cx0, cy0, cx1 - cx0, cy1 - cy0])
}

/// Black out every rectangle `[x, y, w, h]` (in frame pixels) inside a packed
/// BGRA buffer before JPEG encoding (opaque black `[0, 0, 0, 255]`).
pub fn redact_bgra(bgra: &mut [u8], width: u32, height: u32, rects_in_frame_px: &[[i64; 4]]) {
    let expected = width as usize * height as usize * 4;
    if width == 0 || height == 0 || bgra.len() < expected {
        return;
    }
    for &[rx, ry, rw, rh] in rects_in_frame_px {
        if rw <= 0 || rh <= 0 {
            continue;
        }
        let x0 = rx.clamp(0, width as i64) as usize;
        let y0 = ry.clamp(0, height as i64) as usize;
        let x1 = rx.saturating_add(rw).clamp(0, width as i64) as usize;
        let y1 = ry.saturating_add(rh).clamp(0, height as i64) as usize;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        for y in y0..y1 {
            let row_start = (y * width as usize + x0) * 4;
            let row_end = (y * width as usize + x1) * 4;
            for px in bgra[row_start..row_end].chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
}

pub fn redact(img: &mut Bgra, rects_in_frame_px: &[[i64; 4]]) {
    redact_bgra(&mut img.data, img.width, img.height, rects_in_frame_px);
}

fn rect_intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

fn rect_contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    const EPS: f64 = 1e-6;
    inner[0] >= outer[0] - EPS
        && inner[1] >= outer[1] - EPS
        && inner[0] + inner[2] <= outer[0] + outer[2] + EPS
        && inner[1] + inner[3] <= outer[1] + outer[3] + EPS
}

/// Deduplicated Private-mode window capture list: each unique `hwnd` appears at
/// most once in bottom-first paint order, with redundant sub-rects caused by
/// overlapping sibling windows removed. Prevents calling `window_image(hwnd)`
/// or compositing duplicate layers multiple times for the same window.
pub fn private_window_layers(order: &[(isize, [f64; 4])], keep: &[[f64; 4]]) -> Vec<(isize, [f64; 4], Vec<[f64; 4]>)> {
    let mut seen_hwnds = Vec::with_capacity(order.len());
    let mut out = Vec::with_capacity(order.len());
    for &(hwnd, rect) in order {
        if seen_hwnds.contains(&hwnd) {
            continue;
        }
        seen_hwnds.push(hwnd);
        let mut parts: Vec<[f64; 4]> = Vec::new();
        for &k in keep {
            let Some(part) = rect_intersect(rect, k) else {
                continue;
            };
            if parts.iter().any(|&existing| rect_contains(existing, part)) {
                continue;
            }
            parts.retain(|&existing| !rect_contains(part, existing));
            parts.push(part);
        }
        if !parts.is_empty() {
            out.push((hwnd, rect, parts));
        }
    }
    out
}

/// Encode a top-down 32-bit BGRA image into a Windows `CF_DIB` payload
/// (40-byte `BITMAPINFOHEADER` + bottom-up 32bpp BGRA pixel rows).
pub fn bgra_to_dib(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("clipboard: empty image".into());
    }
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "clipboard: image dimensions overflow".to_string())?;
    let image_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "clipboard: image dimensions overflow".to_string())?;
    if bgra.len() < image_bytes {
        return Err("clipboard: truncated BGRA buffer".into());
    }
    let total = 40usize
        .checked_add(image_bytes)
        .ok_or_else(|| "clipboard: DIB size overflow".to_string())?;
    let mut dib = Vec::with_capacity(total);
    // BITMAPINFOHEADER (40 bytes, little-endian)
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight (>0 = bottom-up)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&(image_bytes as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    for y in (0..height as usize).rev() {
        let start = y * row_bytes;
        dib.extend_from_slice(&bgra[start..start + row_bytes]);
    }
    Ok(dib)
}

/// Why Windows.Graphics.Capture cannot start, or None when it can (public
/// #1266, from public #1013). `session`: this process's Windows session id;
/// `supported`: what `GraphicsCaptureSession::IsSupported` returned. The
/// check's own error is kept: it used to read as "not supported", which on
/// Windows 11 sent people looking at their Windows version. Session 0 (an
/// SSH or service logon) has no desktop to capture.
pub fn capture_unavailable(session: Option<u32>, supported: Result<bool, String>) -> Option<String> {
    if session == Some(0) {
        return Some(
            "capture: this process runs in Windows session 0 (an SSH or service logon), which has no desktop \
             to capture. Run voxis-windows from a signed-in desktop session, or use --fake"
                .into(),
        );
    }
    match supported {
        Ok(true) => None,
        Ok(false) => Some(
            "capture: Windows says screen capture (Windows.Graphics.Capture) is not available in this session. \
             It needs Windows 10 1903 or later and a desktop with a display driver: a remote, virtual or \
             locked-down session (no GPU or Basic Display Adapter only, capture blocked by policy) can turn it \
             off. Run voxis-windows from the signed-in desktop of this PC, or use --fake to check the rest"
                .into(),
        ),
        Err(e) => Some(format!(
            "capture: the Windows.Graphics.Capture check failed: {e}. Run voxis-windows from the signed-in \
             desktop of this PC, and include this line if you report it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_in_session_zero_names_the_session_not_the_windows_version() {
        let why = capture_unavailable(Some(0), Err("the specified service is not installed".into())).unwrap();
        assert!(why.contains("session 0"), "{why}");
        assert!(!why.contains("1903"), "{why}");
    }

    #[test]
    fn capture_reports_the_real_error_and_what_to_try() {
        assert_eq!(capture_unavailable(Some(7), Ok(true)), None);
        assert_eq!(capture_unavailable(None, Ok(true)), None);
        let off = capture_unavailable(Some(7), Ok(false)).unwrap();
        assert!(
            off.contains("not available in this session") && off.contains("--fake"),
            "{off}"
        );
        let why = capture_unavailable(Some(7), Err("Class not registered (0x80040154)".into())).unwrap();
        assert!(
            why.contains("0x80040154") && why.contains("check failed") && !why.contains("1903"),
            "{why}"
        );
        // A session id that cannot be read does not count as session 0.
        assert!(capture_unavailable(None, Ok(false)).unwrap().contains("not available"));
    }

    #[test]
    fn empty_capture_frames_have_no_pixels() {
        assert!(!has_pixels(0, 720));
        assert!(!has_pixels(1280, 0));
        assert!(!has_pixels(-1, -1));
        assert!(has_pixels(1280, 720));
    }

    #[test]
    fn fit_caps_the_height_of_portrait_frames() {
        // Explicit 1920 cap still fits both axes cleanly.
        for ((w, h), want) in [
            ((2160, 3840), (1080, 1920)),
            ((1600, 2560), (1200, 1920)),
            ((1920, 2880), (1280, 1920)),
            ((1, 2160), (1, 1920)),
            ((2, 4096), (1, 1920)),
            ((1001, 3000), (640, 1920)),
        ] {
            let out = fit(Bgra::black(w, h), 1920);
            assert_eq!((out.width, out.height), want, "{w}x{h} @ 1920");
        }
        // Default Windows MAX_EDGE (1280) matches the Python brain's 1280px limit.
        assert_eq!(MAX_EDGE, 1280);
        for ((w, h), want) in [
            ((3840, 2160), (1280, 720)),
            ((2560, 1440), (1280, 720)),
            ((1920, 1080), (1280, 720)),
            ((2160, 3840), (720, 1280)),
            ((1280, 720), (1280, 720)),
            ((720, 1280), (720, 1280)),
        ] {
            let out = fit(Bgra::black(w, h), MAX_EDGE);
            assert_eq!((out.width, out.height), want, "{w}x{h} @ MAX_EDGE");
        }
    }

    #[test]
    fn fit_averages_rows_even_when_the_width_cannot_shrink() {
        let mut strip = Bgra::black(1, 4);
        for (i, px) in strip.data.chunks_exact_mut(4).enumerate() {
            px[0] = 20 * i as u8;
        }
        let out = fit(strip, 2);
        assert_eq!((out.width, out.height), (1, 2));
        assert_eq!(out.data, [10, 0, 0, 255, 50, 0, 0, 255]);
    }

    #[test]
    fn fit_keeps_both_edges_within_the_cap_and_the_aspect() {
        for w in 1..=40 {
            for h in 1..=40 {
                let src = Bgra::black(w, h);
                let out = fit(src.clone(), 16);
                let got = format!("{w}x{h} -> {}x{}", out.width, out.height);
                if w.max(h) <= 16 {
                    assert_eq!(out, src, "{got}");
                    continue;
                }
                if h <= w {
                    assert_eq!(out, downscale(src, 16), "{got}");
                }
                assert_eq!(out.width.max(out.height), 16, "{got}");
                assert!(out.width.min(out.height) >= 1, "{got}");
                let skew = (out.width * h).abs_diff(out.height * w);
                assert!(skew <= w.max(h), "{got}");
            }
        }
    }

    /// Frame pixel -> global point, the way the session maps a click on
    /// the frame it sent (`Mapping` in the core).
    fn click(region: [f64; 4], out: &Bgra, px: i64, py: i64) -> (f64, f64) {
        voxis_client_core::plan::Mapping {
            region,
            frame: [out.width, out.height],
        }
        .to_global(px, py)
        .unwrap()
    }

    #[test]
    fn clicks_on_a_fitted_portrait_frame_land_on_both_axes() {
        // A 2160x3840 portrait monitor to the right of a 1920-wide one.
        let region = [1920.0, 0.0, 2160.0, 3840.0];
        let old = downscale(Bgra::black(2160, 3840), 1920);
        assert_eq!((old.width, old.height), (1920, 3413));
        let out = fit(Bgra::black(2160, 3840), 1920);
        assert_eq!((out.width, out.height), (1080, 1920));
        // Each frame pixel covers 2x2 screen pixels; its centre is +1.
        assert_eq!(click(region, &out, 0, 0), (1921.0, 1.0));
        assert_eq!(click(region, &out, 540, 960), (1920.0 + 1081.0, 1921.0));
        assert_eq!(click(region, &out, 1079, 1919), (1920.0 + 2159.0, 3839.0));
        // The bottom row of the frame reaches the bottom of the monitor,
        // and a point past the frame is refused rather than clamped.
        let map = voxis_client_core::plan::Mapping {
            region,
            frame: [out.width, out.height],
        };
        assert!(map.to_global(0, 1920).is_err());
        assert!(map.to_global(1080, 0).is_err());
        // With MAX_EDGE=1280, a 2160x3840 portrait monitor maps 720x1280 -> 3x3 global px per frame pixel.
        let out_1280 = fit(Bgra::black(2160, 3840), MAX_EDGE);
        assert_eq!((out_1280.width, out_1280.height), (720, 1280));
        assert_eq!(click(region, &out_1280, 0, 0), (1921.5, 1.5));
        assert_eq!(click(region, &out_1280, 719, 1279), (1920.0 + 2158.5, 3838.5));
        // A narrow crop that does not divide evenly keeps each axis on its own scale.
        let region = [0.0, 0.0, 1001.0, 3000.0];
        let out = fit(Bgra::black(1001, 3000), MAX_EDGE);
        assert_eq!((out.width, out.height), (427, 1280));
        let (x, y) = click(region, &out, 426, 1279);
        assert!(
            (998.0..1001.0).contains(&x) && (2997.0..3000.0).contains(&y),
            "{x},{y}"
        );
    }

    #[test]
    fn clicks_on_a_landscape_frame_map_as_before() {
        let region = [0.0, 0.0, 3840.0, 2160.0];
        let out = fit(Bgra::black(3840, 2160), MAX_EDGE);
        assert_eq!(out, downscale(Bgra::black(3840, 2160), MAX_EDGE));
        assert_eq!((out.width, out.height), (1280, 720));
        assert_eq!(click(region, &out, 0, 0), (1.5, 1.5));
        assert_eq!(click(region, &out, 640, 360), (1921.5, 1081.5));
        assert_eq!(click(region, &out, 1279, 719), (3838.5, 2158.5));
        // Left secondary 1920x1080 monitor scales smoothly to 1280x720 with origin preserved.
        let region = [-1920.0, 0.0, 1920.0, 1080.0];
        let out = fit(Bgra::black(1920, 1080), MAX_EDGE);
        assert_eq!((out.width, out.height), (1280, 720));
        assert_eq!(click(region, &out, 0, 0), (-1920.0 + 0.75, 0.75));
        assert_eq!(click(region, &out, 640, 360), (-960.0 + 0.75, 540.75));
    }

    fn solid(w: u32, h: u32, bgr: [u8; 3]) -> Bgra {
        let mut b = Bgra::black(w, h);
        for px in b.data.chunks_exact_mut(4) {
            px[..3].copy_from_slice(&bgr);
        }
        b
    }

    #[test]
    fn readback_strips_row_padding() {
        let mut rows = vec![0u8; 2 * 16];
        rows[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        rows[16..24].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let b = Bgra::from_rows(2, 2, 16, &rows).unwrap();
        assert_eq!(b.data, (1..=16).collect::<Vec<u8>>());
        assert!(Bgra::from_rows(2, 2, 4, &rows).is_err());
        assert!(Bgra::from_rows(2, 3, 16, &rows).is_err());
    }

    #[test]
    fn crop_takes_the_region_from_a_display_with_an_origin() {
        let mut d = solid(4, 2, [0, 0, 0]);
        let (x, y, width) = (3, 1, 4);
        d.data[(y * width + x) * 4] = 77; // pixel (3, 1)
        let c = crop(&d, [-4.0, 0.0], [-1.0, 1.0, 1.0, 1.0]).unwrap();
        assert_eq!((c.width, c.height, c.data[0]), (1, 1, 77));
        assert!(crop(&d, [0.0, 0.0], [10.0, 10.0, 5.0, 5.0]).is_err());
    }

    #[test]
    fn composite_holds_only_the_target_windows_on_black() {
        let red = solid(4, 4, [0, 0, 255]);
        let blue = solid(4, 4, [255, 0, 0]);
        // Region 10x6 at (100, 100). Red window at (101, 101), blue at (104, 102) on top of it.
        let layers = [
            Layer {
                image: &red,
                origin: [101.0, 101.0],
                keep: [101.0, 101.0, 4.0, 4.0],
            },
            Layer {
                image: &blue,
                origin: [104.0, 102.0],
                keep: [104.0, 102.0, 4.0, 4.0],
            },
        ];
        let out = composite([100.0, 100.0, 10.0, 6.0], &layers);
        let at = |x: usize, y: usize| out.data[(y * 10 + x) * 4..(y * 10 + x) * 4 + 3].to_vec();
        assert_eq!((out.width, out.height), (10, 6));
        assert_eq!(at(0, 0), vec![0, 0, 0], "padding is black");
        assert_eq!(at(1, 1), vec![0, 0, 255]);
        assert_eq!(at(4, 2), vec![255, 0, 0], "upper window wins");
        assert_eq!(at(9, 0), vec![0, 0, 0]);
        // A keep rect larger than the capture: the uncaptured part stays black.
        let small = solid(1, 1, [9, 9, 9]);
        let out = composite(
            [0.0, 0.0, 3.0, 1.0],
            &[Layer {
                image: &small,
                origin: [0.0, 0.0],
                keep: [0.0, 0.0, 3.0, 1.0],
            }],
        );
        assert_eq!(&out.data[..3], &[9, 9, 9]);
        assert_eq!(&out.data[4..7], &[0, 0, 0]);
    }

    #[test]
    fn composite_keeps_lower_pixels_outside_the_upper_capture() {
        let region = [-3.0, -1.0, 5.0, 3.0];
        let lower = solid(5, 3, [9, 7, 8]);
        let mut upper = solid(3, 2, [0, 7, 8]);
        for (i, pixel) in upper.data.chunks_exact_mut(4).enumerate() {
            pixel[0] = i as u8 + 1;
            pixel[3] = 0;
        }
        // The upper window's keep rect is larger than its captured pixels.
        let layers = [
            Layer {
                image: &lower,
                origin: [-3.0, -1.0],
                keep: region,
            },
            Layer {
                image: &upper,
                origin: [-2.0, -1.0],
                keep: region,
            },
        ];
        let out = composite(region, &layers);
        let expected = [9, 1, 2, 3, 9, 9, 4, 5, 6, 9, 9, 9, 9, 9, 9];
        let pixels: Vec<_> = expected.into_iter().flat_map(|blue| [blue, 7, 8, 255]).collect();
        assert_eq!(out.data, pixels);
    }

    #[test]
    fn composite_keeps_the_pixel_mapping_at_fractional_origins() {
        let mut image = solid(7, 1, [0, 0, 0]);
        for (i, pixel) in image.data.chunks_exact_mut(4).enumerate() {
            pixel[0] = i as u8 + 1;
        }
        let layer = Layer {
            image: &image,
            origin: [0.1, 0.0],
            keep: [1.1, 0.0, 5.0, 1.0],
        };
        // At x=4, (0.1 + 4) - 0.1 rounds just below 4, repeating column 3.
        let out = composite([0.1, 0.0, 7.0, 1.0], &[layer]);
        let blue: Vec<_> = out.data.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(blue, [0, 2, 3, 4, 4, 6, 0]);
    }

    /// The per-pixel compositor `composite` replaced: one window lookup per
    /// pixel. The column runs must give the same bytes.
    fn composite_per_pixel(region: [f64; 4], layers: &[Layer]) -> Bgra {
        let w = region[2].round().max(1.0) as u32;
        let h = region[3].round().max(1.0) as u32;
        let mut out = Bgra::black(w, h);
        for l in layers {
            let local = [l.keep[0] - region[0], l.keep[1] - region[1], l.keep[2], l.keep[3]];
            let Some([x, y, kw, kh]) = clamp_rect(local, w, h) else {
                continue;
            };
            for oy in y..y + kh {
                for ox in x..x + kw {
                    let gx = region[0] + ox as f64 - l.origin[0];
                    let gy = region[1] + oy as f64 - l.origin[1];
                    if gx < 0.0 || gy < 0.0 || gx >= l.image.width as f64 || gy >= l.image.height as f64 {
                        continue;
                    }
                    let src = l.image.px(gx as u32, gy as u32);
                    let i = (oy as usize * w as usize + ox as usize) * 4;
                    out.data[i..i + 3].copy_from_slice(&src[..3]);
                }
            }
        }
        out
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A whole number in [-span, span] plus a fraction. Region and
        /// origins share these fractions, so global-to-window positions land
        /// just below or above whole columns as often as they do on screen.
        fn coord(&mut self, span: u64) -> f64 {
            const FRACTIONS: [f64; 8] = [0.0, 0.0, 0.1, 0.2, 0.25, 0.3, 0.7, 0.9];
            let whole = (self.next() % (2 * span + 1)) as f64 - span as f64;
            whole + FRACTIONS[(self.next() % 8) as usize]
        }
    }

    #[test]
    fn composite_matches_the_per_pixel_mapping_on_random_layouts() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..2_000 {
            let region = [
                r.coord(50),
                r.coord(50),
                r.coord(30).abs() + 1.0,
                r.coord(20).abs() + 1.0,
            ];
            let images: Vec<Bgra> = (0..1 + r.next() % 3)
                .map(|_| {
                    let (w, h) = (1 + r.next() % 40, 1 + r.next() % 30);
                    let data = (0..w * h * 4).map(|_| r.next() as u8).collect();
                    Bgra {
                        width: w as u32,
                        height: h as u32,
                        data,
                    }
                })
                .collect();
            let layers: Vec<Layer> = images
                .iter()
                .map(|image| Layer {
                    image,
                    origin: [r.coord(60), r.coord(60)],
                    keep: [r.coord(60), r.coord(60), r.coord(45).abs(), r.coord(45).abs()],
                })
                .collect();
            assert_eq!(
                composite(region, &layers).data,
                composite_per_pixel(region, &layers).data,
                "region {region:?}"
            );
        }
    }

    #[test]
    fn downscale_keeps_aspect_and_averages() {
        let mut b = solid(4, 2, [0, 0, 0]);
        b.data[0] = 200; // (0,0) blue 200
        let d = downscale(b.clone(), 2);
        assert_eq!((d.width, d.height), (2, 1));
        assert_eq!(d.data[0], 50, "four pixels averaged");
        assert_eq!(downscale(b.clone(), 1920), b, "small frames untouched");
    }

    #[test]
    fn bgr24_rows_are_padded_to_four_bytes() {
        let (stride, buf) = to_bgr24(&solid(3, 2, [1, 2, 3]));
        assert_eq!(stride, 12);
        assert_eq!(&buf[..9], &[1, 2, 3, 1, 2, 3, 1, 2, 3]);
        assert_eq!(buf.len(), 24);
    }

    #[test]
    fn frame_gate_detects_small_changes_and_emits_quiet_heartbeat() {
        let mut gate = FrameGate::default();
        assert_eq!(gate.threshold, 6);
        let a = solid(1280, 800, [40, 40, 40]);
        assert_eq!(gate.evaluate(&a, 0.0), FrameGateDecision::Changed([0, 0, 1280, 800]));
        // Identical frame within 1.0s is skipped.
        assert_eq!(gate.evaluate(&a, 0.5), FrameGateDecision::Skip);
        // Sub-threshold change (<= 6 luma) does not trigger changed_rect and keeps baseline.
        let subtle = solid(1280, 800, [44, 44, 44]);
        assert_eq!(gate.evaluate(&subtle, 0.8), FrameGateDecision::Skip);
        // 1.0s quiet-stream heartbeat fires once.
        assert_eq!(gate.evaluate(&a, 1.0), FrameGateDecision::Heartbeat);
        assert_eq!(gate.evaluate(&a, 1.5), FrameGateDecision::Skip);
        // A small 10x10 edit near (640, 400) exceeding threshold triggers Changed(rect).
        let mut edited = a.clone();
        for y in 395..410 {
            for x in 635..650 {
                let i = (y * 1280 + x) * 4;
                edited.data[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        match gate.evaluate(&edited, 1.6) {
            FrameGateDecision::Changed([x, y, w, h]) => {
                assert!(x <= 645 && x + w >= 635, "x={x} w={w}");
                assert!(y <= 405 && y + h >= 395, "y={y} h={h}");
                assert!(w < 200 && h < 200, "localized rect, got {w}x{h}");
            }
            other => panic!("expected Changed, got {other:?}"),
        }
    }

    #[test]
    fn redact_bgra_blacks_out_rects_and_pads_screen_coords() {
        let mut img = solid(10, 10, [100, 150, 200]);
        let r = screen_rect_to_frame_px([104.0, 104.0, 2.0, 2.0], [100.0, 100.0, 10.0, 10.0], [10, 10], 2).unwrap();
        assert_eq!(r, [2, 2, 6, 6]);
        redact(&mut img, &[r]);
        // Outside rect stays original color
        assert_eq!(img.px(1, 1), &[100, 150, 200, 255]);
        assert_eq!(img.px(8, 8), &[100, 150, 200, 255]);
        // Inside padded rect is opaque black
        for y in 2..8 {
            for x in 2..8 {
                assert_eq!(img.px(x, y), &[0, 0, 0, 255], "pixel ({x},{y})");
            }
        }
        // Out-of-bounds rect clips safely without panic
        redact_bgra(&mut img.data, 10, 10, &[[-5, -5, 7, 7]]);
        assert_eq!(img.px(0, 0), &[0, 0, 0, 255]);
        assert_eq!(img.px(1, 1), &[0, 0, 0, 255]);
        assert_eq!(img.px(9, 9), &[100, 150, 200, 255]);
    }

    #[test]
    fn private_window_layers_deduplicates_overlapping_windows() {
        let w1 = [100.0, 100.0, 500.0, 400.0];
        let w2 = [200.0, 150.0, 300.0, 200.0]; // overlaps inside w1
        let order = [(1, w1), (2, w2), (1, w1)]; // even duplicate hwnd in order
        let keep = [w1, w2];
        let layers = private_window_layers(&order, &keep);
        assert_eq!(layers.len(), 2, "each hwnd captured at most once: {layers:?}");
        assert_eq!(layers[0], (1, w1, vec![w1]));
        assert_eq!(layers[1], (2, w2, vec![w2]));
    }

    #[test]
    fn bgra_to_dib_builds_valid_bottom_up_header_and_rows() {
        let mut img = solid(2, 2, [0, 0, 0]);
        // Top row (y=0): blue=[10,20,30,255], [11,21,31,255]
        img.data[0..8].copy_from_slice(&[10, 20, 30, 255, 11, 21, 31, 255]);
        // Bottom row (y=1): [40,50,60,255], [41,51,61,255]
        img.data[8..16].copy_from_slice(&[40, 50, 60, 255, 41, 51, 61, 255]);
        let dib = bgra_to_dib(2, 2, &img.data).unwrap();
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        // Bottom row comes first in DIB
        assert_eq!(&dib[40..48], &[40, 50, 60, 255, 41, 51, 61, 255]);
        assert_eq!(&dib[48..56], &[10, 20, 30, 255, 11, 21, 31, 255]);
    }
}
