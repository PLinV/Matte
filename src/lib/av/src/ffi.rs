//! The C layer's types and functions (`csrc/tav.h`), and the callbacks it
//! reads a [`Source`] through.

use std::ffi::{c_char, c_int, c_void, CStr};

use crate::*;

#[repr(C)]
pub(crate) struct RawInfo {
    pub(crate) duration_us: i64,
    pub(crate) width: c_int,
    pub(crate) height: c_int,
    pub(crate) fps_num: c_int,
    pub(crate) fps_den: c_int,
    pub(crate) transfer: c_int,
    pub(crate) hw: c_int,
    pub(crate) audio_channels: c_int,
    pub(crate) audio_rate: c_int,
    pub(crate) video_codec: [c_char; 32],
    pub(crate) audio_codec: [c_char; 32],
    pub(crate) audio_lang: [c_char; 16],
    pub(crate) title: [c_char; 256],
    pub(crate) container: [c_char; 64],
    pub(crate) video_profile: [c_char; 32],
    pub(crate) pixel_format: [c_char; 32],
    pub(crate) bit_depth: c_int,
    pub(crate) primaries: [c_char; 24],
    pub(crate) transfer_name: [c_char; 24],
    pub(crate) range: [c_char; 8],
    pub(crate) video_bitrate: i64,
    pub(crate) audio_bitrate: i64,
    pub(crate) bitrate: i64,
    pub(crate) audio_profile: [c_char; 32],
    pub(crate) audio_layout: [c_char; 64],
    pub(crate) audio_sample_format: [c_char; 16],
    pub(crate) audio_tracks: c_int,
    pub(crate) subtitle_tracks: c_int,
    pub(crate) decode_threads: c_int,
    pub(crate) hw_driver: [c_char; 160],
    pub(crate) frame_format: [c_char; 32],
    pub(crate) frame_sw_format: [c_char; 32],
    pub(crate) frames_decoded: i64,
    pub(crate) gpu_frames: i64,
    pub(crate) tone_map: [c_char; 64],
    pub(crate) mastering_xy: [f64; 8],
    pub(crate) mastering_max: f64,
    pub(crate) mastering_min: f64,
    pub(crate) max_cll: c_int,
    pub(crate) max_fall: c_int,
    pub(crate) decode_errors: i64,
    pub(crate) audio_bits: c_int,
}

#[repr(C)]
pub(crate) struct RawTrack {
    pub(crate) id: c_int,
    pub(crate) kind: c_int,
    pub(crate) codec: [c_char; 32],
    pub(crate) lang: [c_char; 16],
    pub(crate) title: [c_char; 128],
    pub(crate) channels: c_int,
    pub(crate) is_default: c_int,
    pub(crate) forced: c_int,
    pub(crate) hearing_impaired: c_int,
    pub(crate) bitmap: c_int,
    pub(crate) external: c_int,
}

#[repr(C)]
pub(crate) struct RawOpenOpts {
    pub(crate) hwaccel: c_int,
    pub(crate) format: *const c_char,
    pub(crate) fps_num: c_int,
    pub(crate) fps_den: c_int,
    pub(crate) no_video: c_int,
    pub(crate) no_audio: c_int,
    pub(crate) protocols: *const c_char,
    pub(crate) hw_device: *const c_char,
    pub(crate) m2m: *const RawM2m,
    pub(crate) n_m2m: c_int,
    pub(crate) no_software_all: c_int,
    pub(crate) no_software: *const *const c_char,
    pub(crate) n_no_software: c_int,
    pub(crate) probe_bytes: c_int,
    pub(crate) plane_card: *const c_char,
    pub(crate) plane_formats: *const u32,
    pub(crate) n_plane_formats: c_int,
}

/// `tav_m2m` (tav.h).
#[repr(C)]
pub(crate) struct RawM2m {
    pub(crate) codec: *const c_char,
    pub(crate) max_width: c_int,
    pub(crate) max_height: c_int,
}


#[allow(non_camel_case_types)]
pub(crate) type tav = std::ffi::c_void;

/// `tav_surface` (tav.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawSurface {
    pub(crate) fd: [c_int; 4],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fourcc: u32,
    pub(crate) modifier: u64,
    pub(crate) planes: u32,
    pub(crate) offset: [u32; 4],
    pub(crate) pitch: [u32; 4],
}

/// `tav_plane_frame` (tav.h).
#[repr(C)]
#[derive(Default)]
pub(crate) struct RawPlaneFrame {
    pub(crate) surface: c_int,
    pub(crate) src: [c_int; 4],
    pub(crate) dst: [c_int; 4],
    pub(crate) encoding: c_int,
    pub(crate) full_range: c_int,
    pub(crate) transfer: c_int,
    pub(crate) tone: c_int,
    pub(crate) peak: f64,
}

