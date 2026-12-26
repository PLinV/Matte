//! The SDK of a sandboxed Matte app (decisions 0035 to 0039): the
//! system's APIs as blocking calls, and one channel of events.
//!
//! ```no_run
//! let app = matte_sdk::App::connect().unwrap();
//! let mut surface = app.create_surface(1280, 720).unwrap();
//! let px = surface.buffer_mut(0);
//! px.fill(255);
//! surface.commit(0, &[]).unwrap();
//! app.ready().unwrap();
//! for e in app.events() {
//!     match e {
//!         matte_sdk::Event::Stop => break,
//!         _ => {}
//!     }
//! }
//! ```
//!
//! The APIs are Unix sockets in `$MATTE_API_DIR` (`/run/matte`): `ui` and
//! `lifecycle` always, `storage` with a `storage.shared.*` permission,
//! `player`, `content`, `notify` and `audio` when `min_api` names them.

mod surface;

pub use surface::*;

use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
pub use matte_api::notify::Tone;
use matte_api::rpc::{self, CallError, Reply};
pub use matte_api::{content, music, player};
use matte_api::{lifecycle, storage, ui, Connection, Empty};

pub use matte_api::storage::{Entry, Kind};
pub use matte_api::ui::{Rect, RequestText, TextLayout};

/// Something to do, which the system gives to an app that accepts it (its
/// manifest's `intents`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// Show the start screen: the viewer picked the app's icon. Only the
    /// system sends it.
    Launch,
    /// Show what the URI names.
    Uri(String),
}

/// What happens to the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Do what the intent says.
    Open(Intent),
    /// About to be frozen; then thawed.
    Suspend,
    Resume,
    /// Save and exit.
    Stop,
    /// Draw the next frame now.
    Frame,
    /// The shell no longer reads this buffer.
    Released(usize),
    /// The viewer pressed something: "up", "ok", "back", ...
    Action(String),
    /// What the viewer typed in the system keyboard (`None`: cancelled).
    Text(Option<String>),
    /// Covered (false) or uncovered by the system.
    Visible(bool),
    /// The stage's size in pixels.
    Resize(u32, u32),
    /// The viewer chose another language (a BCP 47 tag): after
    /// [`App::language`] was asked once.
    Language(String),
    /// An event stream ended: the system is gone.
    Closed,
    /// [`Waker::wake`] was called: another thread has work for the event
    /// loop (Slint's `invoke_from_event_loop`).
    Wake,
}

/// What happens to the app's audio stream ([`App::audio_start`]).
#[derive(Debug)]
pub enum AudioEvent {
    /// The player reads it: write into this pipe with [`AudioWriter`]. It
    /// blocks while the player holds enough, which paces the app; a write
    /// that fails means the stream is over.
    Started(std::fs::File),
    /// It ended: stopped, the app left the screen, something else plays,
    /// or it couldn't play (why, in words for the viewer).
    Ended(Option<String>),
}

/// Writes an audio stream's pipe: a WAV header, then samples.
pub struct AudioWriter {
    pipe: std::fs::File,
}

impl AudioWriter {
    /// Write the header for interleaved S16LE samples at `rate` and
    /// `channels` (the ones given to [`App::audio_start`]).
    pub fn new(mut pipe: std::fs::File, rate: u32, channels: u16) -> std::io::Result<Self> {
        use std::io::Write;
        pipe.write_all(&matte_api::audio::wav_header(rate, channels))?;
        Ok(AudioWriter { pipe })
    }

    /// Interleaved samples. An error: the stream is over.
    pub fn write(&mut self, samples: &[i16]) -> std::io::Result<()> {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.write_bytes(&bytes)
    }

    /// Samples already in bytes (S16LE, interleaved).
    pub fn write_bytes(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        self.pipe.write_all(bytes)
    }
}

/// Wakes the thread waiting on [`App::next_event_timeout`] with an
/// [`Event::Wake`]. Cheap to clone, usable from any thread.
#[derive(Clone)]
pub struct Waker(Sender<Event>);

impl Waker {
    /// `false`: the app is gone.
    pub fn wake(&self) -> bool {
        self.0.send(Event::Wake).is_ok()
    }
}

pub type Error = CallError;

