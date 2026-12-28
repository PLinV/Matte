//! Video composed by the GPU (decision 0044): a frame the display's planes
//! won't take, drawn into the frame the UI is drawn over.
//!
//! Three kinds of frames:
//! - pixels made by the CPU (BGRX, the screen's size): uploaded into a
//!   texture and drawn as they are;
//! - Y'CbCr made by the CPU (XV30, the screen's size: HDR decoded in
//!   software, or copied out of a decoder whose surfaces can't be
//!   imported): uploaded into a 10-bit texture and converted by the
//!   shader below, as the decoder's surfaces are;
//! - surfaces of the GPU's decoder (DMA-BUFs, NV12 or P010): each plane
//!   imported as an EGLImage (R8 and GR88, or R16 and GR1616)
//!   (in Broadcom's SAND layout, the Raspberry Pis' NV12 and P030, as
//!   external textures: the driver untiles them on the GPU), and
//!   converted by a shader: YCbCr to RGB with the frame's matrix and range,
//!   and HDR (PQ, HLG) to SDR with the tone mapping curves of
//!   `src/lib/av/csrc/tonemap.c` (decision 0012), the same maths on every
//!   vendor.
//!
//! It draws with OpenGL ES 3 inside FemtoVG's frame (Slint's
//! `BeforeRendering`), after the clear and before the UI, and leaves the GL
//! state it touched as it found it. On a GPU with OpenGL ES 2 only (the
//! Raspberry Pi 3's VideoCore IV, decision 0053) the same shaders run as
//! GLSL ES 1.00, and only 8-bit pictures are drawn: BGRX, NV12 surfaces,
//! subtitles and the UI plane's final pass; 10-bit ones (P010, XV30, the
//! HDR final pass) are refused, and the CPU makes those.
//!
//! Where the frame FemtoVG drew can't be shown as it is, a final pass makes
//! the one the display shows ([`Compositor::begin_target`]): the UI copied
//! into a texture, then drawn into a buffer of the display's own (GBM,
//! scanned out as it is) over what goes under it, converted into the TV's
//! HDR signal if it is in one. Two uses: the UI plane above video on a
//! plane (ARGB8888, its transparency kept, the subtitles under the UI), and
//! the whole screen while the TV is in HDR (10 bits: ARGB2101010, shown as
//! XRGB; video in the signal as it is, the UI converted as
//! `matte_display::hdr::SdrInHdr` does on the CPU). No pixel goes through
//! the CPU either way.

use crate::ffi::*;
use crate::Gles;
use glow::HasContext;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::rc::Rc;
use std::sync::atomic::AtomicU64;

/// DRM formats of single planes, for importing a plane of a YCbCr surface.
mod draw;
mod shaders;
mod target;

use shaders::{program, yuv_external, Es, CORNERS, Program, RGB, RGB_UNIFORMS, UI, UI_UNIFORMS, YUV, YUV_UNIFORMS};

const R8: u32 = u32::from_le_bytes(*b"R8  ");
const GR88: u32 = u32::from_le_bytes(*b"GR88");
const R16: u32 = u32::from_le_bytes(*b"R16 ");
const GR1616: u32 = u32::from_le_bytes(*b"GR32");
pub const YU12: u32 = u32::from_le_bytes(*b"YU12");
pub const NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const P010: u32 = u32::from_le_bytes(*b"P010");
/// 3-plane 10-bit LSB-aligned 4:2:0 (`AV_PIX_FMT_YUV420P10LE`).
pub const S010: u32 = u32::from_le_bytes(*b"S010");
/// 10 bits packed three to 32 bits: the Raspberry Pis' decoders, in
/// Broadcom's SAND layout only.
pub const P030: u32 = u32::from_le_bytes(*b"P030");

/// GL_OES_EGL_image_external.
const TEXTURE_EXTERNAL: u32 = 0x8D65;

/// Broadcom's SAND layout, whatever its column height (the modifier's
/// parameter): DRM_FORMAT_MOD_BROADCOM_SAND128, vendor 7, layout 4.
fn is_sand128(modifier: u64) -> bool {
    modifier >> 56 == 7 && modifier & 0xff == 4
}

