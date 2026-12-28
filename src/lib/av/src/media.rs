//! An open title: demuxing, decoding and the subtitle renderer.

use std::ffi::{c_char, c_int, c_void, CStr, CString};

use crate::ffi::*;
use crate::*;

/// An open title, read from a file or a [`Source`].
pub struct Media {
    t: *mut tav,
    /// Audio output channels and bytes per sample (set_audio_output).
    channels: usize,
    sample_bytes: usize,
    /// What the C side reads from: dropped after `tav_close` (fields drop
    /// after `Drop::drop`).
    source: Option<Box<Box<dyn Source>>>,
}

// The C side has no thread affinity; one owner at a time.
unsafe impl Send for Media {}

impl Media {
    /// Open `url` (a path or anything FFmpeg opens). With `hwaccel`, video
    /// decodes on the GPU (VA-API) when it can.
    pub fn open(url: &str, hwaccel: bool) -> Result<Self, String> {
        Self::open_with(
            url,
            &OpenOptions {
                hwaccel,
                ..Default::default()
            },
        )
    }

    /// Open a title that isn't a file: its bytes come from `source`.
    pub fn open_source(source: Box<dyn Source>, hwaccel: bool) -> Result<Self, String> {
        Self::open_source_with(
            source,
            &OpenOptions {
                hwaccel,
                ..Default::default()
            },
        )
    }

    pub fn open_with(url: &str, o: &OpenOptions) -> Result<Self, String> {
        let u = CString::new(url).map_err(|e| e.to_string())?;
        Self::open_raw(u.as_ptr(), std::ptr::null(), o, None)
    }

    pub fn open_source_with(source: Box<dyn Source>, o: &OpenOptions) -> Result<Self, String> {
        let described = source.describe();
        // Boxed twice: C keeps a plain pointer to the inner box.
        let mut source = Box::new(source);
        let io = RawIo {
            opaque: &mut *source as *mut Box<dyn Source> as *mut c_void,
            read: source_read,
            seek: source.seekable().then_some(source_seek),
        };
        let media = Self::open_raw(std::ptr::null(), &io, o, Some(source))?;
        for (id, lang) in &described.languages {
            if let Ok(l) = CString::new(lang.as_str()) {
                unsafe { tav_set_stream_language(media.t, *id, l.as_ptr()) };
            }
        }
        if let Some(us) = described.duration_us {
            unsafe { tav_set_duration(media.t, us) };
        }
        if let Some(p) = &described.dvd_palette {
            unsafe { tav_set_dvd_palette(media.t, p.as_ptr()) };
        }
        Ok(media)
    }