extern "C" {
    pub(crate) fn tav_video_plane(
        t: *mut tav,
        hold: c_int,
        pf: *mut RawPlaneFrame,
        why: *mut c_char,
        len: c_int,
    ) -> c_int;
    pub(crate) fn tav_plane_surfaces(t: *mut tav, list: *mut *const RawSurface, generation: *mut u64)
        -> c_int;
    pub(crate) fn tav_plane_release(t: *mut tav);
    pub(crate) fn tav_set_shell_tone_map(t: *mut tav, on: c_int);
    pub(crate) fn tav_subtitle_sig(t: *mut tav) -> i64;
    pub(crate) fn tav_subtitle_draw(
        t: *mut tav,
        dst: *mut u8,
        stride: c_int,
        y0: *mut c_int,
        y1: *mut c_int,
    ) -> c_int;
    pub(crate) fn tav_plane_release_one(t: *mut tav, hold: c_int);
    pub(crate) fn tav_plane_blocker(t: *mut tav, why: *mut c_char, len: c_int) -> c_int;
    pub(crate) fn tav_plane_needs_drain(t: *mut tav) -> c_int;
    pub(crate) fn tav_m2m_takes(
        m2m: *const RawM2m,
        n: c_int,
        codec: *const c_char,
        width: c_int,
        height: c_int,
        pix_fmt: *const c_char,
    ) -> c_int;
    pub(crate) fn tav_open_ex(
        url: *const c_char,
        io: *const RawIo,
        opts: *const RawOpenOpts,
        err: *mut c_char,
        len: c_int,
    ) -> *mut tav;
    pub(crate) fn tav_close(t: *mut tav);
    pub(crate) fn tav_info(t: *mut tav, i: *mut RawInfo);
    pub(crate) fn tav_set_video_output(t: *mut tav, w: c_int, h: c_int) -> c_int;
    pub(crate) fn tav_set_tone_mapping(t: *mut tav, profile: c_int);
    pub(crate) fn tav_set_hdr_output(t: *mut tav, transfer: c_int);
    pub(crate) fn tav_set_passthrough(
        t: *mut tav,
        mode: *const c_char,
        rate: *mut c_int,
        channels: *mut c_int,
    ) -> c_int;
    pub(crate) fn tav_pcm_open_iec(
        card: c_int,
        device: c_int,
        ctl: c_int,
        rate: c_int,
        ch: c_int,
        err: *mut c_char,
        len: c_int,
    ) -> *mut tav;
    pub(crate) fn tav_set_audio_output(t: *mut tav, rate: c_int, channels: c_int, bits: c_int) -> c_int;
    pub(crate) fn tav_next(t: *mut tav, pts_us: *mut i64) -> c_int;
    pub(crate) fn tav_video(t: *mut tav, dst: *mut u8, stride: c_int) -> c_int;
    pub(crate) fn tav_video_ex(t: *mut tav, dst: *mut u8, stride: c_int, pf: *mut RawPlaneFrame) -> c_int;
    pub(crate) fn tav_audio(t: *mut tav, data: *mut *const u8) -> c_int;
    pub(crate) fn tav_seek(t: *mut tav, us: i64) -> c_int;
    pub(crate) fn tav_seek_byte(t: *mut tav, pos: i64) -> c_int;
    pub(crate) fn tav_tags(
        t: *mut tav,
        cb: extern "C" fn(*mut c_void, *const c_char, *const c_char),
        opaque: *mut c_void,
    );
    pub(crate) fn tav_cover(t: *mut tav, data: *mut *const u8) -> c_int;
    pub(crate) fn tav_tracks(t: *mut tav, out: *mut RawTrack, max: c_int) -> c_int;
    pub(crate) fn tav_selected(t: *mut tav, audio: *mut c_int, subtitle: *mut c_int);
    pub(crate) fn tav_select_audio(t: *mut tav, id: c_int) -> c_int;
    pub(crate) fn tav_select_subtitle(t: *mut tav, id: c_int) -> c_int;
    pub(crate) fn tav_add_subtitle_file(
        t: *mut tav,
        path: *const c_char,
        lang: *const c_char,
        title: *const c_char,
        err: *mut c_char,
        len: c_int,
    ) -> c_int;
    pub(crate) fn tav_add_subtitle(
        t: *mut tav,
        url: *const c_char,
        io: *const RawIo,
        format: *const c_char,
        offset_us: i64,
        lang: *const c_char,
        title: *const c_char,
        forced: c_int,
        hearing_impaired: c_int,
        err: *mut c_char,
        len: c_int,
    ) -> c_int;
    pub(crate) fn tav_remove_subtitle(t: *mut tav, id: c_int) -> c_int;
    pub(crate) fn tav_no_timestamps(t: *mut tav) -> c_int;
    pub(crate) fn tav_set_subtitle_font(t: *mut tav, path: *const c_char);
    pub(crate) fn tav_set_subtitle_style(t: *mut tav, scale: f64, rgb: u32, background: c_int);
    pub(crate) fn tav_set_subtitle_hdr_white(t: *mut tav, nits: f64);
    pub(crate) fn tav_set_stream_language(t: *mut tav, id: c_int, lang: *const c_char);
    pub(crate) fn tav_set_duration(t: *mut tav, us: i64);
    pub(crate) fn tav_set_dvd_palette(t: *mut tav, palette: *const u32);
    pub(crate) fn tav_strerror(e: c_int, buf: *mut c_char, len: c_int);
    pub(crate) fn tav_pcm_open(
        dev: *const c_char,
        rate: c_int,
        ch: c_int,
        bits: c_int,
        err: *mut c_char,
        len: c_int,
    ) -> *mut tav;
    pub(crate) fn tav_pcm_write(p: *mut tav, data: *const u8, frames: c_int) -> c_int;
    pub(crate) fn tav_pcm_delay_us(p: *mut tav) -> i64;
    pub(crate) fn tav_pcm_drop(p: *mut tav);
    pub(crate) fn tav_pcm_drain(p: *mut tav);
    pub(crate) fn tav_pcm_close(p: *mut tav);
}

