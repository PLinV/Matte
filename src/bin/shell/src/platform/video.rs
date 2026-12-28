//! Video under the UI.
//!
//! While something plays, the player's frames (the ring of
//! `matte_media::video`) are the bottom layer and the UI is drawn over them:
//! Slint renders into a transparent overlay (it still only redraws what
//! changed), and at each refresh the frame that is due by the media clock
//! is written into the scanout buffer in one pass, the overlay blended over
//! it only on the rows where the UI paints something (the controls, a
//! toast, a dialog). Those rows are blended in a cached row buffer: the
//! scanout buffer is write-combined, never read back. Nothing is composed
//! when neither the frame nor the UI changed.
//!
//! While the TV is in HDR the frames are 10-bit (XRGB2101010) in its
//! signal, and the UI, which is SDR, is converted into it
//! (`matte_display::hdr::SdrInHdr`) when Slint redraws it, not for every
//! frame: blending is then integer arithmetic.
//!
//! Where the GPU draws the UI, the frame is drawn under it by the GPU
//! instead when no plane shows it (decision 0044): the pixels uploaded, or
//! the decoder's surface imported and converted (HDR tone-mapped) by a
//! shader, the subtitles over it ([`VideoLayer::gl_draw`]). While the TV
//! is in HDR, the GPU's final pass puts them in a 10-bit buffer as they are
//! (in the signal already) and converts the UI over them. When a plane
//! shows the frame, the GPU draws the UI plane's buffer too, the UI over
//! the subtitles ([`VideoLayer::gl_draw_subtitles`],
//! [`VideoLayer::present_planes_gpu`]): no pixel of the UI goes through the
//! CPU.
//!
//! A ring of plane frames (decision 0017) holds no pixels: each frame is a
//! decoder surface of the player, a DMA-BUF taken from it with
//! `pidfd_getfd` and made a framebuffer once, put on the video plane as it
//! is. The UI goes on the plane above, converted into that plane's buffer
//! only on the rows that changed, over the frame's subtitles (a layer the
//! player draws into the ring when they change). If the display refuses a frame there,
//! the layer says so ([`PlaneOutcome::Refused`]) and composes black and the
//! UI until the player sends pixels again.

use slint::platform::software_renderer::PremultipliedRgbaColor;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};
use matte_display::hdr::{Eotf, SdrInHdr};
use matte_display::kms::{Dmabuf, GpuBuffer, KmsDisplay, Placement, UiPlane, VideoFb};
use matte_media::video::{mono_ns, Encoding, Kind, Pick, Ring, SubtitleLayer};

mod gl;
mod planes;
#[cfg(test)]
mod tests;

const CLEAR: PremultipliedRgbaColor = PremultipliedRgbaColor {
    red: 0,
    green: 0,
    blue: 0,
    alpha: 0,
};

pub struct VideoLayer {
    ring: Ring,
    bounds: Option<[u32; 4]>,
    /// The UI, premultiplied RGBA, at the screen's size.
    pub overlay: Vec<PremultipliedRgbaColor>,
    /// Rows where the overlay has something.
    rows: Vec<bool>,
    width: usize,
    height: usize,
    shown: Option<usize>,
    /// One row being blended (cached memory).
    row: Vec<u32>,
    /// The overlay must be drawn whole (just started).
    pub fresh: bool,
    stats: (u64, u64, Instant),
    /// Since the start: frames shown, dropped, and the summed lateness of
    /// shown frames at the moment they were picked (µs).
    pub totals: FrameTotals,
    /// The TV's HDR signal: frames are 10-bit in it, the UI is converted.
    hdr: Option<SdrInHdr>,
    /// In HDR: the UI converted into the signal, premultiplied 10-bit
    /// (XRGB2101010; alpha is the overlay's), kept up to date as Slint
    /// redraws, and the colours converted so far (a UI has few).
    ui_hdr: Vec<u32>,
    colours: ColourCache,
    /// Plane rings: the player's process, the surfaces made framebuffers
    /// (for table generation `table_gen`), the placements the display took.
    pidfd: Option<OwnedFd>,
    table_gen: u64,
    imported: Vec<Option<VideoFb>>,
    accepted: Vec<Accepted>,
    /// Rows of the UI plane's two buffers still to be written (bit 0 and 1:
    /// the buffer drawn into on even and odd UI presents).
    ui_dirty: Vec<u8>,
    ui_parity: usize,
    /// The video plane is in use (frames went up that way).
    on_plane: bool,
    /// The subtitles in the UI plane's buffers (under the UI).
    subtitles: Option<SubtitleLayer>,
    /// The display refused this ring's frames: compose without them.
    refused: bool,
    /// Composed by the GPU (decision 0044): the surfaces imported for it
    /// (for table generation `gl_gen`), what the textures hold (the slot
    /// and time of the pixels, the subtitles).
    gl: bool,
    gl_surfaces: Vec<Option<matte_gl::compose::Surface>>,
    gl_gen: u64,
    gl_pixels: Option<(usize, i64)>,
    gl_subs: Option<SubtitleLayer>,
    /// The GPU can't draw the player's surfaces (why): the player is to
    /// send pixels ([`Self::take_gl_refused`]).
    gl_refused: Option<String>,
}

