//! The shaders and the programs made of them: GLSL ES 3.00, rewritten as
//! 1.00 for OpenGL ES 2, and the colour maths their uniforms carry.

use glow::HasContext;

pub(super) struct Program {
    pub(super) program: glow::Program,
    pub(super) loc: Vec<Option<glow::UniformLocation>>,
    pub(super) y_dir: Option<glow::UniformLocation>,
}

const VERTEX: &str = r#"#version 300 es
uniform vec2 screen;
uniform vec4 dst; // x, y, w, h in screen pixels, from the top left
uniform vec4 src; // in texture coordinates
uniform float y_dir; // 1 into a window's frame, -1 into a buffer's (rows top-down)
out vec2 uv;
void main() {
    vec2 c = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    uv = src.xy + c * src.zw;
    vec2 p = (dst.xy + c * dst.zw) / screen;
    gl_Position = vec4(p.x * 2.0 - 1.0, (1.0 - p.y * 2.0) * y_dir, 0.0, 1.0);
}
"#;

/// [`VERTEX`] for OpenGL ES 2 (GLSL ES 1.00 has no `gl_VertexID`): the
/// corner from a buffer of the four, attribute [`Es::corner`].
const VERTEX_100: &str = r#"#version 100
attribute vec2 corner;
uniform vec2 screen;
uniform vec4 dst;
uniform vec4 src;
uniform float y_dir;
varying vec2 uv;
void main() {
    vec2 c = corner;
    uv = src.xy + c * src.zw;
    vec2 p = (dst.xy + c * dst.zw) / screen;
    gl_Position = vec4(p.x * 2.0 - 1.0, (1.0 - p.y * 2.0) * y_dir, 0.0, 1.0);
}
"#;

/// The corners, in the order `gl_VertexID` gives them in [`VERTEX`].
pub(super) const CORNERS: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];

/// A fragment shader below as GLSL ES 1.00, for OpenGL ES 2: `texture2D`,
/// `varying` in, `gl_FragColor` out, and high precision where the GPU has
/// it (the shaders are written so that nothing else differs).
fn glsl_100(fragment: &str) -> String {
    fragment
        .replacen(
            "#version 300 es\nprecision highp float;\n",
            "#version 100\n\
             #ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n\
             #else\nprecision mediump float;\n#endif\n\
             #define color gl_FragColor\n",
            1,
        )
        .replace("\nin vec2 uv;\n", "\nvarying vec2 uv;\n")
        .replace("\nout vec4 color;\n", "\n")
        .replace("texture(", "texture2D(")
}

/// The OpenGL ES the context has (decision 0053).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Es {
    /// 3: the shaders as written, 10-bit textures.
    Three,
    /// 2 only: the shaders as GLSL ES 1.00, the corners from a buffer of
    /// ours on attribute `corner`, 8-bit textures; no separate read and
    /// draw framebuffers.
    Two { corners: glow::Buffer, corner: u32 },
}

impl Es {
    /// Where a framebuffer is bound to draw into, and its binding.
    pub(super) fn draw_fb(self) -> (u32, u32) {
        match self {
            Es::Three => (glow::DRAW_FRAMEBUFFER, glow::DRAW_FRAMEBUFFER_BINDING),
            Es::Two { .. } => (glow::FRAMEBUFFER, glow::FRAMEBUFFER_BINDING),
        }
    }

    /// Where a framebuffer is bound to read from, and its binding.
    pub(super) fn read_fb(self) -> (u32, u32) {
        match self {
            Es::Three => (glow::READ_FRAMEBUFFER, glow::READ_FRAMEBUFFER_BINDING),
            Es::Two { .. } => (glow::FRAMEBUFFER, glow::FRAMEBUFFER_BINDING),
        }
    }