/// A DMA-BUF plane as an EGLImage, bound to a texture of its own.
struct Plane {
    l: Rc<crate::Libs>,
    display: EGLDisplay,
    image: EGLImage,
    texture: glow::Texture,
}

impl Drop for Plane {
    fn drop(&mut self) {
        if let Some(destroy) = self.l.ext.destroy_image {
            unsafe { destroy(self.display, self.image) };
        }
        // The texture goes with the compositor's context (see `Surface`).
    }
}

/// A picture another process's GPU drew (an app's frame), imported once:
/// its texture is drawn by Slint like any image.
pub struct RgbaImage {
    plane: Plane,
    pub size: (u32, u32),
}

impl RgbaImage {
    /// The GL texture (for `slint::BorrowedOpenGLTextureBuilder`).
    pub fn texture(&self) -> std::num::NonZeroU32 {
        self.plane.texture.0
    }
}

/// A decoder surface imported for drawing: its luma and chroma planes
/// (2-plane semi-planar `y` + `uv`, or 3-plane planar `y` + `u` in `uv` + `v`).
pub struct Surface {
    y: Plane,
    uv: Plane,
    v: Option<Plane>,
    size: (u32, u32),
    ten_bit: bool,
    /// 10-bit samples sit in the low 10 bits of 16 (`S010`), not the high 10 (`P010`).
    lsb_ten_bit: bool,
    /// Its textures are external ones (SAND).
    external: bool,
}

/// One plane of a DMA-BUF: its fd, offset and pitch.
#[derive(Clone, Copy)]
pub struct DmabufPlane<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub pitch: u32,
}

/// How a YCbCr picture is drawn: its rectangle in the surface (x, y, w, h,
/// pixels), where it goes on the screen, its matrix (0 BT.601, 1 BT.709, 2
/// BT.2020) and range, and its transfer (0 SDR, 1 PQ, 2 HLG) with the tone
/// mapping curve (as tonemap.h) and the content's peak (nits) for HDR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvDraw {
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    pub encoding: u8,
    pub full_range: bool,
    pub transfer: u8,
    pub tone: u8,
    pub peak_nits: f32,
}

/// What goes under the UI this frame.
pub enum Frame<'a> {
    /// The CPU's picture at the screen's size, BGRX (`stride` bytes a row),
    /// or (`deep`) XRGB2101010, already in the TV's HDR signal. `new`:
    /// other pixels than the last time (they are uploaded). `src` (x, y, w,
    /// h) of it is drawn onto `dst` of the screen.
    Bgrx {
        src: [u32; 4],
        dst: (i32, i32, u32, u32),
        size: (u32, u32),
        stride: usize,
        pixels: &'a [u8],
        new: bool,
        deep: bool,
    },
    Yuv(&'a Surface, YuvDraw),
    /// The CPU's picture at the screen's size in Y'CbCr: XV30 (packed
    /// 10-bit 4:4:4; Cb in the low bits, then Y, then Cr), the bars black
    /// in it, converted as [`Frame::Yuv`] is with `draw`'s matrix, range
    /// and HDR (its `src` in the buffer).
    Packed {
        size: (u32, u32),
        stride: usize,
        pixels: &'a [u8],
        new: bool,
        draw: YuvDraw,
    },
}

/// Subtitles over the picture: premultiplied BGRA rows of the screen's
/// size (`stride` bytes a row), only `rows` (start, end) holding any;
/// `new` if they changed since the last time (they are uploaded).
#[derive(Clone, Copy)]
pub struct Subtitles<'a> {
    pub pixels: &'a [u8],
    pub stride: usize,
    pub rows: (u32, u32),
    pub new: bool,
}

/// A screen-sized texture: its size, and whether it holds 10-bit pixels.
type ScreenTexture = Option<(glow::Texture, (u32, u32), bool)>;

/// A buffer the final pass draws into, for the display to show as it is:
/// the GBM buffer object, how the display takes it, the same memory as a
/// texture to draw into, and whether the display still has it.
struct TargetBo {
    bo: *mut std::ffi::c_void,
    buffer: crate::Buffer,
    plane: Plane,
    fbo: glow::Framebuffer,
    busy: bool,
}

