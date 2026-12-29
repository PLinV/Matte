//! Presenting frames: drawn by the CPU (page flips, or damage on a
//! virtual GPU) or by the GPU (with its fence), and the vblank pacing
//! that follows the flips.

use super::buffers::{copy_into, copy_rects, fourcc_name, gpu_framebuffer, in_formats_modifiers};
use super::{enum_value, prop_value, GpuBuffer, KmsDisplay, Present};
use drm::control::{framebuffer, ClipRect, Device as ControlDevice, PageFlipFlags};
use drm::Device;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

/// How long one wait for a page flip event lasts, and how many are made
/// before the flip is given up on (a 24 Hz refresh is 42 ms).
pub(super) const FLIP_WAIT: Duration = Duration::from_millis(100);
const FLIP_TRIES: u32 = 3;

/// CLOCK_MONOTONIC now, the clock of DRM event timestamps.
pub(super) fn monotonic_now() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// The `Instant` of a flip from its event's timestamp (`stamp`, on
/// CLOCK_MONOTONIC like `Instant` on Linux): `now` minus how long ago it
/// was. A timestamp that doesn't make sense (none, in the future, more than
/// a second old: a driver on another clock) gives `now`, when it was read.
pub(super) fn flip_instant(stamp: Duration, mono_now: Duration, now: Instant) -> Instant {
    match mono_now.checked_sub(stamp) {
        Some(age) if !stamp.is_zero() && age < Duration::from_secs(1) => {
            now.checked_sub(age).unwrap_or(now)
        }
        _ => now,
    }
}

impl KmsDisplay {
    /// Draw into the back buffer (XRGB8888, little endian; XRGB2101010
    /// while in HDR).
    pub fn draw<R>(&mut self, f: impl FnOnce(&mut [u32], usize) -> R) -> R {
        let stride = self.stride();
        f(self.maps[self.back].pixels(), stride)
    }

    /// Draw a whole frame straight into the back buffer with `f` (pixels,
    /// stride), then show it. For callers that write each pixel once and
    /// never read it back (video): write-combined memory is fast for that.
    pub fn present_frame(&mut self, f: impl FnOnce(&mut [u32], usize)) -> io::Result<()> {
        let (w, h) = self.size();
        self.draw(f);
        let full = [(0, 0, w, h)];
        self.prev_damage = full.to_vec();
        self.present(&full)
    }

    /// When the next refresh starts, from the last page flip: a frame
    /// picked now is shown then: the refresh after it if a frame is still
    /// on its way ([`Self::present_gpu_ahead`]). None until a flip happened
    /// (or without page flips).
    pub fn next_vblank(&mut self) -> Option<std::time::Instant> {
        if self.ahead.is_some() && self.read_flip(Duration::ZERO).unwrap_or(false) {
            self.landed();
        }
        let last = self.last_flip?;
        let period = std::time::Duration::from_secs_f64(1.0 / self.info.mode.refresh.max(1.0));
        let now = std::time::Instant::now();
        let mut t = last + period;
        // Too close to make it: the one after.
        while t < now + std::time::Duration::from_millis(1) {
            t += period;
        }
        if self.ahead.is_some() {
            t += period;
        }
        Some(t)
    }