    fn open_raw(
        url: *const c_char,
        io: *const RawIo,
        o: &OpenOptions,
        source: Option<Box<Box<dyn Source>>>,
    ) -> Result<Self, String> {
        let format = o
            .format
            .as_deref()
            .map(|f| CString::new(f).map_err(|e| e.to_string()))
            .transpose()?;
        let protocols = o
            .protocols
            .as_deref()
            .map(|p| CString::new(p).map_err(|e| e.to_string()))
            .transpose()?;
        let hw_device = hw_device()
            .map(|d| CString::new(d).map_err(|e| e.to_string()))
            .transpose()?;
        let (plane_card, plane_formats) = match &o.plane_device {
            Some((card, fmts)) => (Some(card.clone()), fmts.clone()),
            None => plane_device(),
        };
        let plane_card = plane_card
            .map(|c| CString::new(c).map_err(|e| e.to_string()))
            .transpose()?;
        let m2m = m2m_codecs();
        let m2m_names = m2m
            .iter()
            .map(|c| CString::new(c.codec.as_str()).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let m2m_raw = raw_m2m(&m2m, &m2m_names);
        let no_software_names = match &o.software_video {
            SoftwareVideo::RefusedFor(codecs) => codecs
                .iter()
                .map(|c| CString::new(c.as_str()).map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()?,
            _ => Vec::new(),
        };
        let no_software: Vec<*const c_char> =
            no_software_names.iter().map(|c| c.as_ptr()).collect();
        let raw = RawOpenOpts {
            hwaccel: o.hwaccel as c_int,
            format: format.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
            fps_num: o.frame_rate.map_or(0, |f| f.0 as c_int),
            fps_den: o.frame_rate.map_or(0, |f| f.1 as c_int),
            no_video: !o.video as c_int,
            no_audio: !o.audio as c_int,
            protocols: protocols.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            hw_device: hw_device.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            m2m: if m2m_raw.is_empty() {
                std::ptr::null()
            } else {
                m2m_raw.as_ptr()
            },
            n_m2m: m2m_raw.len() as c_int,
            no_software_all: (o.software_video == SoftwareVideo::Refused) as c_int,
            no_software: if no_software.is_empty() {
                std::ptr::null()
            } else {
                no_software.as_ptr()
            },
            n_no_software: no_software.len() as c_int,
            probe_bytes: o.probe_bytes.unwrap_or(0) as c_int,
            plane_card: plane_card
                .as_ref()
                .map_or(std::ptr::null(), |c| c.as_ptr()),
            plane_formats: if plane_formats.is_empty() {
                std::ptr::null()
            } else {
                plane_formats.as_ptr()
            },
            n_plane_formats: plane_formats.len() as c_int,
        };
        let mut err = [0 as c_char; 256];
        let t = unsafe { tav_open_ex(url, io, &raw, err.as_mut_ptr(), err.len() as c_int) };
        if t.is_null() {
            // The source says better than FFmpeg why it failed.
            return Err(source
                .as_ref()
                .and_then(|s| s.error())
                .unwrap_or_else(|| cstr(&err)));
        }
        Ok(Self {
            t,
            channels: 0,
            sample_bytes: 2,
            source,
        })
    }

    /// Why its source can't be read, if it has one and it can't.
    fn source_error(&self) -> Option<String> {
        self.source.as_ref().and_then(|s| s.error())
    }

    pub fn info(&self) -> Info {
        let mut r: RawInfo = unsafe { std::mem::zeroed() };
        unsafe { tav_info(self.t, &mut r) };
        let opt = |s: String| (!s.is_empty()).then_some(s);
        Info {
            duration_us: (r.duration_us > 0).then_some(r.duration_us),
            video: (r.width > 0).then_some((r.width as u32, r.height as u32)),
            fps: if r.fps_num > 0 && r.fps_den > 0 {
                (r.fps_num as u32, r.fps_den as u32)
            } else {
                (0, 1)
            },
            transfer: match r.transfer {
                1 => Transfer::Pq,
                2 => Transfer::Hlg,
                _ => Transfer::Sdr,
            },
            hw: r.hw != 0,
            video_codec: cstr(&r.video_codec),
            audio: (r.audio_channels > 0).then(|| {
                (
                    cstr(&r.audio_codec),
                    r.audio_channels as u32,
                    r.audio_rate as u32,
                    opt(cstr(&r.audio_lang)),
                )
            }),
            title: opt(cstr(&r.title)),
            mastering: (r.mastering_max > 0.0 || r.max_cll > 0 || r.mastering_xy[0] > 0.0).then(
                || Mastering {
                    primaries: [
                        (r.mastering_xy[0], r.mastering_xy[1]),
                        (r.mastering_xy[2], r.mastering_xy[3]),
                        (r.mastering_xy[4], r.mastering_xy[5]),
                    ],
                    white: (r.mastering_xy[6], r.mastering_xy[7]),
                    max_nits: r.mastering_max,
                    min_nits: r.mastering_min,
                    max_cll: r.max_cll.max(0) as u32,
                    max_fall: r.max_fall.max(0) as u32,
                },
            ),
            details: Details {
                container: cstr(&r.container),
                video_profile: cstr(&r.video_profile),
                pixel_format: cstr(&r.pixel_format),
                bit_depth: r.bit_depth.max(0) as u32,
                primaries: cstr(&r.primaries),
                transfer: cstr(&r.transfer_name),
                range: cstr(&r.range),
                video_bitrate: (r.video_bitrate > 0).then_some(r.video_bitrate as u64),
                audio_bitrate: (r.audio_bitrate > 0).then_some(r.audio_bitrate as u64),
                bitrate: (r.bitrate > 0).then_some(r.bitrate as u64),
                audio_profile: cstr(&r.audio_profile),
                audio_layout: cstr(&r.audio_layout),
                audio_sample_format: cstr(&r.audio_sample_format),
                audio_tracks: r.audio_tracks.max(0) as u32,
                subtitle_tracks: r.subtitle_tracks.max(0) as u32,
                decode_threads: r.decode_threads.max(0) as u32,
                hw_driver: cstr(&r.hw_driver),
                frame_format: cstr(&r.frame_format),
                frame_sw_format: cstr(&r.frame_sw_format),
                frames_decoded: r.frames_decoded.max(0) as u64,
                gpu_frames: r.gpu_frames.max(0) as u64,
                tone_map: cstr(&r.tone_map),
                decode_errors: r.decode_errors.max(0) as u64,
                audio_bits: r.audio_bits.max(0) as u32,
            },
        }
    }

    /// Send the audio track as it is (`mode`: "ac3", "eac3", "dts" for
    /// the core, "dtshd-ma", "truehd"), in IEC 61937 bursts that `audio`
    /// gives as S16_LE frames: returns their (rate, channels). `None`:
    /// decode again (then call `set_audio_output`).
    pub fn set_passthrough(&mut self, mode: Option<&str>) -> Result<Option<(u32, u32)>, String> {
        let m = mode
            .map(|m| CString::new(m).map_err(|e| e.to_string()))
            .transpose()?;
        let (mut rate, mut ch) = (0, 0);
        let r = unsafe {
            tav_set_passthrough(
                self.t,
                m.as_ref().map_or(std::ptr::null(), |m| m.as_ptr()),
                &mut rate,
                &mut ch,
            )
        };
        if r < 0 {
            return Err(av_error(r));
        }
        if mode.is_none() {
            return Ok(None);
        }
        self.channels = ch as usize;
        self.sample_bytes = 2;
        Ok(Some((rate as u32, ch as u32)))
    }

    /// The screen's signal, from the next frame on: SDR (HDR frames are
    /// tone-mapped into BGRX), or an HDR transfer: frames in it are sent
    /// as they are, XRGB2101010 BT.2020.
    pub fn set_hdr_output(&mut self, signal: Transfer) {
        let t = match signal {
            Transfer::Sdr => 0,
            Transfer::Pq => 1,
            Transfer::Hlg => 2,
        };
        unsafe { tav_set_hdr_output(self.t, t) };
    }

    /// How HDR frames are brought to SDR, from the next one on.
    /// The shell tone-maps HDR frames for an SDR screen on its GPU: those
    /// the GPU's video processing can't are handed out as they are by
    /// [`Self::video_plane`] (decision 0044).
    pub fn set_shell_tone_map(&mut self, on: bool) {
        unsafe { tav_set_shell_tone_map(self.t, on as c_int) }
    }

    pub fn set_tone_mapping(&mut self, profile: ToneMapping) {
        unsafe { tav_set_tone_mapping(self.t, profile as c_int) };
    }

    pub fn set_video_output(&mut self, w: u32, h: u32) {
        unsafe { tav_set_video_output(self.t, w as c_int, h as c_int) };
    }

    /// Samples of `bits` 16 come as S16, 24 and 32 as S32 (little
    /// endian, interleaved). Returns the channel count used (2, 6 or 8).
    pub fn set_audio_output(&mut self, rate: u32, channels: u32, bits: u32) -> Result<u32, String> {
        let r = unsafe {
            tav_set_audio_output(self.t, rate as c_int, channels as c_int, bits as c_int)
        };
        if r < 0 {
            return Err(av_error(r));
        }
        self.channels = r as usize;
        self.sample_bytes = sample_bytes(bits);
        Ok(r as u32)
    }

    /// Decode until the next frame (or the end).
    pub fn next_frame(&mut self) -> Result<Frame, String> {
        let mut pts = i64::MIN;
        let r = unsafe { tav_next(self.t, &mut pts) };
        let pts = (pts != i64::MIN).then_some(pts);
        match r {
            1 => Ok(Frame::Video(pts)),
            2 => Ok(Frame::Audio(pts)),
            // Some demuxers take a failed read for the end of the file.
            0 => self.source_error().map_or(Ok(Frame::End), Err),
            // As tav.c says it at open.
            TAV_ENOSOFTWARE => Err(format!("{SOFTWARE_OFF}{}", self.info().video_codec)),
            e => Err(self.source_error().unwrap_or_else(|| av_error(e))),
        }
    }

    /// Convert the last video frame into `dst` (BGRX, `stride` bytes a row).
    pub fn video(&mut self, dst: &mut [u8], stride: usize) -> Result<(), String> {
        let r = unsafe { tav_video(self.t, dst.as_mut_ptr(), stride as c_int) };
        if r < 0 {
            Err("can't convert the video frame".into())
        } else {
            Ok(())
        }
    }

    /// As [`Media::video`], except for HDR the shell tone-maps for an SDR
    /// screen ([`Media::set_shell_tone_map`]): left in Y'CbCr for it, and
    /// how to convert it returned. `dst` is as large either way (4 bytes a
    /// pixel). With it, where the picture is in `dst` (x, y, w, h): black
    /// bars are around it.
    pub fn video_for_shell(
        &mut self,
        dst: &mut [u8],
        stride: usize,
    ) -> Result<((i32, i32, u32, u32), Option<ShellPixels>), String> {
        let mut pf = RawPlaneFrame::default();
        let r = unsafe { tav_video_ex(self.t, dst.as_mut_ptr(), stride as c_int, &mut pf) };
        if r < 0 {
            return Err("can't convert the video frame".into());
        }
        let yuv = pf.hdr().map(|hdr| ShellPixels {
            dst: pf.dst(),
            encoding: pf.encoding(),
            full_range: pf.full_range != 0,
            hdr,
        });
        Ok((pf.dst(), yuv))
    }

    /// The last video frame for a display plane, kept alive in `hold`
    /// (letting go of the one held there before): `Ok(Err(why))` if it
    /// can't go on one (then [`Media::video`] converts it). HDR for an SDR
    /// screen is tone-mapped by the GPU first, into an NV12 BT.709 surface.
    pub fn video_plane(&mut self, hold: usize) -> Result<Result<PlaneFrame, String>, String> {
        let mut pf = RawPlaneFrame::default();
        let mut why = [0 as c_char; 128];
        let r = unsafe {
            tav_video_plane(
                self.t,
                hold as c_int,
                &mut pf,
                why.as_mut_ptr(),
                why.len() as c_int,
            )
        };
        match r {
            1 => Ok(Ok(PlaneFrame {
                surface: pf.surface as usize,
                src: pf.src.map(|v| v.max(0) as u32),
                dst: pf.dst(),
                encoding: pf.encoding(),
                full_range: pf.full_range != 0,
                hdr: pf.hdr(),
            })),
            0 => Ok(Err(unsafe { CStr::from_ptr(why.as_ptr()) }
                .to_string_lossy()
                .into_owned())),
            e => Err(av_error(e)),
        }
    }

    /// The decoder's surfaces exported so far (their fds are this
    /// process's) and the table's generation: a new one means new surfaces.
    pub fn plane_surfaces(&mut self) -> (Vec<Surface>, u64) {
        let mut p: *const RawSurface = std::ptr::null();
        let mut gen = 0u64;
        let n = unsafe { tav_plane_surfaces(self.t, &mut p, &mut gen) };
        let raw = if n > 0 && !p.is_null() {
            unsafe { std::slice::from_raw_parts(p, n as usize) }
        } else {
            &[]
        };
        let list = raw
            .iter()
            .map(|s| Surface {
                fds: s.fd,
                size: (s.width, s.height),
                fourcc: s.fourcc,
                modifier: s.modifier,
                planes: s.planes.min(4),
                offsets: s.offset,
                pitches: s.pitch,
            })
            .collect();
        (list, gen)
    }

    /// Let go of every frame held for a plane.
    pub fn plane_release(&mut self) {
        unsafe { tav_plane_release(self.t) }
    }

    /// The subtitles showing on the last video frame, laid out, as a value
    /// that changes when they do; 0 when none shows. For frames on a plane,
    /// whose subtitles are a layer of their own ([`Media::draw_subtitles`]).
    pub fn subtitle_sig(&mut self) -> i64 {
        unsafe { tav_subtitle_sig(self.t) }
    }

    /// Draw those subtitles onto `dst` (the output's size, premultiplied
    /// ARGB8888, clear), in the HDR signal when frames are in one: the rows
    /// drawn, if any.
    pub fn draw_subtitles(&mut self, dst: &mut [u8], stride: usize) -> Option<(u32, u32)> {
        let (mut y0, mut y1) = (0, 0);
        let r = unsafe {
            tav_subtitle_draw(self.t, dst.as_mut_ptr(), stride as c_int, &mut y0, &mut y1)
        };
        (r > 0 && y1 > y0).then_some((y0 as u32, y1 as u32))
    }

    /// Let go of the frame held in `hold`.
    pub fn plane_release_one(&mut self, hold: usize) {
        unsafe { tav_plane_release_one(self.t, hold as c_int) }
    }

    /// Why the last video frame can't go on a display plane (software
    /// decoding without a usable plane format, HDR the GPU can't tone-map),
    /// or None.
    pub fn plane_blocker(&mut self) -> Option<String> {
        let mut why = [0 as c_char; 128];
        let r = unsafe { tav_plane_blocker(self.t, why.as_mut_ptr(), why.len() as c_int) };
        (r != 0).then(|| {
            unsafe { CStr::from_ptr(why.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        })
    }

    /// Whether exporting the last video frame on a plane will replace the
    /// software surface table (new resolution or format): callers wait for
    /// queued plane frames to drain first.
    pub fn plane_needs_drain(&mut self) -> bool {
        unsafe { tav_plane_needs_drain(self.t) != 0 }
    }

    /// The last audio frame, interleaved, in the format set_audio_output
    /// chose (as bytes).
    pub fn audio(&mut self) -> Result<&[u8], String> {
        let mut p: *const u8 = std::ptr::null();
        let n = unsafe { tav_audio(self.t, &mut p) };
        if n < 0 {
            return Err(av_error(n));
        }
        Ok(
            unsafe {
                std::slice::from_raw_parts(p, n as usize * self.channels * self.sample_bytes)
            },
        )
    }

    /// Has an audio stream (set_audio_output was accepted).
    pub fn has_audio_output(&self) -> bool {
        self.channels > 0
    }

    /// Every tag of the file, then of its audio stream, as FFmpeg names
    /// them ("artist", "album_artist", "TBPM"...): a key may come twice.
    pub fn tags(&self) -> Vec<(String, String)> {
        extern "C" fn push(out: *mut c_void, key: *const c_char, value: *const c_char) {
            let out = unsafe { &mut *(out as *mut Vec<(String, String)>) };
            let text = |p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
            out.push((text(key), text(value)));
        }
        let mut out: Vec<(String, String)> = Vec::new();
        unsafe { tav_tags(self.t, push, &mut out as *mut _ as *mut c_void) };
        out
    }

    /// The cover art the file carries, as it has it (JPEG, PNG...).
    pub fn cover(&self) -> Option<&[u8]> {
        let mut p: *const u8 = std::ptr::null();
        let n = unsafe { tav_cover(self.t, &mut p) };
        (n > 0 && !p.is_null()).then(|| unsafe { std::slice::from_raw_parts(p, n as usize) })
    }

    /// Every audio and subtitle track, subtitle files last.
    pub fn tracks(&self) -> Vec<Track> {
        let mut raw: Vec<RawTrack> = (0..64).map(|_| unsafe { std::mem::zeroed() }).collect();
        let n = unsafe { tav_tracks(self.t, raw.as_mut_ptr(), raw.len() as c_int) }.max(0) as usize;
        let opt = |s: String| (!s.is_empty()).then_some(s);
        raw[..n]
            .iter()
            .map(|r| Track {
                id: r.id as usize,
                audio: r.kind == 2,
                codec: cstr(&r.codec),
                language: opt(cstr(&r.lang)),
                title: opt(cstr(&r.title)),
                channels: (r.channels > 0).then_some(r.channels as u32),
                default: r.is_default != 0,
                forced: r.forced != 0,
                hearing_impaired: r.hearing_impaired != 0,
                bitmap: r.bitmap != 0,
                external: r.external != 0,
            })
            .collect()
    }

    /// The audio track and the subtitle track in use.
    pub fn selected(&self) -> (Option<usize>, Option<usize>) {
        let (mut a, mut s) = (-1, -1);
        unsafe { tav_selected(self.t, &mut a, &mut s) };
        (
            (a >= 0).then_some(a as usize),
            (s >= 0).then_some(s as usize),
        )
    }

    /// Switch the audio track (same output format). Seek afterwards: the
    /// new track's sound starts where the picture is.
    pub fn select_audio(&mut self, id: usize) -> Result<(), String> {
        let r = unsafe { tav_select_audio(self.t, id as c_int) };
        if r < 0 {
            return Err(av_error(r));
        }
        Ok(())
    }

    /// Show a subtitle track, drawn into the frames (None: no subtitles).
    /// Seek afterwards so an embedded track's packets around now are read.
    pub fn select_subtitle(&mut self, id: Option<usize>) -> Result<(), String> {
        let r = unsafe { tav_select_subtitle(self.t, id.map(|i| i as c_int).unwrap_or(-1)) };
        if r < 0 {
            return Err(av_error(r));
        }
        Ok(())
    }

    /// A text subtitle file (SRT, ASS, WebVTT) as one more track; returns
    /// its id.
    pub fn add_subtitle_file(
        &mut self,
        path: &str,
        language: Option<&str>,
        title: Option<&str>,
    ) -> Result<usize, String> {
        let c = |s: &str| CString::new(s).map_err(|e| e.to_string());
        let (p, l, t) = (
            c(path)?,
            c(language.unwrap_or(""))?,
            c(title.unwrap_or(""))?,
        );
        let mut err = [0 as c_char; 256];
        let r = unsafe {
            tav_add_subtitle_file(
                self.t,
                p.as_ptr(),
                l.as_ptr(),
                t.as_ptr(),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r < 0 {
            return Err(cstr(&err));
        }
        Ok(r as usize)
    }

    /// A text subtitle source (SRT, ASS, WebVTT) as one more track, read
    /// whole from `url` or from `source`: returns its id. Every event is
    /// moved by `offset_us`.
    pub fn add_subtitle(
        &mut self,
        s: SubtitleOptions<'_>,
        from: Option<Box<dyn Source>>,
    ) -> Result<usize, String> {
        let c = |v: &str| CString::new(v).map_err(|e| e.to_string());
        let url = c(s.url)?;
        let format = s.format.map(c).transpose()?;
        let (lang, title) = (c(s.language.unwrap_or(""))?, c(s.title.unwrap_or(""))?);
        // Only used during the call.
        let mut from = from.map(Box::new);
        let io = from.as_mut().map(|b| RawIo {
            opaque: &mut **b as *mut Box<dyn Source> as *mut c_void,
            read: source_read,
            seek: Some(source_seek),
        });
        let mut err = [0 as c_char; 256];
        let r = unsafe {
            tav_add_subtitle(
                self.t,
                url.as_ptr(),
                io.as_ref().map_or(std::ptr::null(), |i| i as *const RawIo),
                format.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
                s.offset_us,
                lang.as_ptr(),
                title.as_ptr(),
                s.forced as c_int,
                s.hearing_impaired as c_int,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r < 0 {
            return Err(from
                .as_ref()
                .and_then(|b| b.error())
                .unwrap_or_else(|| cstr(&err)));
        }
        Ok(r as usize)
    }

    /// Take a subtitle track added with `add_subtitle` (or a file) away;
    /// showing, it goes off.
    pub fn remove_subtitle(&mut self, id: usize) -> Result<(), String> {
        let r = unsafe { tav_remove_subtitle(self.t, id as c_int) };
        if r < 0 {
            Err(av_error(r))
        } else {
            Ok(())
        }
    }

    /// Its video has no timestamps (raw video): frames are timed from the
    /// frame rate, and a seek starts over from the beginning.
    pub fn no_timestamps(&self) -> bool {
        unsafe { tav_no_timestamps(self.t) != 0 }
    }

    /// The font for text subtitles (their files may carry their own).
    pub fn set_subtitle_font(&mut self, path: &str) {
        if let Ok(p) = CString::new(path) {
            unsafe { tav_set_subtitle_font(self.t, p.as_ptr()) };
        }
    }

    /// The viewer's look for text subtitles, from now on.
    pub fn set_subtitle_style(&mut self, s: &SubtitleStyle) {
        let rgb = (s.rgb[0] as u32) << 16 | (s.rgb[1] as u32) << 8 | s.rgb[2] as u32;
        // csrc/tav.h: TAV_SUB_*.
        let background = match s.background {
            SubtitleBackground::Outline => 0,
            SubtitleBackground::Shadow => 1,
            SubtitleBackground::SemiTransparentBox => 2,
            SubtitleBackground::Box => 3,
        };
        unsafe {
            tav_set_subtitle_style(self.t, s.scale as f64, rgb, background);
            tav_set_subtitle_hdr_white(self.t, s.hdr_white_nits as f64);
        }
    }

    pub fn seek(&mut self, us: i64) -> Result<(), String> {
        let r = unsafe { tav_seek(self.t, us) };
        if r < 0 {
            Err(av_error(r))
        } else {
            Ok(())
        }
    }

    /// Read from byte `pos` of the source on (a live channel's time-shift
    /// buffer: no index, no times to seek by); decoding starts again at
    /// the next keyframe.
    pub fn seek_byte(&mut self, pos: u64) -> Result<(), String> {
        let r = unsafe { tav_seek_byte(self.t, pos as i64) };
        if r < 0 {
            Err(av_error(r))
        } else {
            Ok(())
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe { tav_close(self.t) }
    }
}