/// The final pass's buffers of one format and size.
struct Target {
    fourcc: u32,
    size: (u32, u32),
    bos: Vec<TargetBo>,
}

/// Each target starts with two buffers (presenting waits for the screen:
/// one shown, one drawn), and takes a third if the display keeps both.
const TARGET_BUFFERS: usize = 3;

/// Keys of the final pass's buffers: apart from the window surface's
/// (pointers, below 2^47), never used twice.
static NEXT_KEY: AtomicU64 = AtomicU64::new(1 << 62);

pub struct Compositor {
    gl: glow::Context,
    l: Rc<crate::Libs>,
    display: EGLDisplay,
    /// The GBM device of the context (its `Gles` outlives this).
    device: *mut std::ffi::c_void,
    rgb: Program,
    yuv: Program,
    /// [`Self::yuv`] from external textures, where the driver has them.
    yuv_external: Option<Program>,
    ui: Program,
    /// The CPU's frames, subtitles, the UI for the final pass: textures of
    /// the screen's size. Two for the frames, in turn: uploading into the
    /// one the GPU still draws the frame before from would wait for it.
    frames: [ScreenTexture; 2],
    /// The one of `frames` drawn last.
    frame: usize,
    subs: ScreenTexture,
    ui_frame: ScreenTexture,
    /// Textures of surfaces let go of: deleted when the context is current.
    dead: Vec<glow::Texture>,
    targets: Vec<Target>,
    /// Buffers of the final pass let go of while the display still showed
    /// them: destroyed once it no longer does.
    retired: Vec<TargetBo>,
    /// Retired buffers the display no longer shows, for [`Self::take_gone`].
    gone: Vec<TargetBo>,
    /// The final pass under way: the target and buffer drawn into, and the
    /// framebuffer bound before.
    bound: Option<(usize, usize, Option<glow::Framebuffer>)>,
    /// Into a window's frame (1) or a buffer's (-1, rows top-down).
    y_dir: f32,
    /// OpenGL ES 3, or 2 only.
    es: Es,
    /// Uploads can skip into a row (UNPACK_ROW_LENGTH: ES 3, or ES 2 with
    /// GL_EXT_unpack_subimage); else a picture narrower than its rows goes
    /// up a row at a time.
    row_length: bool,
}