fn dir() -> PathBuf {
    std::env::var_os("MATTE_API_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| matte_api::APP_SOCKET_DIR.into())
}

fn connect(api: &str) -> Result<Connection, Error> {
    Connection::connect(&dir().join(format!("{api}.sock"))).map_err(CallError::Wire)
}

pub struct App {
    lifecycle: Mutex<Connection>,
    ui: Mutex<Connection>,
    events: Receiver<Event>,
    waker: Sender<Event>,
}

/// Read an Events stream into the channel until it ends.
fn pump<T: serde::de::DeserializeOwned + Send + 'static>(
    mut c: Connection,
    tx: Sender<Event>,
    map: fn(T) -> Option<Event>,
) {
    std::thread::spawn(move || loop {
        match rpc::recv_reply::<T>(&mut c) {
            Ok(r) => {
                if let Some(e) = map(r.parameters) {
                    if tx.send(e).is_err() {
                        return;
                    }
                }
                if !r.continues {
                    let _ = tx.send(Event::Closed);
                    return;
                }
            }
            Err(_) => {
                let _ = tx.send(Event::Closed);
                return;
            }
        }
    });
}

impl App {
    /// Connect to the system's APIs and start receiving events.
    pub fn connect() -> Result<App, Error> {
        let (tx, rx) = channel();
        let mut lc_events = connect("lifecycle")?;
        rpc::send_call(&mut lc_events, lifecycle::EVENTS, &Empty {}, true, &[])?;
        pump(lc_events, tx.clone(), |r: lifecycle::EventReply| {
            Some(match r.event.kind {
                lifecycle::EventKind::Open => {
                    let i = r.event.intent?;
                    Event::Open(match i.kind {
                        lifecycle::IntentKind::Launch => Intent::Launch,
                        lifecycle::IntentKind::Uri => Intent::Uri(i.uri?),
                    })
                }
                lifecycle::EventKind::Suspend => Event::Suspend,
                lifecycle::EventKind::Resume => Event::Resume,
                lifecycle::EventKind::Stop => Event::Stop,
            })
        });
        let mut ui_events = connect("ui")?;
        rpc::send_call(&mut ui_events, ui::EVENTS, &Empty {}, true, &[])?;
        pump(ui_events, tx.clone(), |r: ui::EventReply| {
            let e = r.event;
            Some(match e.kind {
                ui::EventKind::Frame => Event::Frame,
                ui::EventKind::Released => Event::Released(e.buffer_index? as usize),
                ui::EventKind::Action => Event::Action(e.action?),
                ui::EventKind::Text => Event::Text(e.text),
                ui::EventKind::Visible => Event::Visible(e.visible?),
                ui::EventKind::Resize => Event::Resize(e.width? as u32, e.height? as u32),
                ui::EventKind::Language => Event::Language(e.language?),
            })
        });
        Ok(App {
            lifecycle: Mutex::new(connect("lifecycle")?),
            ui: Mutex::new(connect("ui")?),
            events: rx,
            waker: tx,
        })
    }

    /// A [`Waker`] for this app's event loop.
    pub fn waker(&self) -> Waker {
        Waker(self.waker.clone())
    }