    /// Present a frame rendered in ordinary memory (`shadow`, `stride`
    /// pixels per row): copy the rectangles that changed into the scanout
    /// buffer, then show it.
    ///
    /// Why not render straight into the scanout buffer: GPU drivers map
    /// dumb buffers write-combined (i915, amdgpu), so writes are fast but
    /// every read goes uncached to memory, and a software renderer reads
    /// constantly (blending text, shadows, fades). Measured on an i7-11850H
    /// with i915: 66-150 ms per 1080p frame rendering in place. Copying the
    /// damaged rows out of cached memory is a sequential write, which
    /// write-combining is made for.
    pub fn present_shadow(
        &mut self,
        shadow: &[u32],
        stride: usize,
        damage: &[(i32, i32, u32, u32)],
    ) -> io::Result<()> {
        let (w, h) = self.size();
        // A full-screen change covers whatever the older buffer lacks.
        let full = damage.iter().any(|&(x, y, dw, dh)| {
            x <= 0 && y <= 0 && x + dw as i32 >= w as i32 && y + dh as i32 >= h as i32
        });
        // After GPU frames, the buffer is all stale.
        let whole = [(0, 0, w, h)];
        let damage = if self.dumb_stale { &whole[..] } else { damage };
        let older = if self.present == Present::Flip && !full && !self.dumb_stale {
            self.prev_damage.as_slice()
        } else {
            &[]
        };
        let rects = copy_rects(damage, older, w, h);
        let stride_dst = self.stride();
        let hdr = self.hdr.take();
        let px = self.maps[self.back].pixels();
        match &hdr {
            // The UI is SDR: converted into the HDR signal.
            Some(conv) => {
                for &(x1, y1, x2, y2) in &rects {
                    for row in y1..y2 {
                        conv.convert_row(
                            &shadow[row * stride + x1..row * stride + x2],
                            &mut px[row * stride_dst + x1..row * stride_dst + x2],
                        );
                    }
                }
            }
            None => copy_into(px, stride_dst, shadow, stride, &rects),
        }
        self.hdr = hdr;
        self.prev_damage = damage.to_vec();
        self.present(damage)
    }

    /// Show what was drawn and wait until it is on screen. `damage` lists
    /// the rectangles that changed (x, y, w, h); only [`Present::Damage`]
    /// uses it.
    pub fn present(&mut self, damage: &[(i32, i32, u32, u32)]) -> io::Result<()> {
        // From a GPU frame back to our buffers: a flip, whatever the mode.
        let back_from_gpu = self.gpu_front.is_some();
        if self.present == Present::Damage && !back_from_gpu {
            let (w, h) = self.size();
            let clips: Vec<ClipRect> = damage
                .iter()
                .filter_map(|&(x, y, dw, dh)| {
                    let x1 = x.clamp(0, w as i32) as u16;
                    let y1 = y.clamp(0, h as i32) as u16;
                    let x2 = (x + dw as i32).clamp(0, w as i32) as u16;
                    let y2 = (y + dh as i32).clamp(0, h as i32) as u16;
                    (x2 > x1 && y2 > y1).then(|| ClipRect::new(x1, y1, x2, y2))
                })
                .collect();
            if clips.is_empty() {
                return Ok(());
            }
            // A blocking commit: returns once the frame is on screen.
            return self.card.dirty_framebuffer(self.fbs[self.back], &clips);
        }
        let fb = self.fbs[self.back];
        if !self.flip_to(fb)? {
            return Ok(());
        }
        self.gpu_off_screen();
        self.dumb_stale = false;
        if self.present == Present::Flip {
            self.back ^= 1;
        }
        Ok(())
    }

    /// Flip to `fb` and wait for it (vblank-paced). False if the frame was
    /// skipped: the flip before it still hasn't happened.
    fn flip_to(&mut self, fb: framebuffer::Handle) -> io::Result<bool> {
        self.settle_flip();
        if self.scaled {
            // A plain flip would keep the scaled buffer's rectangles.
            let size = self.size();
            if let Some(req) = self
                .primary
                .as_ref()
                .map(|p| p.fit(self.crtc, fb, size, size, None))
            {
                self.atomic_flip(req)?;
                self.scaled = false;
                return Ok(true);
            }
        }
        match self
            .card
            .page_flip(self.crtc, fb, PageFlipFlags::EVENT, None)
        {
            Ok(()) => self.wait_flip()?,
            // The late flip still hasn't happened: skip this frame rather
            // than wait (the UI keeps running; the next frame tries again).
            Err(e) if self.flip_pending && e.raw_os_error() == Some(libc::EBUSY) => {
                return Ok(false)
            }
            // Drivers without page flip support: fall back to a mode set.
            Err(_) => {
                let mode = self.card.get_crtc(self.crtc)?.mode();
                self.card
                    .set_crtc(self.crtc, Some(fb), (0, 0), &[self.connector], mode)?;
            }
        }
        Ok(true)
    }

    /// Whether the display may take a buffer smaller than the screen on the
    /// primary plane and scale it ([`Self::present_gpu`]): false once it
    /// refused in this mode.
    pub fn may_scale(&self) -> bool {
        self.primary.is_some() && self.no_scaling != Some(self.info.mode)
    }

