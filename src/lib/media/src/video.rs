//! Decoded video frames, shared between the player (writes them) and the
//! shell (shows them).
//!
//! The player decodes and scales frames to the screen's size into slots of
//! shared memory (a memfd, which the shell opens through
//! `/proc/<player>/fd/<n>`: no filesystem size limit, freed when both let
//! go), each with its presentation time. The shell owns the display: at every refresh it asks [`Ring::pick`]
//! which frame is due by the media clock, also kept here, and shows it
//! under the UI. So the player decides *what* the frames are, the shell
//! *when* each is on screen, both against one clock.
//!
//! Slot hand-off is lock free: a slot is FREE (the player may fill it),
//! WRITING (the player is), READY (waiting for its time) or SHOWN (on
//! screen; the shell frees it when the next one replaces it). A seek bumps
//! the generation: frames of an older one are never shown.
//!
//! A ring holds one of two kinds of frames ([`Kind`]): pixels at the
//! screen's size, or, for a display plane, references to the decoder's
//! own GPU surfaces (DMA-BUFs listed in the ring's surface table, opened by
//! the shell with `pidfd_getfd`) and where each picture goes on the screen.
//! Nothing is copied then; a plane frame stays SHOWN until the screen has
//! flipped past it ([`Ring::release_shown_except`]), as the GPU reads it
//! until then. Its subtitles, which can't be drawn into it, are a layer of
//! their own: one of the ring's subtitle buffers (screen-sized, premultiplied
//! ARGB8888), named by the frame with the rows they cover. A buffer is only
//! drawn into while no frame names it.
//!
//! A pixel frame may instead be left in Y'CbCr for the shell's GPU to
//! convert and tone-map ([`YuvPixels`], decision 0044): HDR for an SDR
//! screen decoded in software, or copied out of a decoder the GPU can't
//! import from. Its subtitles are a layer then, as a plane frame's.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

mod player;
mod shell;
#[cfg(test)]
mod tests;

const MAGIC: u32 = 0x7476_6636; // "tvf6"
pub const MAX_SLOTS: usize = 16;
/// Surfaces a plane ring can list (the decoder's pool).
pub const MAX_SURFACES: usize = 64;

/// What a ring's slots hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The picture at the screen's size, BGRX (XRGB2101010 in HDR), or
    /// XV30 Y'CbCr for the shell's GPU ([`Ring::yuv_pixels`]).
    Pixels,
    /// A GPU surface for a display plane, and where it goes.
    Planes,
}

/// A decoder surface shared as DMA-BUFs: the fd in the player of the
/// buffer each plane is in (planes of one buffer share it; -1 past
/// `planes`), size, DRM format and modifier, and its planes' offsets and
/// pitches.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Surface {
    pub fds: [i32; 4],
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub offsets: [u32; 4],
    pub pitches: [u32; 4],
}

/// The YCbCr matrix of a plane frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Bt601,
    Bt709,
    Bt2020,
}

/// A frame on a display plane: the picture (x, y, w, h) in surface
/// `surface` of the table, onto `dst` (x, y, w, h) of the screen, and its
/// subtitles: subtitle buffer `buffer`, on rows `rows` (start, end).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneFrame {
    pub surface: u32,
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    pub encoding: Encoding,
    pub full_range: bool,
    pub subtitles: Option<SubtitleLayer>,
    /// HDR the shell tone-maps for an SDR screen (decision 0044): transfer
    /// (1 PQ, 2 HLG), curve (0 Natural, 1 Bright, 2 Filmic, 3 Reference)
    /// and the content's peak in nits. None: shown as it is.
    pub hdr: Option<(u8, u8, u32)>,
}

/// A pixel frame left in Y'CbCr for the shell's GPU: XV30 (packed 10-bit
/// 4:4:4; Cb in the low bits, then Y, then Cr) at the screen's size, the
/// picture at `dst` (x, y, w, h), the bars black; its matrix and range, the
/// HDR to tone-map (transfer, curve, peak as [`PlaneFrame::hdr`]) and its
/// subtitles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YuvPixels {
    pub dst: (i32, i32, u32, u32),
    pub encoding: Encoding,
    pub full_range: bool,
    pub subtitles: Option<SubtitleLayer>,
    pub hdr: (u8, u8, u32),
}