    /// Draw the quad of the bound program (TRIANGLE_STRIP, four corners).
    /// With ES 2, our attribute is on only for the draw, and the buffer
    /// bound before is bound again.
    pub(super) unsafe fn quad(self, gl: &glow::Context) {
        match self {
            Es::Three => gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4),
            Es::Two { corners, corner } => {
                let saved = gl.get_parameter_buffer(glow::ARRAY_BUFFER_BINDING);
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners));
                gl.enable_vertex_attrib_array(corner);
                gl.vertex_attrib_pointer_f32(corner, 2, glow::FLOAT, false, 0, 0);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable_vertex_attrib_array(corner);
                gl.bind_buffer(glow::ARRAY_BUFFER, saved);
            }
        }
    }
}

/// BGRX (or premultiplied BGRA) bytes uploaded as RGBA: swapped back.
pub(super) const RGB: &str = r#"#version 300 es
precision highp float;
uniform sampler2D tex;
uniform float opaque;
in vec2 uv;
out vec4 color;
void main() {
    vec4 t = texture(tex, uv);
    color = vec4(t.bgr, max(t.a, opaque));
}
"#;

pub(super) const YUV: &str = r#"#version 300 es
precision highp float;
uniform sampler2D tex_y;
uniform sampler2D tex_uv;
uniform sampler2D tex_v;
uniform float code_scale;  // texture value to code value
uniform vec3 offsets;      // Y, Cb, Cr codes taken off
uniform vec3 ranges;       // and the span they are divided by
uniform mat3 to_rgb;       // Y'CbCr to R'G'B'
uniform int transfer;      // 0 SDR, 1 PQ, 2 HLG
uniform int profile;       // tone mapping curve
uniform float peak;        // content's peak (nits)
uniform int bt2020;        // primaries to convert to BT.709
uniform float chroma_shift; // left-sited chroma: half a luma pixel, in uv
uniform int xv30;          // 0 semi-planar (NV12/P010), 1 packed XV30, 2 planar (YU12/S010)
in vec2 uv;
out vec4 color;

const float M1 = 2610.0 / 16384.0;
const float M2 = 2523.0 / 4096.0 * 128.0;
const float C1 = 3424.0 / 4096.0;
const float C2 = 2413.0 / 4096.0 * 32.0;
const float C3 = 2392.0 / 4096.0 * 32.0;
const float SDR_WHITE = 203.0;

float pq_to_nits(float e) {
    float p = pow(max(e, 0.0), 1.0 / M2);
    return 10000.0 * pow(max(p - C1, 0.0) / (C2 - C3 * p), 1.0 / M1);
}

float nits_to_pq(float l) {
    float y = pow(max(l, 0.0) / 10000.0, M1);
    return pow((C1 + C2 * y) / (1.0 + C3 * y), M2);
}

float hlg_to_scene(float e) {
    const float a = 0.17883277, b = 0.28466892, c = 0.55991073;
    return e <= 0.5 ? e * e / 3.0 : (exp((e - c) / a) + b) / 12.0;
}

float bt2390(float l, float pk) {
    if (pk <= SDR_WHITE) return min(l / SDR_WHITE, 1.0);
    float pw = nits_to_pq(pk);
    float e1 = nits_to_pq(l) / pw;
    float max_lum = nits_to_pq(SDR_WHITE) / pw;
    float ks = 1.5 * max_lum - 0.5;
    if (e1 >= 1.0) return 1.0;
    float e2 = e1;
    if (e1 > ks) {
        float t = (e1 - ks) / (1.0 - ks), t2 = t * t, t3 = t2 * t;
        e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum;
    }
    return min(pq_to_nits(e2 * pw) / SDR_WHITE, 1.0);
}

float hable(float x) {
    const float a = 0.15, b = 0.50, c = 0.10, d = 0.20, e = 0.02, f = 0.30;
    return (x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f) - e / f;
}