impl Compositor {
    /// The programs, in `g`'s context (current). Fails without OpenGL ES 2
    /// or 3, or without EGL's DMA-BUF import (then video is composed by the
    /// CPU). With ES 2, 8-bit pictures only ([`Self::ten_bit`]).
    pub fn new(g: &Gles) -> Result<Self, String> {
        if !g.egl_extensions.contains("EGL_EXT_image_dma_buf_import") {
            return Err("EGL can't import DMA-BUFs".into());
        }
        let l = g.l.clone();
        if l.ext.create_image.is_none() || l.ext.image_target_texture_2d.is_none() {
            return Err("no EGLImage functions".into());
        }
        let gl = unsafe { glow::Context::from_loader_function_cstr(|n| g.get_proc_address(n)) };
        let v = gl.version();
        if !v.is_embedded || v.major < 2 {
            return Err(format!(
                "OpenGL ES 2 or 3 needed, this is {}.{}",
                v.major, v.minor
            ));
        }
        let es = if v.major >= 3 {
            Es::Three
        } else {
            unsafe {
                // The last attribute: FemtoVG's are the first ones.
                let max = gl.get_parameter_i32(glow::MAX_VERTEX_ATTRIBS);
                let corners = gl.create_buffer()?;
                let saved = gl.get_parameter_buffer(glow::ARRAY_BUFFER_BINDING);
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners));
                let bytes: Vec<u8> = CORNERS.iter().flat_map(|c| c.to_ne_bytes()).collect();
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
                gl.bind_buffer(glow::ARRAY_BUFFER, saved);
                Es::Two {
                    corners,
                    corner: max.max(1) as u32 - 1,
                }
            }
        };
        let row_length =
            es == Es::Three || gl.supported_extensions().contains("GL_EXT_unpack_subimage");
        let programs = unsafe {
            (|| {
                Ok::<_, String>((
                    program(&gl, es, RGB, RGB_UNIFORMS)?,
                    program(&gl, es, YUV, YUV_UNIFORMS)?,
                    program(&gl, es, UI, UI_UNIFORMS)?,
                ))
            })()
        };
        let (rgb, yuv, ui) = match programs {
            Ok(p) => p,
            Err(e) => {
                if let Es::Two { corners, .. } = es {
                    unsafe { gl.delete_buffer(corners) };
                }
                return Err(e);
            }
        };
        let external = es == Es::Three
            && gl
                .supported_extensions()
                .contains("GL_OES_EGL_image_external_essl3");
        let yuv_external = external
            .then(|| unsafe { program(&gl, es, &yuv_external(), YUV_UNIFORMS) })
            .and_then(|p| {
                p.inspect_err(|e| log::warn!("external textures can't be drawn: {e}"))
                    .ok()
            });
        Ok(Self {
            gl,
            l,
            display: g.display,
            device: g.device,
            rgb,
            yuv,
            yuv_external,
            ui,
            frames: [None, None],
            frame: 0,
            subs: None,
            ui_frame: None,
            dead: Vec::new(),
            targets: Vec::new(),
            retired: Vec::new(),
            gone: Vec::new(),
            bound: None,
            y_dir: 1.0,
            es,
            row_length,
        })
    }

    /// It draws 10-bit pictures: P010 surfaces, the CPU's XV30, HDR
    /// tone-mapped for an SDR screen, the final pass into an HDR signal.
    /// Not with OpenGL ES 2 (decision 0053): the CPU makes those.
    pub fn ten_bit(&self) -> bool {
        self.es == Es::Three
    }

    /// Import a decoder surface (`NV12`, `P010`, `YU12`, `S010`; or `NV12`
    /// and `P030` in Broadcom's SAND layout), for [`Frame::Yuv`]. The
    /// context must be current.
    pub fn import(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifier: u64,
        planes: &[DmabufPlane<'_>],
    ) -> Result<Surface, String> {
        let external = is_sand128(modifier);
        if external && self.yuv_external.is_none() {
            return Err("can't draw Broadcom's SAND layout without external textures".into());
        }
        let (luma, chroma, third, ten_bit, lsb_ten_bit) = match fourcc {
            NV12 => (R8, GR88, None, false, false),
            YU12 if !external => (R8, R8, Some(R8), false, false),
            // Mesa's v3d untiles the 10 bits of each plane to the top of
            // 16, as in P010.
            P030 if external => (R16, GR1616, None, true, false),
            P010 | S010 if !self.ten_bit() => {
                return Err(format!(
                    "can't draw {} with OpenGL ES 2",
                    String::from_utf8_lossy(&fourcc.to_le_bytes())
                ));
            }
            P010 => (R16, GR1616, None, true, false),
            S010 if !external => (R16, R16, Some(R16), true, true),
            f => {
                return Err(format!(
                    "can't draw {}",
                    String::from_utf8_lossy(&f.to_le_bytes())
                ))
            }
        };
        let need = if third.is_some() { 3 } else { 2 };
        if planes.len() < need {
            return Err(format!(
                "{} needs {need} planes, got {}",
                String::from_utf8_lossy(&fourcc.to_le_bytes()),
                planes.len()
            ));
        }
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        let target = if external {
            TEXTURE_EXTERNAL
        } else {
            glow::TEXTURE_2D
        };
        let y = self.plane(size, luma, modifier, &[planes[0]], target)?;
        let uv = match self.plane(half, chroma, modifier, &[planes[1]], target) {
            Ok(p) => p,
            Err(e) => {
                self.dead.push(y.texture);
                return Err(e);
            }
        };
        let v = match third {
            Some(fmt) => match self.plane(half, fmt, modifier, &[planes[2]], target) {
                Ok(p) => Some(p),
                Err(e) => {
                    self.dead.push(y.texture);
                    self.dead.push(uv.texture);
                    return Err(e);
                }
            },
            None => None,
        };
        Ok(Surface {
            y,
            uv,
            v,
            size,
            ten_bit,
            lsb_ten_bit,
            external,
        })
    }

    /// Import an RGB picture (ARGB8888 and the like; a compressed layout
    /// may have more than one plane), for drawing as a texture.
    pub fn import_rgba(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifier: u64,
        planes: &[DmabufPlane<'_>],
    ) -> Result<RgbaImage, String> {
        if planes.is_empty() || planes.len() > 4 {
            return Err(format!("{} planes", planes.len()));
        }
        Ok(RgbaImage {
            plane: self.plane(size, fourcc, modifier, planes, glow::TEXTURE_2D)?,
            size,
        })
    }

    /// Let go of an imported picture (its texture goes the next time the
    /// context is current).
    pub fn release_rgba(&mut self, i: RgbaImage) {
        self.dead.push(i.plane.texture);
    }

    /// An EGLImage of `planes`, in a texture of kind `target` (2D, or
    /// external for what the GPU only samples through the driver).
    fn plane(
        &mut self,
        (w, h): (u32, u32),
        fourcc: u32,
        modifier: u64,
        planes: &[DmabufPlane<'_>],
        target: u32,
    ) -> Result<Plane, String> {
        let mut a = vec![
            EGL_WIDTH,
            w as i32,
            EGL_HEIGHT,
            h as i32,
            EGL_LINUX_DRM_FOURCC_EXT,
            fourcc as i32,
        ];
        for (p, keys) in planes.iter().zip(EGL_DMA_BUF_PLANES) {
            a.extend_from_slice(&[
                keys[0],
                p.fd.as_raw_fd(),
                keys[1],
                p.offset as i32,
                keys[2],
                p.pitch as i32,
            ]);
            if modifier != crate::MOD_INVALID {
                a.extend_from_slice(&[
                    keys[3],
                    modifier as u32 as i32,
                    keys[4],
                    (modifier >> 32) as u32 as i32,
                ]);
            }
        }
        a.push(EGL_NONE);
        let create = self.l.ext.create_image.unwrap();
        let image = unsafe {
            create(
                self.display,
                std::ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                std::ptr::null_mut(),
                a.as_ptr(),
            )
        };
        if image.is_null() {
            return Err(self.l.error("eglCreateImage(DMA-BUF plane)"));
        }
        let gl = &self.gl;
        unsafe {
            let saved = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let texture = gl.create_texture()?;
            gl.bind_texture(target, Some(texture));
            (self.l.ext.image_target_texture_2d.unwrap())(target, image);
            let err = gl.get_error();
            for (k, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(target, k, v as i32);
            }
            if target == glow::TEXTURE_2D {
                gl.bind_texture(target, saved);
            } else {
                gl.bind_texture(target, None);
            }
            let plane = Plane {
                l: self.l.clone(),
                display: self.display,
                image,
                texture,
            };
            if err != glow::NO_ERROR {
                gl.delete_texture(texture);
                return Err(format!(
                    "the GPU can't sample {} (GL error {err:#x})",
                    String::from_utf8_lossy(&fourcc.to_le_bytes())
                ));
            }
            Ok(plane)
        }
    }

    /// Let go of a surface (its textures go the next time the context is
    /// current: now if it is).
    pub fn release(&mut self, s: Surface) {
        self.dead.push(s.y.texture);
        self.dead.push(s.uv.texture);
        if let Some(v) = s.v {
            self.dead.push(v.texture);
        }
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.drop_targets(|_| true);
        for b in std::mem::take(&mut self.retired)
            .into_iter()
            .chain(std::mem::take(&mut self.gone))
        {
            self.destroy_bo(b);
        }
        unsafe {
            let gl = &self.gl;
            for t in self.dead.drain(..) {
                gl.delete_texture(t);
            }
            for (t, _, _) in [
                self.frames[0].take(),
                self.frames[1].take(),
                self.subs.take(),
                self.ui_frame.take(),
            ]
                .into_iter()
                .flatten()
            {
                gl.delete_texture(t);
            }
            gl.delete_program(self.rgb.program);
            gl.delete_program(self.yuv.program);
            if let Some(p) = &self.yuv_external {
                gl.delete_program(p.program);
            }
            gl.delete_program(self.ui.program);
            if let Es::Two { corners, .. } = self.es {
                gl.delete_buffer(corners);
            }
        }
    }
}
