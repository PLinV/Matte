//! The media interfaces an app may call: player, content, notify, music
//! and audio.

use super::*;
use crate::apps::sandbox_apis::{channel, music_request, pictures_dir, play_request, Pictures};

/// `dev.mattetv.player.v1`, `dev.mattetv.content.v1`, `dev.mattetv.notify.v1`,
/// `dev.mattetv.music.v1` (decisions 0040 and 0061, `sandbox_apis`) and
/// `dev.mattetv.audio.v1` (decision 0041, `sandbox_audio`): one per socket.
pub(super) fn serve_media(s: UnixStream, api: &str, link: &Link, generation: u64, sink: &Sink) {
    let mut c = Connection::new(s);
    let (interface, idl_text) = match api {
        "player" => (player::INTERFACE, idl::PLAYER),
        "content" => (content::INTERFACE, idl::CONTENT),
        "music" => (music::INTERFACE, idl::MUSIC),
        "audio" => (audio::INTERFACE, idl::AUDIO),
        _ => (notify::INTERFACE, idl::NOTIFY),
    };
    let app_dir = Path::new(crate::apps::SANDBOXED_APPS).join(&link.id);
    let to_shell = |req: AppRequest| {
        sink(Update::App {
            generation,
            req: Box::new(req),
        })
    };
    let ok = |c: &mut Connection| {
        rpc::reply(c, &Empty {}, false, &[]).map_err(|_| Fault::permission_denied())
    };
    loop {
        let Ok(mut req) = rpc::recv_request(&mut c) else {
            return;
        };
        if rpc::builtin(&mut c, &req, "shell", &[(interface, idl_text)]).unwrap_or(true) {
            continue;
        }
        if req.interface() != interface {
            let _ = rpc::reply_error(&mut c, &Fault::interface_not_found(req.interface()));
            continue;
        }
        let r: Result<(), Fault> = match req.method.as_str() {
            player::PLAY => req.params::<player::Play>().and_then(|p| {
                let mut pics =
                    Pictures::new(&app_dir, &pictures_dir(&link.id), player::MAX_PICTURE_FILES);
                let p = play_request(p, &mut pics)?;
                to_shell(AppRequest::Play(p));
                ok(&mut c)
            }),
            music::PLAY => req.params::<music::Play>().and_then(|p| {
                let mut pics =
                    Pictures::new(&app_dir, &pictures_dir(&link.id), music::MAX_PICTURE_FILES);
                let m = music_request(p, &mut pics)?;
                to_shell(AppRequest::PlayMusic(m));
                ok(&mut c)
            }),
            player::OPEN_STREAM => req.params::<player::OpenStream>().and_then(|p| {
                let start = open_stream(p, std::mem::take(&mut req.fds), generation)?;
                to_shell(AppRequest::Stream(start));
                ok(&mut c)
            }),
            player::STREAM_BOUNDS => req.params::<ui::Rect>().and_then(|p| {
                let valid = |pos: i64, size: i64| {
                    (1..=10000).contains(&size) && (0..=10000 - size).contains(&pos)
                };
                if !valid(p.x, p.w) || !valid(p.y, p.h) {
                    return Err(Fault::new(
                        player::ERROR_STREAM_REFUSED,
                        serde_json::json!({"reason":"bounds outside the stage"}),
                    ));
                }
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Bounds {
                    rect: [p.x as u32, p.y as u32, p.w as u32, p.h as u32],
                }));
                ok(&mut c)
            }),
            player::DECODERS => crate::apps::sandbox_apis::decoders().and_then(|d| {
                rpc::reply(&mut c, &d, false, &[]).map_err(|_| Fault::permission_denied())
            }),
            player::STREAM_PLAY => {
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Play));
                ok(&mut c)
            }
            player::STREAM_PAUSE => {
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Pause));
                ok(&mut c)
            }
            player::CLOSE_STREAM => {
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Stop));
                ok(&mut c)
            }
            method @ (player::EVENTS | music::EVENTS) if req.more => {
                match take_events(&c, link, method) {
                    // The connection is the stream's now.
                    Ok(()) => return,
                    Err(f) => Err(f),
                }
            }
            player::EVENTS | music::EVENTS => Err(Fault::expected_more()),
            audio::EVENTS if req.more => match serve_audio_events(&c, link, &to_shell) {
                // Served until it ended.
                Ok(()) => return,
                Err(f) => Err(f),
            },
            audio::EVENTS => Err(Fault::expected_more()),
            audio::START | audio::PAUSE | audio::RESUME | audio::STOP => {
                crate::apps::sandbox_audio::request(&req).and_then(|a| {
                    to_shell(AppRequest::Audio(a));
                    ok(&mut c)
                })
            }
            content::PUBLISH => req.params::<content::Publish>().and_then(|p| {
                let mut pics = Pictures::new(
                    &app_dir,
                    &pictures_dir(&link.id),
                    crate::apps::content::MAX_ITEMS * 3,
                );
                let ch = channel(p, &mut pics)?;
                to_shell(AppRequest::Publish { channel: ch });
                ok(&mut c)
            }),
            content::UNPUBLISH => req.params::<content::Unpublish>().and_then(|p| {
                to_shell(AppRequest::Unpublish { id: p.id });
                ok(&mut c)
            }),
            notify::NOTIFY => req.params::<notify::Notify>().and_then(|p| {
                to_shell(notify_request(p, link)?);
                ok(&mut c)
            }),
            m => Err(Fault::method_not_found(m)),
        };
        if let Err(f) = r {
            if rpc::reply_error(&mut c, &f).is_err() {
                return;
            }
        }
    }
}