/// A kind of picture the display took on its video plane: format, table
/// generation, source and screen rectangles.
type Accepted = (u32, u64, [u32; 4], (i32, i32, u32, u32));

/// What showing a plane frame came to.
pub enum PlaneOutcome {
    /// Up on the plane (or nothing new to show).
    Shown,
    /// The display won't take these frames on its plane, for this reason.
    Refused(String),
}

/// How frames reached the screen, for the information panel.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameTotals {
    pub shown: u64,
    pub dropped: u64,
    pub late_us_sum: u64,
}

/// A finished layer's big buffers (the UI at the screen's size, and in
/// the HDR signal), kept for the next title: at 4K each is 33 MB to
/// allocate and clear again.
#[derive(Default)]
pub struct Spare {
    overlay: Vec<PremultipliedRgbaColor>,
    ui_hdr: Vec<u32>,
}

/// Where the picture goes on the screen. `dst` is where the player fitted
/// it to the whole screen; the app's bounds (ten-thousandths of the
/// screen), if any, are a frame it is fitted in again: as large as fits,
/// in its shape, centred.
fn placed(
    bounds: Option<[u32; 4]>,
    dst: (i32, i32, u32, u32),
    screen: (u32, u32),
) -> (i32, i32, u32, u32) {
    let Some([x, y, w, h]) = bounds else {
        return dst;
    };
    // Both edges are scaled so adjoining rectangles round to the same pixel.
    let axis = |p: u32, n: u32, sz: u32| {
        let edge = |v: u32| (v * sz + 5000) / 10000;
        let start = edge(p).min(sz.saturating_sub(1));
        (start, (edge(p + n) - start).max(1))
    };
    let (left, width) = axis(x, w, screen.0);
    let (top, height) = axis(y, h, screen.1);
    // `dst` has the picture's shape (its sample aspect included).
    let (pw, ph) = (dst.2.max(1) as u64, dst.3.max(1) as u64);
    let scale = |n: u32, by: u64, of: u64| ((n as u64 * by + of / 2) / of).max(1) as u32;
    let (w, h) = if width as u64 * ph > height as u64 * pw {
        (scale(height, pw, ph).min(width), height)
    } else {
        (width, scale(width, ph, pw).min(height))
    };
    (
        (left + (width - w) / 2) as i32,
        (top + (height - h) / 2) as i32,
        w,
        h,
    )
}

impl VideoLayer {
    pub fn set_bounds(&mut self, rect: [u32; 4]) {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 || x.saturating_add(w) > 10000 || y.saturating_add(h) > 10000 {
            return;
        }
        self.bounds = (rect != [0, 0, 10000, 10000]).then_some(rect);
        self.fresh = true;
    }

