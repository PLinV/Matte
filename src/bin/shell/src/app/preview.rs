//! Live TV's preview (decision 0034): the channel focused in the TV app
//! plays muted in a window of the app's screen.
//!
//! The app asks (`SystemRequest::Preview`) for a channel and a rectangle of
//! its stage. While that app is on screen and nothing else plays, the shell
//! has the player play the channel without sound, its frames made at the
//! window's size (`Output`), and reads them from the player's frame ring
//! itself: each frame due by the media clock becomes an image drawn over
//! the app's frame. No display plane, no mode switch, no HDR: the same on
//! every backend. Watching (`Watch`) or any other playback takes the
//! player; the preview comes back on its own when the app is on screen
//! again.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use matte_ipc::app::{ChannelRef, ChannelSource, LiveStream, Rect};
use matte_media::video::{mono_ns, Pick, Ring};

/// What the app on screen asked to preview.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Want {
    /// The app's run.
    owner: u64,
    channel: ChannelRef,
    /// Where, on the 1920x1080 stage.
    rect: Rect,
}

#[derive(Default)]
pub(super) struct PreviewView {
    want: Option<Want>,
    /// What plays (or is being resolved) for it, and its title id.
    playing: Option<(Want, u64)>,
    /// The player's current title is the preview's: its events are ours.
    pub(super) current: bool,
    /// Bumped at each start: an answer or a frame for an older one is
    /// dropped.
    tune: u64,
    /// Tells the reader thread to stop.
    reader: Option<Arc<AtomicBool>>,
    /// A frame is on screen.
    shown: bool,
}

impl Shell {
    /// `SystemRequest::Preview` from run `owner`.
    pub(super) fn preview_request(&mut self, owner: u64, channel: Option<ChannelRef>, rect: Rect) {
        let fits =
            rect.w >= 16 && rect.h >= 9 && rect.x + rect.w <= 1920 && rect.y + rect.h <= 1080;
        self.live.preview.want = match channel {
            Some(channel) if fits => Some(Want {
                owner,
                channel,
                rect,
            }),
            Some(_) => {
                log::warn!("preview: {rect:?} isn't on the stage");
                None
            }
            None => None,
        };
        self.sync_preview();
    }

    /// Start or stop the preview as things are now: it plays while the app
    /// that asked is on screen, awake, and nothing else plays.
    pub(super) fn sync_preview(&mut self) {
        let top = self.apps.running.last().map(|r| r.generation);
        let wanted = self.live.preview.want.clone().filter(|w| {
            Some(w.owner) == top
                && self.nav.screen == Screen::App
                && !self.asleep
                && self.player.state.is_none()
                && self.live.session.is_none()
        });
        let playing = self.live.preview.playing.as_ref().map(|(w, _)| w.clone());
        if wanted == playing {
            return;
        }
        match wanted {
            Some(w) => self.preview_start(w),
            None => self.preview_stop(),
        }
    }

    fn preview_stop(&mut self) {
        if self.live.preview.playing.take().is_some() {
            log::info!("preview: stopped");
        }
        self.preview_reader_stop();
        if self.live.preview.current {
            self.live.preview.current = false;
            self.services.player(PlayerCommand::Stop);
        }
    }

    /// The player is taken for something else (watching, a title): the
    /// preview lets go of it, without stopping what is being opened.
    pub(super) fn preview_yield(&mut self) {
        self.live.preview.playing = None;
        self.live.preview.current = false;
        self.preview_reader_stop();
    }