    /// Every event, blocking. When the system goes away it yields
    /// [`Event::Closed`]: stop there, it doesn't end by itself.
    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.iter()
    }

    pub fn next_event(&self) -> Option<Event> {
        self.events.recv().ok()
    }

    /// The next event if one comes within `timeout`: for an event loop that
    /// also runs timers and animations (Slint's). `Err(Disconnected)`: the
    /// system is gone.
    pub fn next_event_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Event, std::sync::mpsc::RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }

    /// An event already waiting, without blocking.
    pub fn try_next_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    fn lc<P: serde::Serialize>(&self, method: &str, p: &P) -> Result<(), Error> {
        let mut c = self
            .lifecycle
            .lock()
            .map_err(|_| CallError::Decode("poisoned".into()))?;
        rpc::call::<_, Empty>(&mut c, method, p, &[]).map(|_| ())
    }

    /// The first frame is on its way. An update must call it within 15 s
    /// of its first launch, or it is rolled back.
    pub fn ready(&self) -> Result<(), Error> {
        self.lc(lifecycle::READY, &Empty {})
    }

    /// Leave (Back on the first screen).
    pub fn request_quit(&self) -> Result<(), Error> {
        self.lc(lifecycle::REQUEST_QUIT, &Empty {})
    }

    /// Send an intent: the system opens the app that accepts it. `Launch`
    /// is refused: it names no app.
    pub fn send_intent(&self, intent: &Intent) -> Result<(), Error> {
        let (kind, uri) = match intent {
            Intent::Launch => (lifecycle::IntentKind::Launch, None),
            Intent::Uri(uri) => (lifecycle::IntentKind::Uri, Some(uri.clone())),
        };
        let intent = lifecycle::Intent { kind, uri };
        self.lc(lifecycle::SEND_INTENT, &lifecycle::SendIntent { intent })
    }

    /// Send a `uri` intent: open `uri` with the app that accepts it.
    pub fn open_uri(&self, uri: &str) -> Result<(), Error> {
        self.send_intent(&Intent::Uri(uri.into()))
    }

    pub fn request_text(&self, title: &str, max_length: u32, secret: bool) -> Result<(), Error> {
        let mut c = self
            .ui
            .lock()
            .map_err(|_| CallError::Decode("poisoned".into()))?;
        rpc::call::<_, Empty>(
            &mut c,
            ui::REQUEST_TEXT,
            &ui::RequestText {
                title: title.into(),
                max_length: max_length as i64,
                secret,
                ..Default::default()
            },
            &[],
        )
        .map(|_| ())
    }

    /// The system keyboard with all its options (an address layout, the
    /// text it starts with, ...). The answer is an `Event::Text`.
    pub fn request_text_with(&self, request: &ui::RequestText) -> Result<(), Error> {
        let mut c = self
            .ui
            .lock()
            .map_err(|_| CallError::Decode("poisoned".into()))?;
        rpc::call::<_, Empty>(&mut c, ui::REQUEST_TEXT, request, &[]).map(|_| ())
    }

    /// Render node path ("/dev/dri/renderD128") when the shell draws with the
    /// GPU and this app has the `gpu` permission; `None` means use CPU `memfd`.
    /// The language the viewer chose for the box, a BCP 47 tag ("en",
    /// "fr"): show the app's text in it if it can. From then on,
    /// [`Event::Language`] says when it changes.
    pub fn language(&self) -> Result<String, Error> {
        let mut c = self
            .ui
            .lock()
            .map_err(|_| CallError::Decode("poisoned".into()))?;
        let r: Reply<ui::LanguageReply> = rpc::call(&mut c, ui::GET_LANGUAGE, &Empty {}, &[])?;
        Ok(r.parameters.language)
    }

    pub fn render_node(&self) -> Result<Option<String>, Error> {
        let mut c = self
            .ui
            .lock()
            .map_err(|_| CallError::Decode("poisoned".into()))?;
        let r: Reply<ui::RenderNodeReply> = rpc::call(&mut c, ui::GET_RENDER_NODE, &Empty {}, &[])?;
        Ok(r.parameters.path)
    }

    /// The viewer's drives, with a `storage.shared.media` permission.
    pub fn storage(&self) -> Result<Storage, Error> {
        Ok(Storage {
            c: connect("storage")?,
        })
    }

    /// The system's music player (`min_api` names `music`): a queue of
    /// http(s) URLs, which goes on once the app is left. Covers are paths
    /// under `/data` or `/cache`.
    pub fn play_music(&self, request: &matte_api::music::Play) -> Result<(), Error> {
        let mut c = connect("music")?;
        rpc::call::<_, Empty>(&mut c, matte_api::music::PLAY, request, &[]).map(|_| ())
    }

    /// Which item plays and where it is, then how it ended, one event at a
    /// time (`music`).
    pub fn music_events(&self) -> Result<impl Iterator<Item = matte_api::music::Event>, Error> {
        let mut c = connect("music")?;
        rpc::send_call(&mut c, matte_api::music::EVENTS, &Empty {}, true, &[])?;
        Ok(std::iter::from_fn(move || {
            rpc::recv_reply::<matte_api::music::Event>(&mut c)
                .ok()
                .map(|r| r.parameters)
        }))
    }

    /// The system player (`min_api` names `player`): it plays an http(s)
    /// URL full screen; pictures are paths under `/data` or `/cache`.
    pub fn play(&self, request: &matte_api::player::Play) -> Result<(), Error> {
        let mut c = connect("player")?;
        rpc::call::<_, Empty>(&mut c, matte_api::player::PLAY, request, &[]).map(|_| ())
    }

    /// What the system player decodes on this box, and how (hardware, the
    /// CPU, or both): a codec left out doesn't play (decision 0067). A
    /// system older than it answers `MethodNotFound`.
    pub fn decoders(&self) -> Result<player::Decoders, Error> {
        let mut c = connect("player")?;
        rpc::call::<_, player::Decoders>(&mut c, player::DECODERS, &Empty {}, &[])
            .map(|r| r.parameters)
    }

    /// Play what the app writes into these
    /// pipes (the read ends; IVF video, ADTS sound) under its UI. It opens
    /// paused: [`App::stream_play`] starts it. Its news comes on
    /// [`App::player_events`] with url `"stream"`.
    pub fn open_stream(
        &self,
        video: Option<BorrowedFd>,
        audio: Option<BorrowedFd>,
        audio_offset_ms: i64,
    ) -> Result<(), Error> {
        self.open_stream_with(video, audio, audio_offset_ms, None)
    }

    /// [`App::open_stream`] for a video that fills the screen, with its
    /// frame rate (24000/1001 as `(24000, 1001)`): the TV's refresh rate
    /// follows it, as the viewer set. A system older than this plays it at
    /// the rate the TV is at.
    pub fn open_stream_at(
        &self,
        video: BorrowedFd,
        audio: Option<BorrowedFd>,
        audio_offset_ms: i64,
        (num, den): (u32, u32),
    ) -> Result<(), Error> {
        let rate = player::FrameRate {
            num: num.into(),
            den: den.into(),
        };
        match self.open_stream_with(Some(video), audio, audio_offset_ms, Some(rate)) {
            Err(CallError::Remote(f)) if f == rpc::Fault::invalid_parameter("`frame_rate`") => {
                self.open_stream(Some(video), audio, audio_offset_ms)
            }
            r => r,
        }
    }

    fn open_stream_with(
        &self,
        video: Option<BorrowedFd>,
        audio: Option<BorrowedFd>,
        audio_offset_ms: i64,
        frame_rate: Option<player::FrameRate>,
    ) -> Result<(), Error> {
        let fds: Vec<BorrowedFd> = video.into_iter().chain(audio).collect();
        let req = matte_api::player::OpenStream {
            video_fd: video.map(|_| 0),
            audio_fd: audio.map(|_| if video.is_some() { 1 } else { 0 }),
            audio_offset_ms,
            frame_rate,
        };
        let mut c = connect("player")?;
        rpc::call::<_, Empty>(&mut c, matte_api::player::OPEN_STREAM, &req, &fds).map(|_| ())
    }

    /// Position the app's video in ten-thousandths of the stage (it is
    /// fitted in `rect`, in its own shape, and centred) and request
    /// dropped frame counts with subsequent stream progress reports.
    pub fn stream_bounds(&self, rect: Rect) -> Result<(), Error> {
        let mut c = connect("player")?;
        rpc::call::<_, Empty>(&mut c, player::STREAM_BOUNDS, &rect, &[]).map(|_| ())
    }

    /// Play the stream.
    pub fn stream_play(&self) -> Result<(), Error> {
        self.stream_call(matte_api::player::STREAM_PLAY)
    }

    /// Hold it.
    pub fn stream_pause(&self) -> Result<(), Error> {
        self.stream_call(matte_api::player::STREAM_PAUSE)
    }

    /// End it; closing the pipes does too.
    pub fn close_stream(&self) -> Result<(), Error> {
        self.stream_call(matte_api::player::CLOSE_STREAM)
    }

    fn stream_call(&self, method: &str) -> Result<(), Error> {
        let mut c = connect("player")?;
        rpc::call::<_, Empty>(&mut c, method, &Empty {}, &[]).map(|_| ())
    }

    /// Where playback is and how it ended, one event at a time (`player`).
    pub fn player_events(&self) -> Result<impl Iterator<Item = matte_api::player::Event>, Error> {
        let mut c = connect("player")?;
        rpc::send_call(&mut c, matte_api::player::EVENTS, &Empty {}, true, &[])?;
        Ok(std::iter::from_fn(move || {
            rpc::recv_reply::<matte_api::player::Event>(&mut c)
                .ok()
                .map(|r| r.parameters)
        }))
    }

    /// A row on Home (`min_api` names `content`), kept until replaced.
    pub fn publish(&self, channel: &matte_api::content::Publish) -> Result<(), Error> {
        let mut c = connect("content")?;
        rpc::call::<_, Empty>(&mut c, matte_api::content::PUBLISH, channel, &[]).map(|_| ())
    }

    pub fn unpublish(&self, id: &str) -> Result<(), Error> {
        let mut c = connect("content")?;
        rpc::call::<_, Empty>(
            &mut c,
            matte_api::content::UNPUBLISH,
            &matte_api::content::Unpublish { id: id.into() },
            &[],
        )
        .map(|_| ())
    }

    /// Sound the app makes itself (`min_api` names `audio`, decision
    /// 0041): the system player plays it while the app stays on screen.
    /// What comes of it is an [`AudioEvent`] from [`App::audio_events`]:
    /// [`AudioEvent::Started`] with the pipe to write into, or
    /// [`AudioEvent::Ended`] with why not. A stream already open ends first.
    /// `rate`: 8 to 192 kHz; `channels`: 1 to 8.
    pub fn audio_start(&self, rate: u32, channels: u16) -> Result<(), Error> {
        let start = matte_api::audio::Start {
            rate: rate.into(),
            channels: channels.into(),
        };
        self.audio_call(matte_api::audio::START, &start)
    }

    /// Hold the sound at once; [`App::audio_resume`] goes on. To drop what
    /// is queued (a skip, a seek), start a new stream.
    pub fn audio_pause(&self) -> Result<(), Error> {
        self.audio_call(matte_api::audio::PAUSE, &Empty {})
    }

    pub fn audio_resume(&self) -> Result<(), Error> {
        self.audio_call(matte_api::audio::RESUME, &Empty {})
    }

    /// End the stream (closing its pipe does too).
    pub fn audio_stop(&self) -> Result<(), Error> {
        self.audio_call(matte_api::audio::STOP, &Empty {})
    }

    fn audio_call<P: serde::Serialize>(&self, method: &str, p: &P) -> Result<(), Error> {
        let mut c = connect("audio")?;
        rpc::call::<_, Empty>(&mut c, method, p, &[]).map(|_| ())
    }

    /// The audio stream's news, one at a time (`audio`). Call it once,
    /// on a thread of its own.
    pub fn audio_events(&self) -> Result<impl Iterator<Item = AudioEvent>, Error> {
        use matte_api::audio::{EventKind, EventReply, EVENTS};
        let mut c = connect("audio")?;
        rpc::send_call(&mut c, EVENTS, &Empty {}, true, &[])?;
        Ok(std::iter::from_fn(move || {
            let r = rpc::recv_reply::<EventReply>(&mut c).ok()?;
            Some(match r.parameters.event.kind {
                EventKind::Started => match r.fds.into_iter().next() {
                    Some(fd) => AudioEvent::Started(std::fs::File::from(fd)),
                    None => AudioEvent::Ended(Some("The sound couldn't start".into())),
                },
                EventKind::Ended => AudioEvent::Ended(r.parameters.event.error),
            })
        }))
    }

    /// A toast (`min_api` names `notify`).
    pub fn notify(
        &self,
        text: &str,
        tone: matte_api::notify::Tone,
        history: bool,
    ) -> Result<(), Error> {
        let mut c = connect("notify")?;
        rpc::call::<_, Empty>(
            &mut c,
            matte_api::notify::NOTIFY,
            &matte_api::notify::Notify {
                text: text.into(),
                tone,
                history,
            },
            &[],
        )
        .map(|_| ())
    }
}