/// Subtitles shown with a plane frame: which subtitle buffer, which rows,
/// and which drawing of the ring's ([`Ring::subtitles_drawn`]). Buffers are
/// used again, often on the same rows (picture subtitles of one size): only
/// `drawing` tells the next subtitles from the ones before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleLayer {
    pub buffer: u32,
    pub rows: (u32, u32),
    pub drawing: u32,
}

const FREE: u32 = 0;
const WRITING: u32 = 1;
const READY: u32 = 2;
const SHOWN: u32 = 3;

#[repr(C)]
struct Slot {
    state: AtomicU32,
    _pad: u32,
    pts_ns: AtomicI64,
    generation: AtomicU64,
    _pad2: u64,
    // Plane rings: the frame (written while WRITING, read once READY).
    // Pixel rings: `dst`, where the picture is.
    surface: u32,
    src: [u32; 4],
    dst: [i32; 4],
    encoding: u32,
    full_range: u32,
    /// Subtitle buffer + 1 (0: none), the rows it covers and its drawing.
    sub: u32,
    sub_rows: [u32; 2],
    sub_drawing: u32,
    /// HDR for the shell to tone-map: transfer (0 none), curve, peak.
    hdr: [u32; 3],
    /// Pixel rings: 1 if the slot's pixels are Y'CbCr ([`YuvPixels`]).
    yuv: u32,
}

#[repr(C)]
struct Header {
    magic: u32,
    /// 0 pixels, 1 planes.
    kind: u32,
    width: u32,
    height: u32,
    stride: u32,
    slots: u32,
    data_offset: u64,
    frame_size: u64,
    /// Seqlock over the clock fields: odd while being written.
    clock_seq: AtomicU64,
    media_ns: AtomicI64,
    mono_ns: AtomicI64,
    /// 1 playing, 0 paused.
    rate: AtomicI64,
    generation: AtomicU64,
    slot: [Slot; MAX_SLOTS],
    /// Plane rings: the surface table. `table_gen` changes when the
    /// decoder's surfaces do; entries below `table_len` are valid.
    table_gen: AtomicU64,
    table_len: AtomicU32,
    _pad3: u32,
    table: [Surface; MAX_SURFACES],
    /// Subtitle buffers (after the frames).
    subs: u32,
    /// Subtitles drawn into them so far (the player counts).
    sub_drawings: AtomicU32,
    sub_size: u64,
}

/// CLOCK_MONOTONIC in nanoseconds: the time base both processes share.
pub fn mono_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

/// The media clock: media time `media_ns` at monotonic time `mono_ns`,
/// advancing at `rate` (1 playing, 0 paused).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockPoint {
    pub media_ns: i64,
    pub mono_ns: i64,
    pub rate: i64,
}

impl ClockPoint {
    pub fn at(&self, mono: i64) -> i64 {
        self.media_ns + (mono - self.mono_ns) * self.rate
    }
}

/// What the shell should do at this refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Show slot `slot` (a new frame); `dropped` frames were never shown
    /// because they came too late.
    Show { slot: usize, dropped: u32 },
    /// Keep what is on screen.
    Keep,
}

pub struct Ring {
    _file: File,
    path: PathBuf,
    ptr: *mut u8,
    len: usize,
}

// The mapping is shared memory accessed through atomics.
unsafe impl Send for Ring {}
unsafe impl Sync for Ring {}

impl Ring {
    fn header(&self) -> &Header {
        unsafe { &*(self.ptr as *const Header) }
    }

    fn map(file: &File, len: usize) -> io::Result<*mut u8> {
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(p as *mut u8)
    }

    /// The player: a new ring of `slots` frames of width x height (BGRX).
    /// Others open it at [`Ring::path`].
    pub fn create(width: u32, height: u32, slots: usize) -> io::Result<Self> {
        Self::create_kind(Kind::Pixels, width, height, slots)
    }