    /// Show the ring at `path`, reusing `spare`'s buffers when they are of
    /// the screen's size (their old contents don't matter: the layer
    /// starts `fresh`, so all of the UI is drawn again before it is read).
    pub fn open(
        path: &Path,
        (w, h): (u32, u32),
        hdr: Option<Eotf>,
        spare: &mut Option<Spare>,
    ) -> std::io::Result<Self> {
        let ring = Ring::open(path)?;
        // The player's DMA-BUFs are taken from its process.
        let pidfd = match ring.kind() {
            Kind::Planes => {
                let pid = ring
                    .owner_pid()
                    .ok_or_else(|| std::io::Error::other("no player process in the ring's path"))?;
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Some(unsafe { OwnedFd::from_raw_fd(fd as i32) })
            }
            Kind::Pixels => None,
        };
        log::info!(
            "video: showing {} from {} ({:?}, screen {w}x{h}{})",
            if pidfd.is_some() {
                "frames on a display plane"
            } else {
                "frames"
            },
            path.display(),
            ring.size(),
            hdr.map(|e| format!(", {e:?} signal")).unwrap_or_default()
        );
        let n = w as usize * h as usize;
        let Spare { overlay, ui_hdr } = spare.take().unwrap_or_default();
        let overlay = if overlay.len() == n {
            overlay
        } else {
            vec![CLEAR; n]
        };
        // Kept while SDR too (unused then), for the next HDR title.
        let ui_hdr = if ui_hdr.len() == n || (hdr.is_none() && !ui_hdr.is_empty()) {
            ui_hdr
        } else if hdr.is_some() {
            vec![0; n]
        } else {
            Vec::new()
        };
        Ok(Self {
            ring,
            bounds: None,
            overlay,
            rows: vec![false; h as usize],
            width: w as usize,
            height: h as usize,
            shown: None,
            row: vec![0; w as usize],
            fresh: true,
            stats: (0, 0, Instant::now()),
            totals: FrameTotals::default(),
            ui_hdr,
            colours: ColourCache::new(),
            hdr: hdr.map(SdrInHdr::new),
            pidfd,
            table_gen: u64::MAX,
            imported: Vec::new(),
            accepted: Vec::new(),
            ui_dirty: vec![0b11; h as usize],
            ui_parity: 0,
            on_plane: false,
            subtitles: None,
            refused: false,
            gl: false,
            gl_surfaces: Vec::new(),
            gl_gen: u64::MAX,
            gl_pixels: None,
            gl_subs: None,
            gl_refused: None,
        })
    }

    /// The big buffers, for the next title (after `close`).
    pub fn into_spare(mut self) -> Spare {
        Spare {
            overlay: std::mem::take(&mut self.overlay),
            ui_hdr: std::mem::take(&mut self.ui_hdr),
        }
    }

    /// The display was reset (mode, signal, blanking): the video plane went
    /// back to the UI, and the UI plane's buffers are new.
    pub fn display_reset(&mut self) {
        self.fresh = true;
        self.on_plane = false;
    }

    /// The media clock runs: frames fall due with time (not paused, not
    /// waiting for the first frame).
    pub fn running(&self) -> bool {
        self.ring.clock().rate != 0
    }

    /// A decoded frame is already due for the upcoming refresh (`lead` from
    /// now): the event loop can start preparing it immediately after vblank
    /// instead of sleeping away part of the refresh window.
    pub fn has_due(&self, lead: Duration) -> bool {
        let clock = self.ring.clock();
        clock.rate != 0 && self.ring.has_due(clock.at(mono_ns() + lead.as_nanos() as i64))
    }

    /// Frames go on the video plane (a plane ring the display hasn't
    /// refused, not composed by the GPU).
    pub fn planes(&self) -> bool {
        self.pidfd.is_some() && !self.refused && !self.gl
    }

    /// The GPU composes these frames (and the UI over them) from now on.
    pub fn use_gl(&mut self) {
        if !self.gl {
            log::info!(
                "video: {} composed by the GPU",
                if self.pidfd.is_some() {
                    "the decoder's surfaces"
                } else {
                    "frames"
                }
            );
        }
        self.gl = true;
        self.refused = false;
        self.on_plane = false;
    }

    pub fn on_gpu(&self) -> bool {
        self.gl
    }

