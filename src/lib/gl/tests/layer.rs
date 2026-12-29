//! How fast this GPU blends whole layers (`Compositor::layer_time`), which
//! decides the size the UI is drawn at (decision 0044). Prints the times;
//! skipped without a render node.

use matte_gl::compose::Compositor;
use matte_gl::Gles;
use std::os::fd::AsFd;

#[test]
fn a_larger_frame_takes_longer() {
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
    println!("{}", g.renderer);
    let mut times = Vec::new();
    for size in [(1920, 1080), (2560, 1440), (3840, 2160)] {
        g.create_surface(size, &[], false).unwrap();
        let mut c = match Compositor::new(&g) {
            Ok(c) => c,
            Err(e) => return eprintln!("skipped: {e}"),
        };
        match c.layer_time(size, Vec::new, || g.fence()) {
            Ok(t) => times.push(t),
            Err(e) => return eprintln!("skipped: {e}"),
        }
        println!("{}x{}: {:?} a layer", size.0, size.1, times.last().unwrap());
        c.trim_targets();
    }
    assert!(times[2] > times[0], "{times:?}");
}
