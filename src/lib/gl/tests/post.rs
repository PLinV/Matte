//! The final pass (decision 0044): the UI FemtoVG drew, copied and drawn
//! into a buffer the display shows as it is. For the UI plane above video,
//! as drawn, its transparency kept; for the TV in HDR, converted into the
//! signal as the CPU does (`matte_display::hdr::SdrInHdr`), over what is
//! under it. Skipped without a render node with OpenGL ES 3 and DMA-BUF
//! import.

use glow::HasContext;
use std::os::fd::AsFd;
use matte_display::hdr::{Eotf, SdrInHdr};
use matte_gl::compose::Compositor;
use matte_gl::Gles;

const W: u32 = 64;
const H: u32 = 32;

/// The UI: the top half an opaque orange, the bottom half white at half
/// transparency (premultiplied), as FemtoVG leaves it in the window.
fn draw_ui(gl: &glow::Context) {
    unsafe {
        gl.enable(glow::SCISSOR_TEST);
        // Rows from the bottom up: the bottom half first.
        gl.scissor(0, 0, W as i32, H as i32 / 2);
        gl.clear_color(0.5, 0.5, 0.5, 0.5);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.scissor(0, H as i32 / 2, W as i32, H as i32 / 2);
        gl.clear_color(1.0, 128.0 / 255.0, 64.0 / 255.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.disable(glow::SCISSOR_TEST);
    }
}

#[test]
fn the_final_pass_keeps_the_ui_and_converts_it_into_the_hdr_signal() {
    let Ok(node) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
    else {
        return eprintln!("skipped: no render node");
    };
    let mut g = match Gles::new(node.as_fd(), matte_gl::ARGB8888, true) {
        Ok(g) => g,
        Err(e) => return eprintln!("skipped: {e}"),
    };
    g.create_surface((W, H), &[], false).unwrap();
    let mut c = match Compositor::new(&g) {
        Ok(c) => c,
        Err(e) => return eprintln!("skipped: {e}"),
    };
    let gl = unsafe { glow::Context::from_loader_function_cstr(|n| g.get_proc_address(n)) };
    draw_ui(&gl);
    c.grab_ui((W, H)).unwrap();

    // The UI plane: as drawn, rows top-down in the buffer.
    if let Err(e) = c.begin_target((W, H), matte_gl::ARGB8888, Vec::new, [0.0; 4]) {
        return eprintln!("skipped: {e}");
    }
    c.draw_ui((W, H), 0).unwrap();
    let mut px = vec![0u8; (W * H * 4) as usize];
    unsafe {
        read_from_target(&gl);
        gl.read_pixels(
            0,
            0,
            W as i32,
            H as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut px)),
        );
    }
    let b = c.end_target().unwrap();
    assert_eq!((b.width, b.height, b.fourcc), (W, H, matte_gl::ARGB8888));
    let at = |x: u32, y: u32| &px[((y * W + x) * 4) as usize..((y * W + x) * 4 + 4) as usize];
    assert_eq!(at(5, 2), &[255, 128, 64, 255], "top: the orange");
    assert_eq!(at(5, H - 2), &[128, 128, 128, 128], "bottom: half white");
    // The display has it until it gives it back; the other one is next.
    c.target_done(b.key, true);
    c.begin_target((W, H), matte_gl::ARGB8888, Vec::new, [0.0; 4])
        .unwrap();
    let b2 = c.end_target().unwrap();
    assert_ne!(b2.key, b.key);
    c.target_done(b2.key, false);
    assert!(c.released(b.key));

    // A design-size UI fills the native target, including its far corner.
    let large = (2 * W, 2 * H);
    c.begin_target(large, matte_gl::ARGB8888, Vec::new, [0.0; 4])
        .unwrap();
    c.draw_ui(large, 0).unwrap();
    let mut corner = [0u8; 4];
    unsafe {
        read_from_target(&gl);
        gl.read_pixels(
            large.0 as i32 - 4,
            large.1 as i32 - 4,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut corner)),
        );
    }
    let scaled = c.end_target().unwrap();
    c.target_done(scaled.key, false);
    assert_eq!(corner, [128, 128, 128, 128]);

    // The screen in HDR (PQ, 10-bit): the UI converted over black.
    if let Err(e) = c.begin_target((W, H), matte_gl::ARGB2101010, Vec::new, [0.0, 0.0, 0.0, 1.0]) {
        return eprintln!("skipped: {e}");
    }
    c.draw_ui((W, H), 1).unwrap();
    let mut deep = vec![0u32; (W * H) as usize];
    unsafe {
        read_from_target(&gl);
        gl.read_pixels(
            0,
            0,
            W as i32,
            H as i32,
            glow::RGBA,
            glow::UNSIGNED_INT_2_10_10_10_REV,
            glow::PixelPackData::Slice(Some(bytemuck_u32(&mut deep))),
        );
    }
    let b = c.end_target().unwrap();
    assert_eq!(b.fourcc, matte_gl::ARGB2101010);
    let rgb = |p: u32| [p & 0x3ff, (p >> 10) & 0x3ff, (p >> 20) & 0x3ff];
    let pq = SdrInHdr::new(Eotf::Pq);
    let close = |got: [u32; 3], want: [u16; 3], what: &str| {
        for i in 0..3 {
            assert!(
                got[i].abs_diff(want[i] as u32) <= 2,
                "{what}: {got:?}, the CPU's {want:?}"
            );
        }
    };
    close(
        rgb(deep[(2 * W + 5) as usize]),
        pq.components(255, 128, 64),
        "orange",
    );
    // Half white over black: the converted white at half its code values.
    let white = pq
        .components(255, 255, 255)
        .map(|c| (c as u32 * 128 / 255) as u16);
    close(rgb(deep[((H - 2) * W + 5) as usize]), white, "half white");
    c.target_done(b.key, false);

    // HDR video from the CPU (XRGB2101010, in the signal already): as it
    // is, upright, under the UI.
    let (top, bottom) = (pack(900, 500, 100), pack(64, 512, 940));
    let frame: Vec<u32> = (0..H)
        .flat_map(|y| std::iter::repeat_n(if y < H / 2 { top } else { bottom }, W as usize))
        .collect();
    let bytes = unsafe { std::slice::from_raw_parts(frame.as_ptr() as *const u8, frame.len() * 4) };
    c.begin_target((W, H), matte_gl::ARGB2101010, Vec::new, [0.0, 0.0, 0.0, 1.0])
        .unwrap();
    let picture = matte_gl::compose::Frame::Bgrx {
        src: [0, 0, W, H],
        dst: (0, 0, W, H),
        size: (W, H),
        stride: W as usize * 4,
        pixels: bytes,
        new: true,
        deep: true,
    };
    c.draw((W, H), Some(&picture), None).unwrap();
    unsafe {
        read_from_target(&gl);
        gl.read_pixels(
            0,
            0,
            W as i32,
            H as i32,
            glow::RGBA,
            glow::UNSIGNED_INT_2_10_10_10_REV,
            glow::PixelPackData::Slice(Some(bytemuck_u32(&mut deep))),
        );
    }
    let b = c.end_target().unwrap();
    assert_eq!(rgb(deep[(2 * W + 5) as usize]), [900, 500, 100], "top row");
    assert_eq!(
        rgb(deep[((H - 2) * W + 5) as usize]),
        [64, 512, 940],
        "bottom row"
    );
    c.target_done(b.key, false);
    c.trim_targets();
}