    fn preview_reader_stop(&mut self) {
        if let Some(stop) = self.live.preview.reader.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if std::mem::take(&mut self.live.preview.shown) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_preview_shown(false);
                ui.set_preview_image(Default::default());
            }
        }
    }

    fn preview_start(&mut self, w: Want) {
        self.preview_reader_stop();
        self.live.preview.tune += 1;
        let tune = self.live.preview.tune;
        if let Some(ui) = self.ui.upgrade() {
            let r = w.rect;
            ui.set_preview_x(r.x as f32);
            ui.set_preview_y(r.y as f32);
            ui.set_preview_w(r.w as f32);
            ui.set_preview_h(r.h as f32);
        }
        log::info!("preview: {} of {}", w.channel.channel, w.channel.provider);
        self.live.preview.playing = Some((w.clone(), 0));
        let Some(ch) = self.live.store.channel(&w.channel) else {
            return self.preview_stop_player();
        };
        match ch.source {
            ChannelSource::Stream(s) => self.preview_resolved(tune, Ok(s)),
            ChannelSource::Resolve => {
                let channel = w.channel.channel.clone();
                if !self.ask_provider_for_preview(&w.channel.provider, tune, channel) {
                    self.preview_resolved(tune, Err("can't ask".into()));
                }
            }
        }
    }

    /// Nothing to show for the channel wanted: the player plays nothing.
    fn preview_stop_player(&mut self) {
        if std::mem::take(&mut self.live.preview.current) {
            self.services.player(PlayerCommand::Stop);
        }
    }

    /// Where preview `tune`'s channel plays, or why not.
    pub(super) fn preview_resolved(&mut self, tune: u64, r: Result<LiveStream, String>) {
        if tune != self.live.preview.tune || self.live.preview.playing.is_none() {
            return;
        }
        let stream = match r {
            Ok(s) => s,
            Err(e) => {
                log::info!("preview: {e}");
                return self.preview_stop_player();
            }
        };
        if !self.player.connected && !self.try_player() {
            return;
        }
        let (w, _) = self.live.preview.playing.clone().unwrap();
        // The player's title ids, shared with what plays full screen.
        self.player.title = self.player.title.wrapping_add(1).max(1);
        let title = self.player.title;
        self.live.preview.playing = Some((w.clone(), title));
        self.live.preview.current = true;
        let scale = self.picture_scale();
        self.services.player(PlayerCommand::Output {
            width: ((w.rect.w as f32 * scale).round() as u32).max(16),
            height: ((w.rect.h as f32 * scale).round() as u32).max(9),
            signal: DynamicRange::Sdr,
            planes: false,
            gpu_compose: false,
        });
        self.services.player(PlayerCommand::Open {
            input: PlayerInput::live(stream.url, stream.headers),
            start_ms: 0,
            title,
            muted: true,
        });
    }

    /// A player event while the preview has the player: handled here
    /// (true), never by the player screen.
    pub(super) fn preview_event(&mut self, ev: &PlayerEvent) -> bool {
        if !self.live.preview.current {
            return false;
        }
        let title = self.live.preview.playing.as_ref().map_or(0, |(_, t)| *t);
        match ev {
            PlayerEvent::Video { path, .. } => self.preview_reader(path.clone()),
            // No mode switch, no HDR: it plays as the screen is.
            PlayerEvent::DisplayPlan { title: t, .. } if *t == title => {
                self.services.player(PlayerCommand::Play)
            }
            PlayerEvent::Error { message, .. } => {
                log::info!("preview: {message}");
                self.preview_reader_stop();
            }
            _ => {}
        }
        true
    }

    /// Read the frames due from the ring at `path`, as images, until told
    /// to stop.
    fn preview_reader(&mut self, path: String) {
        self.preview_reader_stop();
        let stop = Arc::new(AtomicBool::new(false));
        self.live.preview.reader = Some(stop.clone());
        let tune = self.live.preview.tune;
        let spawned = std::thread::Builder::new()
            .name("preview".into())
            .spawn(move || {
                let ring = match Ring::open(std::path::Path::new(&path)) {
                    Ok(r) => r,
                    Err(e) => return log::warn!("preview: {path}: {e}"),
                };
                let (w, h) = ring.size();
                let stride = ring.stride();
                while !stop.load(Ordering::Relaxed) {
                    let c = ring.clock();
                    if let Pick::Show { slot, .. } = ring.pick(c.at(mono_ns()), c.rate == 0) {
                        let frame = ring.frame(slot);
                        let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(w, h);
                        // BGRX, `stride` bytes a row.
                        for (y, row) in buf
                            .make_mut_bytes()
                            .chunks_exact_mut(w as usize * 3)
                            .enumerate()
                        {
                            let src = &frame[y * stride..y * stride + w as usize * 4];
                            for (d, s) in row.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
                                d[0] = s[2];
                                d[1] = s[1];
                                d[2] = s[0];
                            }
                        }
                        let stop = stop.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if !stop.load(Ordering::Relaxed) {
                                crate::with_shell(|s| s.preview_frame(tune, buf));
                            }
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
                ring.release_shown();
            });
        if let Err(e) = spawned {
            log::warn!("preview: {e}");
        }
    }

    /// A frame of preview `tune`: on screen, over the app's frame.
    fn preview_frame(&mut self, tune: u64, buf: slint::SharedPixelBuffer<slint::Rgb8Pixel>) {
        if tune != self.live.preview.tune || self.live.preview.reader.is_none() {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_preview_image(slint::Image::from_rgb8(buf));
            if !self.live.preview.shown {
                self.live.preview.shown = true;
                ui.set_preview_shown(true);
            }
        }
    }

    /// The preview is on screen (tests).
    pub fn preview_on(&self) -> bool {
        self.live.preview.playing.is_some()
    }
}