    /// Before the layer goes: the video plane gives way to the UI (black
    /// until it is drawn again), and every framebuffer is let go of.
    pub fn close(&mut self, disp: &mut KmsDisplay) {
        for f in self.imported.drain(..).flatten() {
            disp.release_video(f);
        }
        if let Err(e) = disp.leave_planes() {
            log::warn!("display: can't leave the video plane: {e}");
        }
        self.on_plane = false;
    }

    /// A row of the UI drawn by the GPU and read back (premultiplied RGBA),
    /// into the overlay from pixel `at` on. Then [`Self::ui_rendered`].
    pub fn set_overlay_row(&mut self, at: usize, row: &[[u8; 4]]) {
        let end = (at + row.len()).min(self.overlay.len());
        for (o, p) in self.overlay[at.min(end)..end].iter_mut().zip(row) {
            *o = PremultipliedRgbaColor {
                red: p[0],
                green: p[1],
                blue: p[2],
                alpha: p[3],
            };
        }
    }

    /// Slint redrew these rectangles (x, y, w, h) of the overlay.
    pub fn ui_rendered(&mut self, region: &[(i32, i32, u32, u32)]) {
        for &(_, y, _, h) in region {
            let y0 = y.max(0) as usize;
            let y1 = (y.max(0) as usize + h as usize).min(self.height);
            for row in y0..y1 {
                let px = &self.overlay[row * self.width..(row + 1) * self.width];
                self.rows[row] = px.iter().any(|p| p.alpha != 0);
                self.ui_dirty[row] = 0b11;
                if let Some(conv) = &self.hdr {
                    let out = &mut self.ui_hdr[row * self.width..(row + 1) * self.width];
                    for (o, p) in out.iter_mut().zip(px) {
                        *o = if p.alpha == 0 {
                            0
                        } else {
                            self.colours.premultiplied10(conv, p)
                        };
                    }
                }
            }
        }
    }

    /// Take the frame due at the coming refresh (`lead` from now, picking
    /// frames within `half` past that refresh so each frame lands on the
    /// closest vblank). True if it's a new one.
    pub fn tick(&mut self, lead: Duration, half: Duration) -> bool {
        let clock = self.ring.clock();
        let base = mono_ns();
        let pick_at = clock.at(base + (lead + half).as_nanos() as i64);
        let at_vblank = clock.at(base + lead.as_nanos() as i64);
        let new = match self.ring.pick(pick_at, clock.rate == 0) {
            Pick::Show { slot, dropped } => {
                self.shown = Some(slot);
                // Plane frames the display refused never go up: the older
                // ones are free at once, or the player would run out.
                if self.pidfd.is_some() && self.refused {
                    self.ring.release_shown_except(slot);
                }
                self.stats.0 += 1;
                self.stats.1 += dropped as u64;
                self.totals.shown += 1;
                self.totals.dropped += dropped as u64;
                // How long after its time this frame goes up (at the refresh).
                let pts = self.ring.pts_ns(slot);
                if clock.rate != 0 {
                    self.totals.late_us_sum += ((at_vblank - pts).max(0) / 1000) as u64;
                }
                true
            }
            Pick::Keep => false,
        };
        if self.stats.2.elapsed() > Duration::from_secs(10) {
            log::info!(
                "video: {} frames shown, {} dropped (late) in the last 10 s",
                self.stats.0,
                self.stats.1
            );
            self.stats = (0, 0, Instant::now());
        }
        new
    }

    /// Slot `slot` of a pixel ring on a `screen`-sized target: what of the
    /// buffer to draw, and where. The buffer is the whole screen, the bars
    /// around the picture in it; in the app's bounds, only the picture.
    fn pixels_placed(
        &self,
        slot: usize,
        screen: (u32, u32),
    ) -> ([u32; 4], (i32, i32, u32, u32)) {
        let (w, h) = self.ring.size();
        if self.bounds.is_none() {
            return ([0, 0, w, h], (0, 0, w, h));
        }
        let p = self.ring.picture(slot);
        let (x, y) = (
            (p.0.max(0) as u32).min(w.saturating_sub(1)),
            (p.1.max(0) as u32).min(h.saturating_sub(1)),
        );
        let src = [x, y, p.2.clamp(1, w - x), p.3.clamp(1, h - y)];
        (src, placed(self.bounds, p, screen))
    }