    /// The GPU's buffer left the screen (our own buffers, or video, took
    /// its place): it goes back to the caller, our buffers are stale.
    pub(super) fn gpu_off_screen(&mut self) {
        if let Some(k) = self.gpu_front.take() {
            self.released.push(k);
            self.dumb_stale = true;
            self.prev_damage.clear();
        }
    }

    /// The display's card, for a GBM device whose buffers it can show as
    /// they are ([`Self::present_gpu`]).
    pub fn card_fd(&self) -> BorrowedFd<'_> {
        self.card.as_fd()
    }

    /// The modifiers the primary plane takes `fourcc` in (its IN_FORMATS),
    /// for buffers the GPU draws to be scanned out. Empty if the driver
    /// doesn't say (then the GPU's own layout).
    pub fn primary_modifiers(&self, fourcc: u32) -> Vec<u64> {
        use drm::ClientCapability;
        let _ = self
            .card
            .set_client_capability(ClientCapability::UniversalPlanes, true);
        let Ok(res) = self.card.resource_handles() else {
            return Vec::new();
        };
        let Ok(handles) = self.card.plane_handles() else {
            return Vec::new();
        };
        for h in handles {
            let Ok(info) = self.card.get_plane(h) else {
                continue;
            };
            if !res.filter_crtcs(info.possible_crtcs()).contains(&self.crtc) {
                continue;
            }
            let primary = prop_value(&self.card, h, "type")
                .is_some_and(|v| Some(v) == enum_value(&self.card, h, "type", "Primary"));
            if primary {
                return self.plane_modifiers(h, fourcc);
            }
        }
        Vec::new()
    }

    /// The same for the UI plane above video (decision 0017), if there is
    /// one: for buffers the GPU draws the UI into for it.
    pub fn ui_plane_modifiers(&self, fourcc: u32) -> Vec<u64> {
        match &self.planes {
            Some(p) => self.plane_modifiers(p.ui, fourcc),
            None => Vec::new(),
        }
    }

    fn plane_modifiers(&self, h: drm::control::plane::Handle, fourcc: u32) -> Vec<u64> {
        let Some(blob) = prop_value(&self.card, h, "IN_FORMATS").filter(|&b| b != 0) else {
            return Vec::new();
        };
        self.card
            .get_property_blob(blob)
            .map(|b| in_formats_modifiers(&b, fourcc))
            .unwrap_or_default()
    }

    /// Show a buffer the GPU drew the UI into (the whole frame) and wait
    /// until it is on screen. The one it replaces goes to
    /// [`Self::take_released`]. In damage mode (virtio-gpu) this is a flip
    /// too: the GPU's buffer lives on the host, there is nothing to copy.
    ///
    /// A buffer of another size is scaled to the screen by the primary
    /// plane; an error, nothing shown, if the display can't
    /// ([`Self::may_scale`] is then false).
    ///
    /// `fence`: signals when the GPU is done drawing it (explicit sync,
    /// decision 0044). The display waits for it itself where the driver
    /// takes fences on the primary plane (an atomic commit); else the CPU
    /// waits for it before the flip. Without one, the kernel's implicit
    /// fences on the buffer do.
    pub fn present_gpu(&mut self, b: &GpuBuffer, fence: Option<BorrowedFd<'_>>) -> io::Result<()> {
        self.land()?;
        let fb = self.gpu_fb(b, false)?;
        let (from, size) = ((b.width, b.height), self.size());
        if from != size {
            self.flip_scaled(fb, from, fence)?;
            self.gpu_shown(b.key);
            return Ok(());
        }
        let atomic = match (fence, &self.primary) {
            (Some(f), Some(p)) if !self.in_planes && self.scaled => {
                Some(p.fit(self.crtc, fb, size, size, Some(f)))
            }
            (Some(f), Some(p)) if !self.in_planes => Some(p.flip(fb, f)),
            _ => None,
        };
        let flipped = match atomic {
            Some(req) => match self.atomic_flip(req) {
                Ok(()) => {
                    self.scaled = false;
                    Ok(true)
                }
                Err(e) => {
                    // A driver that refuses it: the CPU waits, then the
                    // plain flip, from now on.
                    log::warn!("display: an atomic flip with a fence failed ({e}); the CPU waits for fences");
                    self.primary = None;
                    wait_fence(fence.expect("atomic only with a fence"));
                    self.flip_to(fb)
                }
            },
            None => {
                if let Some(f) = fence {
                    wait_fence(f);
                }
                self.flip_to(fb)
            }
        }
        .map_err(|e| io::Error::new(e.kind(), format!("page flip: {e}")))?;
        if !flipped {
            // Not shown: the caller takes it back now.
            self.released.push(b.key);
            return Ok(());
        }
        self.gpu_shown(b.key);
        Ok(())
    }

    /// The GPU's buffer `key` is on screen: the one before goes back.
    fn gpu_shown(&mut self, key: u64) {
        if let Some(old) = self.gpu_front.replace(key) {
            self.released.push(old);
        }
        self.dumb_stale = true;
        self.prev_damage.clear();
    }

    /// Show `fb`, `from` its size, scaled to the screen by the primary
    /// plane.
    fn flip_scaled(
        &mut self,
        fb: framebuffer::Handle,
        from: (u32, u32),
        fence: Option<BorrowedFd<'_>>,
    ) -> io::Result<()> {
        let refused = || io::Error::new(io::ErrorKind::Unsupported, "the display can't scale the UI");
        if self.in_planes || !self.may_scale() {
            return Err(refused());
        }
        let req = self
            .primary
            .as_ref()
            .map(|p| p.fit(self.crtc, fb, from, self.size(), fence))
            .ok_or_else(refused)?;
        match self.atomic_commit(req) {
            Ok(()) => {
                // Taken: whatever the wait says, the rectangles are set.
                self.scaled = true;
                self.wait_flip()
            }
            // Only late: this frame goes another way, the next may scale.
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => Err(e),
            Err(e) => {
                self.no_scaling = Some(self.info.mode);
                Err(e)
            }
        }
    }

    /// [`Self::present_gpu`] without waiting until `b` is on screen, only
    /// until the frame before it is: the caller prepares the next frame
    /// meanwhile, which video needs where uploading a frame and drawing it
    /// take most of a refresh one after the other. The buffer it replaces
    /// is given back once `b` is on screen. Needs the display to take the
    /// fence itself; else, as `present_gpu`.
    pub fn present_gpu_ahead(
        &mut self,
        b: &GpuBuffer,
        fence: Option<BorrowedFd<'_>>,
    ) -> io::Result<()> {
        let plain = !self.in_planes && !self.scaled && (b.width, b.height) == self.size();
        let (Some(f), true, true) = (fence, plain, self.primary.is_some()) else {
            return self.present_gpu(b, fence);
        };
        self.land()?;
        let fb = self.gpu_fb(b, false)?;
        let req = self.primary.as_ref().expect("checked above").flip(fb, f);
        if self.atomic_commit(req).is_err() {
            // Tried again there, and what else to do if it fails again.
            return self.present_gpu(b, fence);
        }
        self.ahead = Some(self.gpu_front.replace(b.key));
        self.dumb_stale = true;
        self.prev_damage.clear();
        Ok(())
    }

    /// Wait until the frame presented ahead, if any, is on screen. Before
    /// anything else is committed or let go of.
    pub(super) fn land(&mut self) -> io::Result<()> {
        if self.ahead.is_some() {
            let r = self.wait_flip();
            self.landed();
            r?;
        }
        Ok(())
    }

    /// The frame presented ahead is on screen: the one before it isn't.
    fn landed(&mut self) {
        if let Some(Some(old)) = self.ahead.take() {
            self.released.push(old);
        }
    }

    /// The framebuffer of a buffer the GPU drew, made the first time
    /// (`alpha`: kept, for the UI plane; else shown as opaque).
    pub(super) fn gpu_fb(&mut self, b: &GpuBuffer, alpha: bool) -> io::Result<framebuffer::Handle> {
        if let Some((_, fb)) = self
            .gpu_fbs
            .iter()
            .find(|((k, a), _)| *k == b.key && *a == alpha)
        {
            return Ok(*fb);
        }
        let modifiers = self
            .card
            .get_driver_capability(drm::DriverCapability::AddFB2Modifiers)
            .is_ok_and(|v| v != 0);
        let fb = gpu_framebuffer(&self.card, b, modifiers, alpha).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "framebuffer of {}x{} {} modifier {:#x}: {e}",
                    b.width,
                    b.height,
                    fourcc_name(b.fourcc),
                    b.modifier
                ),
            )
        })?;
        self.gpu_fbs.push(((b.key, alpha), fb));
        Ok(fb)
    }

    /// The caller let go of these GPU buffers: their framebuffers go (none
    /// of them is on screen).
    pub fn forget_gpu_keys(&mut self, keys: &[u64]) {
        let _ = self.land();
        let on = [self.gpu_front, self.ui_gpu_front];
        self.gpu_fbs.retain(|((k, _), fb)| {
            if !keys.contains(k) || on.contains(&Some(*k)) {
                return true;
            }
            let _ = self.card.destroy_framebuffer(*fb);
            false
        });
    }

    /// GPU buffers no longer on screen since the last call: the caller may
    /// draw into them again.
    pub fn take_released(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.released)
    }

    /// The caller let go of its GPU buffers (a new size): their
    /// framebuffers go, but for the one on screen, if any.
    pub fn forget_gpu_buffers(&mut self) {
        let _ = self.land();
        let on = [self.gpu_front, self.ui_gpu_front];
        self.gpu_fbs.retain(|((k, _), fb)| {
            if on.contains(&Some(*k)) {
                return true;
            }
            let _ = self.card.destroy_framebuffer(*fb);
            false
        });
        self.released.clear();
    }

    /// The framebuffer on screen now.
    pub(super) fn front_fb(&self) -> framebuffer::Handle {
        self.gpu_front
            .and_then(|k| {
                self.gpu_fbs
                    .iter()
                    .find(|((g, a), _)| *g == k && !*a)
            })
            .map_or(self.fbs[self.front()], |(_, fb)| *fb)
    }

    /// Wait for the flip event (vblank-paced), but not forever: a driver or
    /// TV that never completes a flip must not freeze the UI. After
    /// `FLIP_TRIES` waits of `FLIP_WAIT` the flip is taken as done and its
    /// event read later (`settle_flip`).
    pub(super) fn wait_flip(&mut self) -> io::Result<()> {
        for _ in 0..FLIP_TRIES {
            if self.read_flip(FLIP_WAIT)? {
                return Ok(());
            }
        }
        log::warn!(
            "display: no page flip event after {:?}; going on without it",
            FLIP_WAIT * FLIP_TRIES
        );
        self.flip_pending = true;
        self.last_flip = None;
        Ok(())
    }

    /// Before the next commit: read the event of a flip that was late, so
    /// the commit isn't refused as busy (and that event isn't taken for the
    /// next flip's).
    pub(super) fn settle_flip(&mut self) {
        let _ = self.land();
        if self.flip_pending && !self.read_flip(FLIP_WAIT).unwrap_or(false) {
            log::debug!("display: the late page flip is still pending");
        }
    }

    /// Wait up to `timeout` for a page flip event. Did it come?
    pub(super) fn read_flip(&mut self, timeout: Duration) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd: self.card.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let r =
                unsafe { libc::poll(&mut pfd, 1, left.as_millis().min(i32::MAX as u128) as i32) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if r > 0 {
                for ev in self.card.receive_events()? {
                    if let drm::control::Event::PageFlip(f) = ev {
                        self.last_flip =
                            Some(flip_instant(f.duration, monotonic_now(), Instant::now()));
                        self.flip_pending = false;
                        return Ok(true);
                    }
                }
            }
            if left.is_zero() || r == 0 {
                return Ok(false);
            }
        }
    }

    fn front(&self) -> usize {
        match self.present {
            Present::Flip => self.back ^ 1,
            Present::Damage => self.back,
        }
    }
}

/// Wait for a fence (a sync_file: readable once it signals), but not
/// forever: a GPU that hangs must not freeze the screen (the kernel resets
/// it and signals the fence with an error).
pub(super) fn wait_fence(fence: BorrowedFd<'_>) {
    use std::os::fd::AsRawFd;
    let mut pfd = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let r = unsafe { libc::poll(&mut pfd, 1, left.as_millis() as i32) };
        if r >= 0
            || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            || left.is_zero()
        {
            if r == 0 {
                log::warn!("display: the GPU's fence didn't signal in a second; showing the frame");
            }
            return;
        }
    }
}
