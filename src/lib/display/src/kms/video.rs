//! The display's side of video on a plane (see `planes`): importing the
//! decoder's surfaces, the UI plane's buffers, and the commits that show
//! both, then going back to the primary plane alone.

use super::buffers::argb_buffer;
use super::present::{wait_fence, FLIP_WAIT};
use super::{planes, Dmabuf, KmsDisplay, Placement, Present, UiPlane, VideoFb};
use drm::control::Device as ControlDevice;
use std::io;
use std::os::fd::BorrowedFd;
use std::time::{Duration, Instant};

impl KmsDisplay {
    /// Make a decoder surface (the player's DMA-BUFs, dup'ed into this
    /// process: one fd per plane, shared by planes of one buffer) a
    /// framebuffer for the video plane.
    pub fn import_video(
        &self,
        fds: &[std::os::fd::BorrowedFd<'_>],
        d: &Dmabuf,
    ) -> io::Result<VideoFb> {
        planes::import(&self.card, fds, d)
    }

    /// Let go of a video framebuffer once the screen no longer shows it.
    pub fn release_video(&mut self, f: VideoFb) {
        self.retired.push(f);
    }

    /// The UI plane's back buffer (ARGB8888, premultiplied; colours in the
    /// HDR signal while in HDR) and its stride in pixels: draw the UI here,
    /// then present with [`UiPlane::New`].
    pub fn ui_plane_buffer(&mut self) -> io::Result<(&mut [u32], usize)> {
        if self.ui_bufs.is_none() {
            let size = self.size();
            let (b0, f0, m0) = argb_buffer(&self.card, size)?;
            let (b1, f1, m1) = match argb_buffer(&self.card, size) {
                Ok(b) => b,
                Err(e) => {
                    drop(m0);
                    let _ = self.card.destroy_framebuffer(f0);
                    let _ = self.card.destroy_dumb_buffer(b0);
                    return Err(e);
                }
            };
            self.ui_bufs = Some(([b0, b1], [f0, f1], [m0, m1]));
            self.ui_front = 0;
        }
        let back = self.ui_front ^ 1;
        let bufs = self.ui_bufs.as_mut().unwrap();
        use drm::buffer::Buffer;
        let stride = bufs.0[back].pitch() as usize / 4;
        Ok((bufs.2[back].pixels(), stride))
    }

    fn plane_request(
        &self,
        video: &Placement,
        ui: UiPlane,
        ui_fence: Option<BorrowedFd<'_>>,
    ) -> Option<drm::control::atomic::AtomicModeReq> {
        let planes = self.planes.as_ref()?;
        let gpu = |key: u64| {
            self.gpu_fbs
                .iter()
                .find(|((k, a), _)| *k == key && *a)
                .map(|(_, fb)| *fb)
        };
        let ui_fb = match (ui, &self.ui_bufs) {
            (UiPlane::Off, _) => None,
            (UiPlane::Gpu(b), _) => gpu(b.key),
            (UiPlane::Same, _) if !self.ui_on => None,
            (UiPlane::Same, _) if self.ui_gpu_front.is_some() => self.ui_gpu_front.and_then(gpu),
            (UiPlane::Same, Some(b)) => Some(b.1[self.ui_front]),
            (UiPlane::New, Some(b)) => Some(b.1[self.ui_front ^ 1]),
            (_, None) => None,
        };
        Some(planes.request(self.crtc, self.size(), video, ui_fb, ui_fence))
    }

    /// Whether the display takes this frame on the video plane (the format,
    /// the scaling), with the UI plane on: nothing is shown.
    pub fn test_planes(&self, video: &Placement) -> io::Result<()> {
        use drm::control::AtomicCommitFlags;
        let req = self
            .plane_request(video, UiPlane::Off, None)
            .ok_or_else(|| io::Error::other("no video planes"))?;
        self.card.atomic_commit(AtomicCommitFlags::TEST_ONLY, req)
    }

    /// Show `video` on the video plane and the UI over it, and wait until
    /// it is on screen. Video framebuffers let go of are destroyed then.
    ///
    /// `ui_fence` (with [`UiPlane::Gpu`]): signals when the GPU is done
    /// drawing the UI buffer; the display waits for it where the UI plane
    /// takes fences, else the CPU does first.
    pub fn present_planes(
        &mut self,
        video: &Placement,
        ui: UiPlane,
        ui_fence: Option<BorrowedFd<'_>>,
    ) -> io::Result<()> {
        if let UiPlane::Gpu(b) = ui {
            self.gpu_fb(&b, true)?;
        }
        let ui_fence = ui_fence.filter(|_| matches!(ui, UiPlane::Gpu(_)));
        let fence_in_commit = self.planes.as_ref().is_some_and(|p| p.ui_takes_fence());
        if let (Some(f), false) = (ui_fence, fence_in_commit) {
            wait_fence(f);
        }
        let req = self
            .plane_request(video, ui, ui_fence.filter(|_| fence_in_commit))
            .ok_or_else(|| io::Error::other("no video planes"))?;
        self.atomic_flip(req)?;
        self.in_planes = true;
        // Leaving the planes sets the primary's rectangles.
        self.scaled = false;
        self.gpu_off_screen();
        match ui {
            UiPlane::Off => {
                self.ui_on = false;
                self.ui_gpu_off();
            }
            UiPlane::New if self.ui_bufs.is_some() => {
                self.ui_front ^= 1;
                self.ui_on = true;
                self.ui_gpu_off();
            }
            UiPlane::Gpu(b) => {
                self.ui_on = true;
                if let Some(old) = self.ui_gpu_front.replace(b.key) {
                    self.released.push(old);
                }
            }
            _ => {}
        }
        for f in self.retired.drain(..) {
            planes::release(&self.card, f);
        }
        Ok(())
    }

    /// Commit `req` as a page flip and wait until it is on screen.
    pub(super) fn atomic_flip(&mut self, req: drm::control::atomic::AtomicModeReq) -> io::Result<()> {
        self.atomic_commit(req)?;
        self.wait_flip()
    }

    /// Commit `req` as a page flip, once the one before is on screen; its
    /// event is still to be read.
    pub(super) fn atomic_commit(
        &mut self,
        req: drm::control::atomic::AtomicModeReq,
    ) -> io::Result<()> {
        use drm::control::AtomicCommitFlags;
        self.land()?;
        let period = Duration::from_secs_f64(1.0 / self.info.mode.refresh.max(1.0));
        let deadline = Instant::now() + period.min(FLIP_WAIT);
        loop {
            // A late event still belongs to the previous flip. Drain it before
            // submitting another one so wait_flip can't mistake it for ours.
            let result = if self.flip_pending && !self.read_flip(Duration::ZERO)? {
                Err(io::Error::from_raw_os_error(libc::EBUSY))
            } else {
                self.card.atomic_commit(
                    AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK,
                    req.clone(),
                )
            };
            match result {
                Ok(()) => return Ok(()),
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                    // The driver may still be finishing the previous commit,
                    // even after its flip event. Give it one refresh to finish
                    // before the caller falls back.
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(e);
                    }
                    std::thread::sleep(left.min(Duration::from_millis(1)));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Back to the UI alone on the primary plane (black until the UI is
    /// drawn again: the caller redraws everything), the UI plane off, its
    /// buffers and every video framebuffer let go of.
    pub fn leave_planes(&mut self) -> io::Result<()> {
        // Every mode or HDR change comes through here first.
        self.settle_flip();
        if !self.in_planes {
            self.drop_plane_buffers();
            return Ok(());
        }
        let Some(planes) = self.planes.as_ref() else {
            return Ok(());
        };
        let back = self.back;
        self.maps[back].pixels().fill(0);
        let req = planes.request_ui_only(self.crtc, self.size(), self.fbs[back]);
        // A blocking commit: done once the screen shows it.
        self.card
            .atomic_commit(drm::control::AtomicCommitFlags::empty(), req)?;
        self.in_planes = false;
        self.gpu_off_screen();
        self.dumb_stale = false;
        self.ui_on = false;
        self.ui_gpu_off();
        if self.present == Present::Flip {
            self.back ^= 1;
        }
        self.prev_damage.clear();
        self.drop_plane_buffers();
        log::info!("display: video plane off");
        Ok(())
    }

    /// The GPU's UI plane buffer left the screen: back to the caller.
    fn ui_gpu_off(&mut self) {
        if let Some(k) = self.ui_gpu_front.take() {
            self.released.push(k);
        }
    }

    fn drop_plane_buffers(&mut self) {
        for f in self.retired.drain(..) {
            planes::release(&self.card, f);
        }
        if let Some((buffers, fbs, maps)) = self.ui_bufs.take() {
            drop(maps);
            for (fb, db) in fbs.into_iter().zip(buffers) {
                let _ = self.card.destroy_framebuffer(fb);
                let _ = self.card.destroy_dumb_buffer(db);
            }
        }
    }
}