    /// The current frame with the UI over it, into `dst` (the screen,
    /// `stride` pixels a row). Each pixel of `dst` is written once and
    /// never read.
    pub fn compose(&mut self, dst: &mut [u32], stride: usize) {
        let (vw, vh) = self.ring.size();
        let (vw, vh) = (vw as usize, vh as usize);
        let src_stride = self.ring.stride();
        // A plane ring has no pixels: black under the UI. Nor has a frame
        // in Y'CbCr for the GPU (the GPU stopped composing for this title:
        // the player sends RGB from the next frame on).
        let frame = self
            .shown
            .filter(|&i| self.ring.kind() == Kind::Pixels && self.ring.yuv_pixels(i).is_none())
            .map(|i| self.ring.frame(i));
        let w = self.width.min(stride);
        let rows = self.height.min(dst.len() / stride.max(1));
        let n = vw.min(w);
        // In the app's bounds: the picture in the buffer, and its place.
        let target = self.shown.filter(|_| self.bounds.is_some()).map(|i| {
            let (src, (x, y, w, h)) =
                self.pixels_placed(i, (self.width as u32, self.height as u32));
            (
                src.map(|v| v as usize),
                [x as usize, y as usize, w as usize, h as usize],
            )
        });
        for y in 0..rows {
            // The picture's row (none before the first frame, or below a
            // ring of another size during a mode change).
            let sy = match target {
                Some(([_, sy, _, sh], [_, top, _, h])) if (top..top + h).contains(&y) => {
                    sy + (y - top) * sh / h
                }
                Some(_) => vh,
                None => y,
            };
            let src: Option<&[u32]> = match frame {
                Some(f) if sy < vh => Some(unsafe {
                    std::slice::from_raw_parts(f[sy * src_stride..].as_ptr() as *const u32, n)
                }),
                _ => None,
            };
            let out = &mut dst[y * stride..y * stride + w];
            if target.is_none() && !self.rows[y] {
                match src {
                    Some(s) => {
                        out[..n].copy_from_slice(s);
                        out[n..].fill(0);
                    }
                    None => out.fill(0),
                }
                continue;
            }
            let row = &mut self.row[..w];
            match src {
                Some(s) if target.is_some() && n > 0 => {
                    let ([sx, _, sw, _], [left, _, width, _]) = target.unwrap();
                    row.fill(0);
                    for (i, pixel) in row.iter_mut().skip(left).take(width).enumerate() {
                        *pixel = s[(sx + i * sw / width).min(n - 1)];
                    }
                }
                Some(s) => {
                    row[..n].copy_from_slice(s);
                    row[n..].fill(0);
                }
                None => row.fill(0),
            }
            let ov = &self.overlay[y * self.width..y * self.width + w];
            if self.hdr.is_some() {
                // The UI already in the signal: an integer mix.
                let ui = &self.ui_hdr[y * self.width..y * self.width + w];
                for ((o, p), &c) in row.iter_mut().zip(ov).zip(ui) {
                    *o = match p.alpha {
                        0 => *o,
                        255 => c,
                        a => {
                            let k = 255 - a as u32;
                            let v = *o;
                            let mix = |shift: u32| {
                                (((c >> shift) & 0x3ff) + (((v >> shift) & 0x3ff) * k + 127) / 255)
                                    .min(1023)
                                    << shift
                            };
                            mix(20) | mix(10) | mix(0)
                        }
                    };
                }
                out.copy_from_slice(row);
                continue;
            }
            for (o, p) in row.iter_mut().zip(ov) {
                match p.alpha {
                    0 => {}
                    255 => *o = (p.red as u32) << 16 | (p.green as u32) << 8 | p.blue as u32,
                    a => {
                        let k = 255 - a as u32;
                        let v = *o;
                        let mix = |ov: u8, shift: u32| {
                            (ov as u32 + (((v >> shift) & 0xff) * k + 127) / 255).min(255) << shift
                        };
                        *o = mix(p.red, 16) | mix(p.green, 8) | mix(p.blue, 0);
                    }
                }
            }
            out.copy_from_slice(row);
        }
    }
}