    /// The player: a new ring of `slots` plane frames for a width x height
    /// screen (no pixels in it).
    pub fn create_planes(width: u32, height: u32, slots: usize) -> io::Result<Self> {
        Self::create_kind(Kind::Planes, width, height, slots)
    }

    fn create_kind(kind: Kind, width: u32, height: u32, slots: usize) -> io::Result<Self> {
        let slots = slots.clamp(2, MAX_SLOTS);
        let stride = width as usize * 4;
        let frame_size = if kind == Kind::Pixels {
            stride * height as usize
        } else {
            0
        };
        // One subtitle buffer more than frames can name: one is always free.
        // Pages are only used where something is drawn (in a pixel ring,
        // only for Y'CbCr frames).
        let (subs, sub_size) = (slots + 1, (stride * height as usize).next_multiple_of(4096));
        let data_offset = std::mem::size_of::<Header>().next_multiple_of(4096);
        let len = data_offset + frame_size * slots + sub_size * subs;
        let fd = unsafe { libc::memfd_create(c"matte-video".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        file.set_len(len as u64)?;
        let ptr = Self::map(&file, len)?;
        unsafe {
            let h = &mut *(ptr as *mut Header);
            h.width = width;
            h.height = height;
            h.stride = stride as u32;
            h.slots = slots as u32;
            h.data_offset = data_offset as u64;
            h.frame_size = frame_size as u64;
            h.kind = (kind == Kind::Planes) as u32;
            h.subs = subs as u32;
            h.sub_size = sub_size as u64;
            std::sync::atomic::fence(Ordering::Release);
            h.magic = MAGIC;
        }
        let path = PathBuf::from(format!("/proc/{}/fd/{fd}", std::process::id()));
        Ok(Self {
            _file: file,
            path,
            ptr,
            len,
        })
    }

    /// Where the other side opens this ring.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The shell: map the player's ring.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let len = file.metadata()?.len() as usize;
        if len < std::mem::size_of::<Header>() {
            return Err(io::Error::other("video ring too small"));
        }
        let ptr = Self::map(&file, len)?;
        let r = Self {
            _file: file,
            path: path.into(),
            ptr,
            len,
        };
        let h = r.header();
        let data = h.frame_size as usize * h.slots as usize + h.sub_size as usize * h.subs as usize;
        if h.magic != MAGIC || h.data_offset as usize + data > len {
            return Err(io::Error::other("not a video ring"));
        }
        Ok(r)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.header().width, self.header().height)
    }

    pub fn stride(&self) -> usize {
        self.header().stride as usize
    }

    pub fn slots(&self) -> usize {
        self.header().slots as usize
    }

    pub fn kind(&self) -> Kind {
        if self.header().kind == 1 {
            Kind::Planes
        } else {
            Kind::Pixels
        }
    }

    /// The player's process (it owns the surfaces' fds), from the path.
    pub fn owner_pid(&self) -> Option<i32> {
        self.path
            .to_str()?
            .strip_prefix("/proc/")?
            .split('/')
            .next()?
            .parse()
            .ok()
    }

    /// Where subtitle buffer `i` starts.
    fn subtitle_offset(&self, i: usize) -> usize {
        let h = self.header();
        assert!(i < h.subs as usize);
        h.data_offset as usize + h.frame_size as usize * h.slots as usize + i * h.sub_size as usize
    }

    /// Subtitle buffer `i`, screen-sized ARGB8888.
    pub fn subtitle_buffer(&self, i: usize) -> &[u8] {
        let h = self.header();
        let off = self.subtitle_offset(i);
        unsafe { std::slice::from_raw_parts(self.ptr.add(off), h.sub_size as usize) }
    }