float curve(float l, float pk) {
    if (l <= 0.0) return 0.0;
    if (profile == 1) return bt2390(l * 1.5, pk * 1.5);
    if (profile == 2) {
        float x = l / SDR_WHITE * 2.0, w = max(pk, SDR_WHITE) / SDR_WHITE * 2.0;
        return min(hable(x) / hable(w), 1.0);
    }
    if (profile == 3) return min(l / SDR_WHITE, 1.0);
    return bt2390(l, pk);
}

void main() {
    float y;
    vec2 c;
    if (xv30 == 1) {
        vec3 t = texture(tex_y, uv).rgb * code_scale;
        y = t.g;
        c = t.rb;
    } else if (xv30 == 2) {
        vec2 cuv = uv + vec2(chroma_shift, 0.0);
        y = texture(tex_y, uv).r * code_scale;
        c = vec2(texture(tex_uv, cuv).r, texture(tex_v, cuv).r) * code_scale;
    } else {
        y = texture(tex_y, uv).r * code_scale;
        // 4:2:0 chroma of MPEG codecs sits on the even luma columns, not
        // between two: where bilinear sampling assumes it, half a luma
        // pixel to the right.
        c = texture(tex_uv, uv + vec2(chroma_shift, 0.0)).rg * code_scale;
    }
    vec3 ycc = (vec3(y, c) - offsets) / ranges;
    vec3 rgb = clamp(to_rgb * ycc, 0.0, 1.0);
    if (transfer != 0) {
        vec3 lin;
        if (transfer == 1) {
            lin = vec3(pq_to_nits(rgb.r), pq_to_nits(rgb.g), pq_to_nits(rgb.b));
        } else {
            // HLG: scene light, then the OOTF of a 1000-nit screen.
            lin = vec3(hlg_to_scene(rgb.r), hlg_to_scene(rgb.g), hlg_to_scene(rgb.b));
            float ys = dot(vec3(0.2627, 0.6780, 0.0593), lin);
            lin *= 1000.0 * pow(max(ys, 0.0), 0.2);
        }
        // One gain for the three channels, from the brightest: hues stay.
        float mx = max(max(lin.r, lin.g), max(lin.b, 1e-3));
        lin *= curve(mx, peak) / mx;
        if (bt2020 != 0) {
            lin = mat3(1.6605, -0.1246, -0.0182,
                       -0.5876, 1.1329, -0.1006,
                       -0.0728, -0.0083, 1.1187) * lin;
        }
        rgb = pow(clamp(lin, 0.0, 1.0), vec3(1.0 / 2.4));
        // Dithered to 8 bits: the 10-bit source's gradients don't band.
        float n = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
        rgb += (n - 0.5) / 255.0;
    }
    color = vec4(rgb, 1.0);
}
"#;

/// [`YUV`] sampling external textures (GLSL ES 3.00 only): each plane
/// comes as its code values, as from a 2D texture, no conversion done by
/// the driver (it does one for YCbCr formats, and these are R and RG).
pub(super) fn yuv_external() -> String {
    YUV.replacen(
        "#version 300 es\n",
        "#version 300 es\n#extension GL_OES_EGL_image_external_essl3 : require\n",
        1,
    )
    .replace(
        "uniform sampler2D ",
        "uniform highp samplerExternalOES ",
    )
}

/// The UI (premultiplied RGBA, SDR: BT.709, gamma 2.4) as it is, or
/// converted into the TV's HDR signal: BT.2020 primaries, SDR white at the
/// reference white of BT.2408 (203 nits in PQ, 75% in HLG), as a TV shows
/// SDR in HDR mode; premultiplied again in the signal's code values, which
/// is how the CPU blends it over video (`matte_display::hdr`).
pub(super) const UI: &str = r#"#version 300 es
precision highp float;
uniform sampler2D tex;
uniform int signal; // 0 as it is, 1 PQ, 2 HLG
in vec2 uv;
out vec4 color;