/// `OpenStream`: the pipes the app's video and sound go down, from the fds
/// that came with the call.
fn open_stream(
    p: player::OpenStream,
    mut fds: Vec<std::os::fd::OwnedFd>,
    generation: u64,
) -> Result<matte_ipc::app::StreamRequest, Fault> {
    let frame_rate = match p.frame_rate {
        Some(r) => Some(
            r.valid()
                .ok_or_else(|| Fault::invalid_parameter("`frame_rate`"))?,
        ),
        None => None,
    };
    let mut take = |i: Option<i64>| -> Result<Option<std::os::fd::OwnedFd>, Fault> {
        match i {
            None => Ok(None),
            Some(i) => usize::try_from(i)
                .ok()
                .filter(|&i| i < fds.len())
                .map(|i| Some(fds.remove(i)))
                .ok_or_else(|| {
                    Fault::new(
                        player::ERROR_STREAM_REFUSED,
                        serde_json::json!({ "reason": "no such fd" }),
                    )
                }),
        }
    };
    // Audio first: removing it doesn't move a lower video index.
    let (vi, ai) = (p.video_fd, p.audio_fd);
    let (video, audio) = if ai.unwrap_or(-1) > vi.unwrap_or(-1) {
        let a = take(ai)?;
        (take(vi)?, a)
    } else {
        let v = take(vi)?;
        (v, take(ai)?)
    };
    if video.is_none() && audio.is_none() {
        return Err(Fault::new(
            player::ERROR_STREAM_REFUSED,
            serde_json::json!({ "reason": "neither video nor sound" }),
        ));
    }
    let pipes = crate::apps::stream_pipes::open(generation, video, audio).map_err(|e| {
        log::warn!("stream: {e}");
        Fault::new(
            player::ERROR_STREAM_REFUSED,
            serde_json::json!({ "reason": e }),
        )
    })?;
    Ok(matte_ipc::app::StreamRequest::Start {
        video: pipes.video,
        audio: pipes.audio,
        audio_offset_ms: p.audio_offset_ms,
        frame_rate,
    })
}

/// Player's or music's `Events` (`method`): the connection becomes the
/// app's stream of them. Ok once it has.
fn take_events(c: &Connection, link: &Link, method: &str) -> Result<(), Fault> {
    let stream = c
        .stream()
        .try_clone()
        .map_err(|_| Fault::permission_denied());
    match (stream, link.streams.lock()) {
        (Ok(st), Ok(mut s)) => {
            let (slot, taken) = if method == player::EVENTS {
                (&mut s.player, player::ERROR_ALREADY_LISTENING)
            } else {
                (&mut s.music, music::ERROR_ALREADY_LISTENING)
            };
            if slot.is_none() {
                *slot = Some(Connection::new(st));
                return Ok(());
            }
            Err(Fault::new(taken, serde_json::json!({})))
        }
        _ => Err(Fault::permission_denied()),
    }
}

/// Audio's `Events`: served on this connection (`sandbox_audio`) until it
/// ends. Ok once it has.
fn serve_audio_events(
    c: &Connection,
    link: &Link,
    to_shell: &dyn Fn(AppRequest),
) -> Result<(), Fault> {
    let stream = c
        .stream()
        .try_clone()
        .map_err(|_| Fault::permission_denied());
    let (tx, rx) = std::sync::mpsc::channel();
    match (stream, link.streams.lock()) {
        (Ok(st), Ok(mut s)) if s.audio.is_none() => {
            for n in std::mem::take(&mut s.audio_queued) {
                let _ = tx.send(n);
            }
            s.audio = Some(tx);
            drop(s);
            // Its pipe couldn't be opened: the shell's stream
            // ends too.
            let give_up = || to_shell(AppRequest::Audio(AudioRequest::Stop));
            crate::apps::sandbox_audio::serve_events(Connection::new(st), rx, give_up);
            if let Ok(mut s) = link.streams.lock() {
                s.audio = None;
            }
            Ok(())
        }
        (Ok(_), Ok(_)) => Err(Fault::new(
            audio::ERROR_ALREADY_LISTENING,
            serde_json::json!({}),
        )),
        _ => Err(Fault::permission_denied()),
    }
}

/// `Notify`: a toast, its text checked, at most `notify::PER_MINUTE` a
/// minute.
fn notify_request(p: notify::Notify, link: &Link) -> Result<AppRequest, Fault> {
    if p.text.chars().count() > notify::MAX_TEXT || p.text.trim().is_empty() {
        return Err(Fault::new(
            notify::ERROR_TOO_LONG,
            serde_json::json!({ "max": notify::MAX_TEXT }),
        ));
    }
    {
        let mut t = link.toasts.lock().map_err(|_| Fault::permission_denied())?;
        let now = std::time::Instant::now();
        while t
            .front()
            .is_some_and(|f| now.duration_since(*f) > Duration::from_secs(60))
        {
            t.pop_front();
        }
        if t.len() >= notify::PER_MINUTE {
            return Err(Fault::new(notify::ERROR_TOO_OFTEN, serde_json::json!({})));
        }
        t.push_back(now);
    }
    Ok(AppRequest::Notify {
        text: p.text.chars().filter(|c| !c.is_control()).collect(),
        tone: match p.tone {
            notify::Tone::Success => matte_ipc::app::Tone::Success,
            notify::Tone::Info => matte_ipc::app::Tone::Info,
            notify::Tone::Warning => matte_ipc::app::Tone::Warning,
        },
        history: p.history,
    })
}