    /// Subtitle buffer `i`, for the player while no frame names it.
    #[allow(clippy::mut_from_ref)]
    pub fn subtitle_buffer_mut(&self, i: usize) -> &mut [u8] {
        let h = self.header();
        let off = self.subtitle_offset(i);
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(off), h.sub_size as usize) }
    }

    /// A subtitle buffer no frame names (waiting or shown), other than
    /// `not` (the one about to be named again).
    pub fn free_subtitle_buffer(&self, not: Option<u32>) -> Option<u32> {
        let n = self.header().subs;
        let named: Vec<u32> = (0..self.slots())
            .filter(|&i| self.slot(i).state.load(Ordering::Acquire) != FREE)
            .filter_map(|i| self.slot(i).sub.checked_sub(1))
            .collect();
        (0..n).find(|b| Some(*b) != not && !named.contains(b))
    }

    /// The player: subtitle buffer `buffer` was drawn into again, on `rows`.
    /// The layer frames name it by.
    pub fn subtitles_drawn(&self, buffer: u32, rows: (u32, u32)) -> SubtitleLayer {
        SubtitleLayer {
            buffer,
            rows,
            drawing: self.header().sub_drawings.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Slot `i`'s plane frame (plane rings, while the slot is the shell's).
    pub fn plane_frame(&self, i: usize) -> PlaneFrame {
        let s = self.slot(i);
        PlaneFrame {
            surface: s.surface,
            src: s.src,
            dst: (
                s.dst[0],
                s.dst[1],
                s.dst[2].max(0) as u32,
                s.dst[3].max(0) as u32,
            ),
            encoding: match s.encoding {
                2 => Encoding::Bt2020,
                1 => Encoding::Bt709,
                _ => Encoding::Bt601,
            },
            full_range: s.full_range != 0,
            subtitles: s.sub.checked_sub(1).map(|buffer| SubtitleLayer {
                buffer,
                rows: (s.sub_rows[0], s.sub_rows[1]),
                drawing: s.sub_drawing,
            }),
            hdr: (s.hdr[0] != 0).then_some((s.hdr[0] as u8, s.hdr[1] as u8, s.hdr[2])),
        }
    }

    /// Where the picture is on the screen (x, y, w, h) in slot `i`, fitted
    /// to it: in a pixel ring, black bars are around it (while the slot is
    /// the shell's).
    pub fn picture(&self, i: usize) -> (i32, i32, u32, u32) {
        self.plane_frame(i).dst
    }

    /// Slot `i`'s pixels as Y'CbCr for the GPU, if they are (pixel rings,
    /// while the slot is the shell's); None: BGRX (XRGB2101010 in HDR).
    pub fn yuv_pixels(&self, i: usize) -> Option<YuvPixels> {
        let s = self.slot(i);
        if s.yuv == 0 {
            return None;
        }
        let f = self.plane_frame(i);
        Some(YuvPixels {
            dst: f.dst,
            encoding: f.encoding,
            full_range: f.full_range,
            subtitles: f.subtitles,
            hdr: f.hdr.unwrap_or((s.hdr[0] as u8, s.hdr[1] as u8, s.hdr[2])),
        })
    }

    /// The surface table: its generation and entries.
    pub fn surfaces(&self) -> (u64, Vec<Surface>) {
        let h = self.header();
        loop {
            let g1 = h.table_gen.load(Ordering::Acquire);
            let n = (h.table_len.load(Ordering::Acquire) as usize).min(MAX_SURFACES);
            let list = h.table[..n].to_vec();
            std::sync::atomic::fence(Ordering::Acquire);
            if h.table_gen.load(Ordering::Relaxed) == g1 {
                return (g1, list);
            }
        }
    }

    fn slot(&self, i: usize) -> &Slot {
        &self.header().slot[i]
    }

    /// Slot `i`'s presentation time.
    pub fn pts_ns(&self, i: usize) -> i64 {
        self.slot(i).pts_ns.load(Ordering::Relaxed)
    }

    /// Slot `i`'s pixels.
    pub fn frame(&self, i: usize) -> &[u8] {
        let h = self.header();
        let off = h.data_offset as usize + i * h.frame_size as usize;
        unsafe { std::slice::from_raw_parts(self.ptr.add(off), h.frame_size as usize) }
    }

    /// Slot `i`'s pixels, for the player while it holds the slot (WRITING).
    #[allow(clippy::mut_from_ref)]
    pub fn frame_mut(&self, i: usize) -> &mut [u8] {
        let h = self.header();
        let off = h.data_offset as usize + i * h.frame_size as usize;
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(off), h.frame_size as usize) }
    }

    pub fn generation(&self) -> u64 {
        self.header().generation.load(Ordering::Acquire)
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}
