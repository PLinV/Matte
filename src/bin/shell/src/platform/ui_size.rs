//! The size the UI is drawn at when the GPU draws it (decision 0044): the
//! screen's, or less, scaled up by the display or the GPU's final pass.
//! The viewer's choice (Settings > Picture > Advanced > Menu sharpness), or
//! on Auto the largest this GPU draws in time, from how long it takes to
//! blend a layer (`Compositor::layer_time`).

use matte_settings::MenuSharpness;
use std::time::Duration;

/// What drawing a menu costs, in layers blended over the whole frame. An
/// i7-11850H's GPU takes 3 ms a layer at 2160p at the clock menus get, and
/// 24 to 33 ms for their frames.
const MENU_LAYERS: f64 = 9.0;
/// The part of a refresh a frame may take on Auto: the rest is for frames
/// with more in them, and for what else the GPU does.
const BUDGET: f64 = 0.7;
/// The heights drawn at on a taller screen.
const HEIGHTS: [u32; 2] = [1440, 1080];

/// `screen`'s shape at `height` (an even width), or `screen` if it isn't
/// taller.
fn at_height(screen: (u32, u32), height: u32) -> (u32, u32) {
    if screen.1 <= height {
        return screen;
    }
    let w = (screen.0 as u64 * height as u64 + screen.1 as u64 / 2) / screen.1 as u64;
    ((w as u32 + 1) & !1, height)
}

/// Whether there is anything to choose: a screen taller than the design.
pub fn scalable(screen: (u32, u32)) -> bool {
    screen.1 > 1080
}

/// The size for the viewer's choice; None on Auto.
pub fn chosen(sharpness: MenuSharpness, screen: (u32, u32)) -> Option<(u32, u32)> {
    match sharpness {
        MenuSharpness::Auto => None,
        MenuSharpness::P1080 => Some(at_height(screen, 1080)),
        MenuSharpness::P1440 => Some(at_height(screen, 1440)),
        MenuSharpness::Native => Some(screen),
    }
}

/// The largest size at which a GPU that blends a layer of `screen`'s size
/// in `layer` draws a menu within its part of a refresh at `hz`; the
/// smallest if none is.
pub fn auto(screen: (u32, u32), hz: f64, layer: Duration) -> (u32, u32) {
    let pixels = |(w, h): (u32, u32)| w as f64 * h as f64;
    let budget = BUDGET / hz.max(1.0);
    let fits = |&s: &(u32, u32)| {
        layer.as_secs_f64() * MENU_LAYERS * pixels(s) / pixels(screen) <= budget
    };
    let sizes = [screen, at_height(screen, HEIGHTS[0]), at_height(screen, HEIGHTS[1])];
    sizes.into_iter().find(fits).unwrap_or(sizes[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: (u32, u32) = (3840, 2160);

    #[test]
    fn auto_follows_the_gpu() {
        let at = |us, hz| auto(UHD, hz, Duration::from_micros(us));
        // Measured: a Tiger Lake GT1, then a Meteor Lake; a graphics card.
        assert_eq!(at(3041, 60.0), (1920, 1080));
        assert_eq!(at(1498, 60.0), (2560, 1440));
        assert_eq!(at(100, 60.0), UHD);
        // Half the time at 120 Hz.
        assert_eq!(at(1000, 60.0), UHD);
        assert_eq!(at(1000, 120.0), (2560, 1440));
        // Nothing fits: the smallest.
        assert_eq!(at(50_000, 60.0), (1920, 1080));
    }

    #[test]
    fn a_choice_never_exceeds_the_screen_and_keeps_its_shape() {
        use MenuSharpness::*;
        assert_eq!(chosen(Auto, UHD), None);
        assert_eq!(chosen(P1080, UHD), Some((1920, 1080)));
        assert_eq!(chosen(P1440, UHD), Some((2560, 1440)));
        assert_eq!(chosen(Native, UHD), Some(UHD));
        assert_eq!(chosen(P1440, (1920, 1080)), Some((1920, 1080)));
        assert_eq!(chosen(P1080, (3440, 1440)), Some((2580, 1080)));
        assert!(!scalable((1920, 1080)) && scalable((2560, 1440)));
    }
}