pub(crate) fn cstr(b: &[c_char]) -> String {
    unsafe { CStr::from_ptr(b.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn av_error(e: c_int) -> String {
    let mut buf = [0 as c_char; 128];
    unsafe { tav_strerror(e, buf.as_mut_ptr(), buf.len() as c_int) };
    cstr(&buf)
}

impl RawPlaneFrame {
    pub(crate) fn dst(&self) -> (i32, i32, u32, u32) {
        (
            self.dst[0],
            self.dst[1],
            self.dst[2].max(0) as u32,
            self.dst[3].max(0) as u32,
        )
    }

    pub(crate) fn encoding(&self) -> YcbcrEncoding {
        match self.encoding {
            2 => YcbcrEncoding::Bt2020,
            1 => YcbcrEncoding::Bt709,
            _ => YcbcrEncoding::Bt601,
        }
    }

    pub(crate) fn hdr(&self) -> Option<(Transfer, ToneMapping, u32)> {
        let t = match self.transfer {
            1 => Transfer::Pq,
            2 => Transfer::Hlg,
            _ => return None,
        };
        Some((t, tone_mapping_from(self.tone), self.peak.round() as u32))
    }
}

pub(crate) fn tone_mapping_from(v: c_int) -> ToneMapping {
    match v {
        1 => ToneMapping::Bright,
        2 => ToneMapping::Filmic,
        3 => ToneMapping::Reference,
        _ => ToneMapping::Natural,
    }
}

#[repr(C)]
pub(crate) struct RawIo {
    pub(crate) opaque: *mut c_void,
    pub(crate) read: extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int,
    /// None: it can't.
    pub(crate) seek: Option<extern "C" fn(*mut c_void, i64, c_int) -> i64>,
}

/// TAV_SEEK_SIZE.
pub(crate) const SEEK_SIZE: c_int = 0x10000;

pub(crate) extern "C" fn source_read(opaque: *mut c_void, buf: *mut u8, len: c_int) -> c_int {
    let s = unsafe { &mut *(opaque as *mut Box<dyn Source>) };
    if len <= 0 {
        return 0;
    }
    // The buffer is av_malloc'd, not zeroed: FFmpeg only reads what we say
    // was written, but a Rust slice must be initialized.
    unsafe { std::ptr::write_bytes(buf, 0, len as usize) };
    let out = unsafe { std::slice::from_raw_parts_mut(buf, len as usize) };
    match s.read(out) {
        Ok(n) => n as c_int,
        Err(_) => -1,
    }
}

pub(crate) extern "C" fn source_seek(opaque: *mut c_void, pos: i64, whence: c_int) -> i64 {
    let s = unsafe { &mut *(opaque as *mut Box<dyn Source>) };
    let size = s.size().and_then(|n| i64::try_from(n).ok());
    let to = match whence {
        SEEK_SIZE => return size.unwrap_or(-1),
        libc_seek::SET => Some(pos),
        libc_seek::CUR => i64::try_from(s.position())
            .ok()
            .and_then(|p| p.checked_add(pos)),
        libc_seek::END => size.and_then(|n| n.checked_add(pos)),
        _ => None,
    };
    match to {
        Some(to) if to >= 0 => {
            s.seek(to as u64);
            to
        }
        _ => -1,
    }
}

pub(crate) mod libc_seek {
    pub const SET: i32 = 0;
    pub const CUR: i32 = 1;
    pub const END: i32 = 2;
}