pub struct Storage {
    c: Connection,
}

impl Storage {
    pub fn locations(&mut self) -> Result<Vec<Entry>, Error> {
        let r: Reply<storage::LocationsReply> =
            rpc::call(&mut self.c, storage::LOCATIONS, &Empty {}, &[])?;
        Ok(r.parameters.locations)
    }

    /// A folder's entries from `offset`, and whether there are more.
    pub fn list(&mut self, handle: &str, offset: usize) -> Result<(Vec<Entry>, bool), Error> {
        let r: Reply<storage::ListReply> = rpc::call(
            &mut self.c,
            storage::LIST,
            &storage::List {
                handle: handle.into(),
                offset: offset as i64,
            },
            &[],
        )?;
        Ok((r.parameters.entries, r.parameters.truncated))
    }

    /// A file, opened by the system.
    pub fn open(&mut self, handle: &str, write: bool) -> Result<std::fs::File, Error> {
        let r: Reply<storage::OpenReply> = rpc::call(
            &mut self.c,
            storage::OPEN,
            &storage::Open {
                handle: handle.into(),
                write,
            },
            &[],
        )?;
        r.fds
            .into_iter()
            .next()
            .map(std::fs::File::from)
            .ok_or_else(|| CallError::Decode("no fd with the reply".into()))
    }
}
