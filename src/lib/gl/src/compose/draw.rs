//! Drawing a frame and subtitles into the frame FemtoVG draws, the GL
//! state put back as it was found.

use super::TEXTURE_EXTERNAL;
use super::shaders::{code_range, ycbcr_matrix, Es, Program};
use super::{Compositor, Frame, ScreenTexture, Subtitles, Surface, YuvDraw};
use glow::HasContext;

/// GL state the compositor changes, to put back.
pub(super) struct Saved {
    program: Option<glow::Program>,
    active: i32,
    tex: [Option<glow::Texture>; 3],
    blend: bool,
    blend_func: [i32; 4],
    scissor: bool,
    stencil: bool,
    viewport: [i32; 4],
}

/// `src` (x, y, w, h) of a texture of `size`, in texture coordinates.
fn part(src: [u32; 4], size: (u32, u32)) -> [f32; 4] {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let [x, y, sw, sh] = src.map(|v| v as f32);
    [x / w, y / h, sw / w, sh / h]
}

impl Compositor {
    pub(super) unsafe fn save(&self) -> Saved {
        let gl = &self.gl;
        let active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
        let mut tex = [None; 3];
        for (i, t) in tex.iter_mut().enumerate() {
            gl.active_texture(glow::TEXTURE0 + i as u32);
            *t = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        }
        let mut viewport = [0; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        Saved {
            program: gl.get_parameter_program(glow::CURRENT_PROGRAM),
            active,
            tex,
            blend: gl.is_enabled(glow::BLEND),
            blend_func: [
                gl.get_parameter_i32(glow::BLEND_SRC_RGB),
                gl.get_parameter_i32(glow::BLEND_DST_RGB),
                gl.get_parameter_i32(glow::BLEND_SRC_ALPHA),
                gl.get_parameter_i32(glow::BLEND_DST_ALPHA),
            ],
            scissor: gl.is_enabled(glow::SCISSOR_TEST),
            stencil: gl.is_enabled(glow::STENCIL_TEST),
            viewport,
        }
    }

    pub(super) unsafe fn restore(&self, s: Saved) {
        let gl = &self.gl;
        for (i, t) in s.tex.iter().enumerate() {
            gl.active_texture(glow::TEXTURE0 + i as u32);
            gl.bind_texture(glow::TEXTURE_2D, *t);
        }
        gl.active_texture(s.active as u32);
        gl.use_program(s.program);
        let set = |cap, on: bool| if on { gl.enable(cap) } else { gl.disable(cap) };
        set(glow::BLEND, s.blend);
        set(glow::SCISSOR_TEST, s.scissor);
        set(glow::STENCIL_TEST, s.stencil);
        let f = s.blend_func.map(|v| v as u32);
        gl.blend_func_separate(f[0], f[1], f[2], f[3]);
        gl.viewport(s.viewport[0], s.viewport[1], s.viewport[2], s.viewport[3]);
    }

    /// A screen-sized RGBA texture in `slot`, made (again) for `size`:
    /// 8 bits a colour, or 10 (`deep`, not with ES 2).
    pub(super) unsafe fn screen_texture(
        gl: &glow::Context,
        es: Es,
        slot: &mut ScreenTexture,
        size: (u32, u32),
        deep: bool,
    ) -> Result<glow::Texture, String> {
        if deep && es != Es::Three {
            return Err("10-bit textures need OpenGL ES 3".into());
        }
        if let Some((t, s, d)) = slot {
            if *s == size && *d == deep {
                return Ok(*t);
            }
            gl.delete_texture(*t);
            *slot = None;
        }
        let t = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        let (internal, kind) = if deep {
            (glow::RGB10_A2, glow::UNSIGNED_INT_2_10_10_10_REV)
        } else if es == Es::Three {
            (glow::RGBA8, glow::UNSIGNED_BYTE)
        } else {
            // ES 2 has no sized formats.
            (glow::RGBA, glow::UNSIGNED_BYTE)
        };
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal as i32,
            size.0 as i32,
            size.1 as i32,
            0,
            glow::RGBA,
            kind,
            glow::PixelUnpackData::Slice(None),
        );
        for (k, v) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
        }
        *slot = Some((t, size, deep));
        Ok(t)
    }

    /// Rows `rows` of `pixels` (`stride` bytes a row, 4 bytes a pixel:
    /// 8-bit colours, or 10-bit if `deep`) into the bound texture.
    /// `row_length`: in one go, skipping what is past `width` in each row;
    /// else a row at a time if there is any (ES 2 without
    /// GL_EXT_unpack_subimage).
    unsafe fn upload(
        gl: &glow::Context,
        row_length: bool,
        width: u32,
        pixels: &[u8],
        stride: usize,
        rows: (u32, u32),
        deep: bool,
    ) {
        let kind = if deep {
            glow::UNSIGNED_INT_2_10_10_10_REV
        } else {
            glow::UNSIGNED_BYTE
        };
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        let tight = stride == width as usize * 4;
        if row_length || tight {
            if !tight {
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, (stride / 4) as i32);
            }
            let from = rows.0 as usize * stride;
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                rows.0 as i32,
                width as i32,
                (rows.1 - rows.0) as i32,
                glow::RGBA,
                kind,
                glow::PixelUnpackData::Slice(Some(&pixels[from..])),
            );
            if !tight {
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            }
            return;
        }
        for y in rows.0..rows.1 {
            let from = y as usize * stride;
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                y as i32,
                width as i32,
                1,
                glow::RGBA,
                kind,
                glow::PixelUnpackData::Slice(Some(&pixels[from..from + width as usize * 4])),
            );
        }
    }

    /// The YUV program's conversion: code range, matrix, transfer, curve,
    /// peak, primaries.
    unsafe fn yuv_uniforms(gl: &glow::Context, p: &Program, d: &YuvDraw, bits: u32) {
        let (off, span) = code_range(bits, d.full_range);
        gl.uniform_3_f32(p.loc[6].as_ref(), off[0], off[1], off[2]);
        gl.uniform_3_f32(p.loc[7].as_ref(), span[0], span[1], span[2]);
        gl.uniform_matrix_3_f32_slice(p.loc[8].as_ref(), false, &ycbcr_matrix(d.encoding));
        gl.uniform_1_i32(p.loc[9].as_ref(), d.transfer as i32);
        gl.uniform_1_i32(p.loc[10].as_ref(), d.tone as i32);
        let peak = if d.transfer == 2 {
            1000.0
        } else {
            d.peak_nits.clamp(203.0, 10000.0)
        };
        gl.uniform_1_f32(p.loc[11].as_ref(), peak);
        gl.uniform_1_i32(p.loc[12].as_ref(), (d.encoding == 2) as i32);
    }

    /// Draw `frame` (if any) onto a `screen`-sized target (what was there
    /// stays where it doesn't cover), then `subtitles` over it.
    pub fn draw(
        &mut self,
        screen: (u32, u32),
        frame: Option<&Frame<'_>>,
        subtitles: Option<Subtitles<'_>>,
    ) -> Result<(), String> {
        unsafe {
            let saved = self.save();
            let r = self.draw_inner(screen, frame, subtitles);
            self.restore(saved);
            r
        }
    }

    unsafe fn draw_inner(
        &mut self,
        screen: (u32, u32),
        frame: Option<&Frame<'_>>,
        subtitles: Option<Subtitles<'_>>,
    ) -> Result<(), String> {
        let gl = &self.gl;
        let (es, row_length) = (self.es, self.row_length);
        for t in self.dead.drain(..) {
            gl.delete_texture(t);
        }
        gl.viewport(0, 0, screen.0 as i32, screen.1 as i32);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::STENCIL_TEST);
        gl.disable(glow::BLEND);
        match frame {
            None => {}
            Some(Frame::Bgrx {
                src,
                dst,
                size,
                stride,
                pixels,
                new,
                deep,
            }) => {
                gl.active_texture(glow::TEXTURE0);
                self.frame ^= *new as usize;
                let slot = &mut self.frames[self.frame];
                let created = slot.is_none_or(|(_, s, d)| s != *size || d != *deep);
                let t = Self::screen_texture(gl, es, slot, *size, *deep)?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                if *new || created {
                    Self::upload(gl, row_length, size.0, pixels, *stride, (0, size.1), *deep);
                }
                let p = &self.rgb;
                gl.use_program(Some(p.program));
                gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
                gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
                let (x, y, w, h) = *dst;
                gl.uniform_4_f32(p.loc[1].as_ref(), x as f32, y as f32, w as f32, h as f32);
                let [x, y, w, h] = part(*src, *size);
                gl.uniform_4_f32(p.loc[2].as_ref(), x, y, w, h);
                gl.uniform_1_i32(p.loc[3].as_ref(), 0);
                gl.uniform_1_f32(p.loc[4].as_ref(), 1.0);
                es.quad(gl);
            }
            Some(Frame::Packed {
                size,
                stride,
                pixels,
                new,
                draw,
            }) => {
                gl.active_texture(glow::TEXTURE0);
                self.frame ^= *new as usize;
                let slot = &mut self.frames[self.frame];
                let created = slot.is_none_or(|(_, s, d)| s != *size || !d);
                let t = Self::screen_texture(gl, es, slot, *size, true)?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                if *new || created {
                    Self::upload(gl, row_length, size.0, pixels, *stride, (0, size.1), true);
                }
                let p = &self.yuv;
                gl.use_program(Some(p.program));
                gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
                gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
                let (x, y, w, h) = draw.dst;
                gl.uniform_4_f32(p.loc[1].as_ref(), x as f32, y as f32, w as f32, h as f32);
                let [x, y, w, h] = part(draw.src, *size);
                gl.uniform_4_f32(p.loc[2].as_ref(), x, y, w, h);
                gl.uniform_1_i32(p.loc[3].as_ref(), 0);
                gl.uniform_1_i32(p.loc[4].as_ref(), 0);
                gl.uniform_1_i32(p.loc[15].as_ref(), 0);
                gl.uniform_1_f32(p.loc[5].as_ref(), 1023.0);
                Self::yuv_uniforms(gl, p, draw, 10);
                gl.uniform_1_f32(p.loc[13].as_ref(), 0.0);
                gl.uniform_1_i32(p.loc[14].as_ref(), 1);
                es.quad(gl);
            }
            Some(Frame::Yuv(s, d)) => self.draw_surface(screen, s, d),
        }
        if let Some(subtitles) = subtitles {
            self.draw_subtitles(screen, subtitles)?;
        }
        match self.gl.get_error() {
            glow::NO_ERROR => Ok(()),
            e => Err(format!("drawing video failed (GL error {e:#x})")),
        }
    }

    /// A surface of the GPU's decoder, converted by the YUV program.
    unsafe fn draw_surface(&self, screen: (u32, u32), s: &Surface, d: &YuvDraw) {
        let gl = &self.gl;
        let es = self.es;
        // An external surface is only imported with its program (`import`).
        let (p, target) = match &self.yuv_external {
            Some(p) if s.external => (p, TEXTURE_EXTERNAL),
            _ => (&self.yuv, glow::TEXTURE_2D),
        };
        gl.use_program(Some(p.program));
        gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(target, Some(s.y.texture));
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(target, Some(s.uv.texture));
        if let Some(v) = &s.v {
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(target, Some(v.texture));
        }
        let (sw, sh) = (s.size.0 as f32, s.size.1 as f32);
        gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
        gl.uniform_4_f32(
            p.loc[1].as_ref(),
            d.dst.0 as f32,
            d.dst.1 as f32,
            d.dst.2 as f32,
            d.dst.3 as f32,
        );
        gl.uniform_4_f32(
            p.loc[2].as_ref(),
            d.src[0] as f32 / sw,
            d.src[1] as f32 / sh,
            d.src[2] as f32 / sw,
            d.src[3] as f32 / sh,
        );
        gl.uniform_1_i32(p.loc[3].as_ref(), 0);
        gl.uniform_1_i32(p.loc[4].as_ref(), 1);
        gl.uniform_1_i32(p.loc[15].as_ref(), if s.v.is_some() { 2 } else { 1 });
        // P010/P030 hold 10 bits at the top of 16; S010 holds them in the low 10 bits.
        let (bits, scale) = if s.ten_bit {
            (10, if s.lsb_ten_bit { 65535.0 } else { 65535.0 / 64.0 })
        } else {
            (8, 255.0)
        };
        gl.uniform_1_f32(p.loc[5].as_ref(), scale);
        Self::yuv_uniforms(gl, p, d, bits);
        gl.uniform_1_f32(p.loc[13].as_ref(), 0.5 / sw);
        gl.uniform_1_i32(p.loc[14].as_ref(), if s.v.is_some() { 2 } else { 0 });
        es.quad(gl);
        // `save` keeps the 2D bindings only; nothing else uses these.
        if s.external {
            for unit in [glow::TEXTURE1, glow::TEXTURE0] {
                gl.active_texture(unit);
                gl.bind_texture(target, None);
            }
        }
    }

    /// Subtitles over the picture, blended.
    unsafe fn draw_subtitles(
        &mut self,
        screen: (u32, u32),
        subtitles: Subtitles<'_>,
    ) -> Result<(), String> {
        let gl = &self.gl;
        let (es, row_length) = (self.es, self.row_length);
        let Subtitles {
            pixels: px,
            stride,
            rows,
            new,
        } = subtitles;
        if rows.1 > rows.0 {
            gl.active_texture(glow::TEXTURE0);
            let created = self.subs.is_none_or(|(_, s, _)| s != screen);
            let t = Self::screen_texture(gl, es, &mut self.subs, screen, false)?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            let rows = (rows.0.min(screen.1), rows.1.min(screen.1));
            if new || created {
                Self::upload(gl, row_length, screen.0, px, stride, rows, false);
            }
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            let p = &self.rgb;
            gl.use_program(Some(p.program));
            gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
            let (w, h) = (screen.0 as f32, screen.1 as f32);
            let (y0, y1) = (rows.0 as f32, rows.1 as f32);
            gl.uniform_2_f32(p.loc[0].as_ref(), w, h);
            gl.uniform_4_f32(p.loc[1].as_ref(), 0.0, y0, w, y1 - y0);
            gl.uniform_4_f32(p.loc[2].as_ref(), 0.0, y0 / h, 1.0, (y1 - y0) / h);
            gl.uniform_1_i32(p.loc[3].as_ref(), 0);
            gl.uniform_1_f32(p.loc[4].as_ref(), 0.0);
            es.quad(gl);
        }
        Ok(())
    }
}