#[test]
fn a_buffer_trimmed_on_screen_goes_once_the_display_gives_it_back() {
    let Ok(node) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
    else {
        return eprintln!("skipped: no render node");
    };
    let mut g = match Gles::new(node.as_fd(), matte_gl::ARGB8888, true) {
        Ok(g) => g,
        Err(e) => return eprintln!("skipped: {e}"),
    };
    g.create_surface((W, H), &[], false).unwrap();
    let mut c = match Compositor::new(&g) {
        Ok(c) => c,
        Err(e) => return eprintln!("skipped: {e}"),
    };
    if let Err(e) = c.begin_target((W, H), matte_gl::ARGB8888, Vec::new, [0.0; 4]) {
        return eprintln!("skipped: {e}");
    }
    let shown = c.end_target().unwrap();
    c.target_done(shown.key, true);
    c.begin_target((W, H), matte_gl::ARGB8888, Vec::new, [0.0; 4])
        .unwrap();
    let free = c.end_target().unwrap();
    c.target_done(free.key, false);

    // Video gone: the free one goes now, the one on screen once it isn't.
    assert_eq!(c.trim_targets(), [free.key]);
    assert!(!c.has_gone());
    assert!(c.released(shown.key));
    assert!(c.has_gone());
    assert_eq!(c.take_gone(), [shown.key]);
    assert!(!c.released(shown.key), "no longer the final pass's");

    // Needed again: new buffers.
    c.begin_target((W, H), matte_gl::ARGB8888, Vec::new, [0.0; 4])
        .unwrap();
    let again = c.end_target().unwrap();
    assert!(![shown.key, free.key].contains(&again.key));
}

/// XRGB2101010.
fn pack(r: u32, g: u32, b: u32) -> u32 {
    r << 20 | g << 10 | b
}

/// Read from where the final pass draws (it binds only the draw side).
unsafe fn read_from_target(gl: &glow::Context) {
    let fb = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, fb);
}

fn bytemuck_u32(v: &mut [u32]) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, v.len() * 4) }
}