/// A premultiplied SDR UI pixel for the UI plane: ARGB8888.
fn argb(p: &PremultipliedRgbaColor) -> u32 {
    (p.alpha as u32) << 24 | (p.red as u32) << 16 | (p.green as u32) << 8 | p.blue as u32
}

/// A UI pixel already in the HDR signal (premultiplied XRGB2101010) for
/// the UI plane: ARGB8888, the signal's top 8 bits (the UI is SDR content,
/// banding-free at that depth).
fn argb_from10(c: u32, a: u8) -> u32 {
    (a as u32) << 24 | ((c >> 22) & 0xff) << 16 | ((c >> 12) & 0xff) << 8 | ((c >> 2) & 0xff)
}

/// SDR colours converted into the HDR signal, remembered: the conversion
/// (a matrix and three square roots) is too slow for every pixel of a 4K
/// UI, and a UI has few colours.
struct ColourCache {
    /// Direct-mapped: key rgb + 1 (0: empty), value 10-bit components.
    keys: Vec<u32>,
    values: Vec<[u16; 3]>,
}

impl ColourCache {
    const SIZE: usize = 8192;

    fn new() -> Self {
        Self {
            keys: vec![0; Self::SIZE],
            values: vec![[0; 3]; Self::SIZE],
        }
    }

    /// A premultiplied UI pixel in the signal, premultiplied XRGB2101010.
    fn premultiplied10(&mut self, conv: &SdrInHdr, p: &PremultipliedRgbaColor) -> u32 {
        let a = p.alpha as u32;
        let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255);
        let rgb = un(p.red) << 16 | un(p.green) << 8 | un(p.blue);
        let i = ((rgb ^ (rgb >> 13)).wrapping_mul(0x9E37_79B1) >> 19) as usize % Self::SIZE;
        if self.keys[i] != rgb + 1 {
            self.keys[i] = rgb + 1;
            self.values[i] = conv.components((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
        }
        let pre = |c: u16| (c as u32 * a + 127) / 255;
        let [r, g, b] = self.values[i];
        matte_display::hdr::pack10(pre(r) as u16, pre(g) as u16, pre(b) as u16)
    }
}

/// `top` over `under`, both premultiplied ARGB8888.
fn over(top: u32, under: u32) -> u32 {
    let k = 255 - (top >> 24);
    if k == 0 {
        return top;
    }
    let ch = |shift: u32| {
        (((top >> shift) & 0xff) + (((under >> shift) & 0xff) * k + 127) / 255).min(255) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// The player's DMA-BUFs `remote` (its fds, one per plane) in this
/// process: each buffer taken once, planes sharing it sharing the fd.
fn take_fds(pidfd: &OwnedFd, remote: &[i32]) -> Result<Vec<std::sync::Arc<OwnedFd>>, String> {
    let mut taken: Vec<(i32, std::sync::Arc<OwnedFd>)> = Vec::new();
    let mut out = Vec::with_capacity(remote.len());
    for &r in remote {
        if let Some((_, f)) = taken.iter().find(|(t, _)| *t == r) {
            out.push(f.clone());
            continue;
        }
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd.as_fd(), r, 0) };
        if fd < 0 {
            return Err(format!(
                "can't take the player's surface: {}",
                std::io::Error::last_os_error()
            ));
        }
        let f = std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        taken.push((r, f.clone()));
        out.push(f);
    }
    Ok(out)
}

/// "P010", "NV12": a DRM format's name.
fn fourcc_name(f: u32) -> String {
    f.to_le_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

impl Drop for VideoLayer {
    fn drop(&mut self) {
        log::info!(
            "video: {} frames shown, {} dropped (late) since the last report; stopped",
            self.stats.0,
            self.stats.1
        );
        self.ring.release_shown();
    }
}