const float M1 = 2610.0 / 16384.0;
const float M2 = 2523.0 / 4096.0 * 128.0;
const float C1 = 3424.0 / 4096.0;
const float C2 = 2413.0 / 4096.0 * 32.0;
const float C3 = 2392.0 / 4096.0 * 32.0;

vec3 nits_to_pq(vec3 l) {
    vec3 y = pow(max(l, 0.0) / 10000.0, vec3(M1));
    return pow((C1 + C2 * y) / (1.0 + C3 * y), vec3(M2));
}

float hlg(float s) {
    const float a = 0.17883277, b = 0.28466892, c = 0.55991073;
    return s <= 1.0 / 12.0 ? sqrt(3.0 * max(s, 0.0)) : a * log(12.0 * s - b) + c;
}

void main() {
    vec4 t = texture(tex, uv);
    if (signal == 0 || t.a <= 0.0) {
        color = t;
        return;
    }
    vec3 lin = pow(clamp(t.rgb / t.a, 0.0, 1.0), vec3(2.4));
    // BT.709 to BT.2020 (BT.2087), in linear light.
    lin = mat3(0.6274, 0.0691, 0.0164,
               0.3293, 0.9195, 0.0880,
               0.0433, 0.0114, 0.8956) * lin;
    vec3 e = signal == 1
        ? nits_to_pq(lin * 203.0)
        : vec3(hlg(lin.r * 0.2647), hlg(lin.g * 0.2647), hlg(lin.b * 0.2647));
    color = vec4(e * t.a, t.a);
}
"#;

/// The uniforms of each program, in the order of `loc`.
pub(super) const UI_UNIFORMS: &[&str] = &["screen", "dst", "src", "tex", "signal"];
pub(super) const RGB_UNIFORMS: &[&str] = &["screen", "dst", "src", "tex", "opaque"];
pub(super) const YUV_UNIFORMS: &[&str] = &[
    "screen",
    "dst",
    "src",
    "tex_y",
    "tex_uv",
    "code_scale",
    "offsets",
    "ranges",
    "to_rgb",
    "transfer",
    "profile",
    "peak",
    "bt2020",
    "chroma_shift",
    "xv30",
    "tex_v",
];

pub(super) unsafe fn program(
    gl: &glow::Context,
    es: Es,
    fragment: &str,
    uniforms: &[&str],
) -> Result<Program, String> {
    let p = gl.create_program()?;
    let mut shaders = Vec::new();
    let (vertex, fragment) = match es {
        Es::Three => (VERTEX, fragment.to_string()),
        Es::Two { corner, .. } => {
            gl.bind_attrib_location(p, corner, "corner");
            (VERTEX_100, glsl_100(fragment))
        }
    };
    for (kind, src) in [
        (glow::VERTEX_SHADER, vertex),
        (glow::FRAGMENT_SHADER, fragment.as_str()),
    ] {
        let s = gl.create_shader(kind)?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            let log = gl.get_shader_info_log(s);
            gl.delete_shader(s);
            gl.delete_program(p);
            return Err(format!("shader: {log}"));
        }
        gl.attach_shader(p, s);
        shaders.push(s);
    }
    gl.link_program(p);
    for s in shaders {
        gl.detach_shader(p, s);
        gl.delete_shader(s);
    }
    if !gl.get_program_link_status(p) {
        let log = gl.get_program_info_log(p);
        gl.delete_program(p);
        return Err(format!("program: {log}"));
    }
    let loc = uniforms
        .iter()
        .map(|u| gl.get_uniform_location(p, u))
        .collect();
    let y_dir = gl.get_uniform_location(p, "y_dir");
    Ok(Program {
        program: p,
        loc,
        y_dir,
    })
}

/// Y'CbCr to R'G'B' for a matrix (0 BT.601, 1 BT.709, 2 BT.2020), as GL's
/// column-major mat3.
pub(super) fn ycbcr_matrix(encoding: u8) -> [f32; 9] {
    let (kr, kb) = match encoding {
        0 => (0.299, 0.114),
        2 => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    // R = Y + 2(1-Kr) Cr; B = Y + 2(1-Kb) Cb; G = (Y - Kr R - Kb B) / Kg.
    let rv = 2.0 * (1.0 - kr);
    let bu = 2.0 * (1.0 - kb);
    let gu = -kb * bu / kg;
    let gv = -kr * rv / kg;
    [1.0, 1.0, 1.0, 0.0, gu, bu, rv, gv, 0.0]
}

/// Code offsets and spans of Y, Cb, Cr for a bit depth and range.
pub(super) fn code_range(bits: u32, full: bool) -> ([f32; 3], [f32; 3]) {
    let s = (1u32 << (bits - 8)) as f32;
    let max = ((1u32 << bits) - 1) as f32;
    let mid = 128.0 * s;
    if full {
        ([0.0, mid, mid], [max, max, max])
    } else {
        ([16.0 * s, mid, mid], [219.0 * s, 224.0 * s, 224.0 * s])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bt709_white_and_red_come_out_right() {
        let m = ycbcr_matrix(1);
        // Column-major: rgb = m * (y, cb, cr).
        let apply = |y: f32, cb: f32, cr: f32| {
            [
                m[0] * y + m[3] * cb + m[6] * cr,
                m[1] * y + m[4] * cb + m[7] * cr,
                m[2] * y + m[5] * cb + m[8] * cr,
            ]
        };
        let w = apply(1.0, 0.0, 0.0);
        assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-6), "{w:?}");
        // BT.709 red: Y 0.2126, Cb -0.1146, Cr 0.5.
        let r = apply(0.2126, -0.114_572, 0.5);
        assert!(
            (r[0] - 1.0).abs() < 1e-3 && r[1].abs() < 1e-3 && r[2].abs() < 1e-3,
            "{r:?}"
        );
    }

    /// The shaders as GLSL ES 1.00 for OpenGL ES 2 (decision 0053):
    /// nothing of GLSL ES 3.00 left.
    #[test]
    fn shaders_for_opengl_es_2() {
        for f in [RGB, YUV, UI] {
            let s = glsl_100(f);
            assert!(s.starts_with("#version 100\n"), "{s}");
            assert!(s.contains("#define color gl_FragColor"));
            assert!(s.contains("varying vec2 uv;"));
            for es3 in ["#version 300", "texture(", "\nin ", "\nout ", "gl_VertexID"] {
                assert!(!s.contains(es3), "{es3} left in:\n{s}");
            }
            // One precision statement, in the #ifdef.
            assert_eq!(s.matches("precision highp float;").count(), 1);
        }
        assert!(
            !VERTEX_100.contains("gl_VertexID") && VERTEX_100.contains("attribute vec2 corner;")
        );
        // The buffer's corners are gl_VertexID's: (id & 1, id >> 1).
        for id in 0..4usize {
            assert_eq!(
                (CORNERS[id * 2], CORNERS[id * 2 + 1]),
                ((id & 1) as f32, (id >> 1) as f32)
            );
        }
    }

    #[test]
    fn the_external_shader_samples_only_external_textures() {
        let s = yuv_external();
        assert!(s.starts_with("#version 300 es\n#extension GL_OES_EGL_image_external_essl3"));
        assert_eq!(s.matches("uniform highp samplerExternalOES tex_").count(), 3);
        assert!(!s.contains("sampler2D"));
    }

    #[test]
    fn code_ranges_by_depth() {
        assert_eq!(
            code_range(8, false),
            ([16.0, 128.0, 128.0], [219.0, 224.0, 224.0])
        );
        assert_eq!(
            code_range(10, false),
            ([64.0, 512.0, 512.0], [876.0, 896.0, 896.0])
        );
        assert_eq!(
            code_range(8, true),
            ([0.0, 128.0, 128.0], [255.0, 255.0, 255.0])
        );
    }
}
