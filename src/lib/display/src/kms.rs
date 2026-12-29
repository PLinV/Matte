//! Display ownership through KMS.
//!
//! The shell opens the DRM device, picks the connected connector, decides the
//! mode with [`crate::modes::choose_auto_ui_mode`] and presents frames in one of
//! two ways, see [`Present`]. HDR metadata (HDR_OUTPUT_METADATA, Colorspace,
//! max bpc) is set through the same device. Video decoded on the GPU can go
//! on its own plane, the UI on one above it (`planes`, decision 0017);
//! otherwise the UI path only needs the primary plane.

use crate::edid::{self, Edid};
use crate::hdr::{Eotf, SdrInHdr};
use crate::modes::{self, Mode};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as ControlDevice,
};
use drm::Device;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;
use matte_policy::DisplayPolicy;

mod buffers;
mod output;
mod planes;
mod present;
mod video;
pub use planes::{Dmabuf, Placement, VideoFb};
pub use buffers::copy_rects;
use buffers::{scanout_buffer, Mapping, UiBuffers};

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl Device for Card {}
impl ControlDevice for Card {}

fn exact_refresh(m: &drm::control::Mode) -> f64 {
    let (_, _, htotal) = m.hsync();
    let (_, _, vtotal) = m.vsync();
    if htotal == 0 || vtotal == 0 {
        return m.vrefresh() as f64;
    }
    let hz = m.clock() as f64 * 1000.0 / (htotal as f64 * vtotal as f64);
    (hz * 1000.0).round() / 1000.0
}

/// The size the EDID marks preferred: the panel's own.
fn preferred_panel(modes: &[drm::control::Mode]) -> Option<(u32, u32)> {
    modes
        .iter()
        .find(|m| {
            usable(m)
                && m.mode_type()
                    .contains(drm::control::ModeTypeFlags::PREFERRED)
        })
        .map(|m| to_mode(m).size())
}

/// Modes the box can use: progressive only. Interlaced and double-scan
/// modes (1080i) would show up as duplicates of progressive rates.
fn usable(m: &drm::control::Mode) -> bool {
    use drm::control::ModeFlags;
    !m.flags()
        .intersects(ModeFlags::INTERLACE | ModeFlags::DBLSCAN)
}

fn to_mode(m: &drm::control::Mode) -> Mode {
    let (w, h) = m.size();
    Mode::new(w as u32, h as u32, exact_refresh(m))
}

/// How finished frames reach the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Present {
    /// Two buffers, page flip on vblank. Real scanout hardware: a flip only
    /// swaps a pointer, never tears, and costs nothing.
    Flip,
    /// One buffer, then DIRTYFB with the changed rectangles. For virtual GPUs,
    /// where "scanout" is a copy to the host: virtio-gpu drops damage
    /// information whenever the framebuffer changes, so flipping would upload
    /// the whole frame (33 MB at 4K) every time. The copy happens inside the
    /// commit, so the host never sees a half-drawn frame.
    Damage,
}

/// Drivers whose scanout is a copy (see [`Present::Damage`]). Everything
/// else flips.
const COPYING_DRIVERS: &[&str] = &["virtio_gpu"];

/// What the shell shows in Settings about the display.
#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub connector: String,
    pub mode: Mode,
    pub edid: Option<Edid>,
    pub offered: Vec<Mode>,
    /// The TV's native resolution (the mode its EDID marks preferred).
    pub native: Option<(u32, u32)>,
    /// The driver can drive this output with variable refresh rate
    /// (connector property `vrr_capable`). virtio-gpu never can.
    pub vrr_capable: bool,
    /// The GPU's kernel driver ("i915", "amdgpu", "virtio_gpu").
    pub driver: String,
    /// The render node that draws and decodes for this card (decision
    /// 0044), if there is one.
    pub render_node: Option<std::path::PathBuf>,
    /// The KMS card device (`/dev/dri/card2`) opened for this display.
    pub card_node: Option<std::path::PathBuf>,
    /// DRM fourccs the chosen video plane accepts (empty without planes).
    pub plane_formats: Vec<u32>,
    /// The connector's `max bpc` property: its value and the most the
    /// driver allows. `None` without the property (no deep colour).
    pub max_bpc: Option<(u64, u64)>,
    /// The driver can send HDR metadata to the TV (`HDR_OUTPUT_METADATA`).
    pub hdr_metadata: bool,
    /// Video can go on a display plane under a UI plane (atomic API, a
    /// plane that takes YCbCr, one taking ARGB8888 above it).
    pub video_planes: bool,
}

/// How the UI plane is set in a plane commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiPlane {
    /// Nothing of the UI shows: the plane is off.
    Off,
    /// As last time.
    Same,
    /// What was just drawn into [`KmsDisplay::ui_plane_buffer`].
    New,
    /// A buffer the GPU drew the UI plane into (premultiplied ARGB8888),
    /// shown as it is. The one it replaces goes to
    /// [`KmsDisplay::take_released`]; if the commit fails, the caller keeps it.
    Gpu(GpuBuffer),
}

pub struct KmsDisplay {
    card: Card,
    crtc: crtc::Handle,
    connector: connector::Handle,
    buffers: [DumbBuffer; 2],
    maps: [Mapping; 2],
    fbs: [framebuffer::Handle; 2],
    /// When the last page flip reached the screen (vblank pacing): the
    /// kernel's timestamp of the flip, not when we read its event.
    last_flip: Option<std::time::Instant>,
    /// A flip whose event didn't come in time (see `wait_flip`): read
    /// before anything else is committed.
    flip_pending: bool,
    /// A frame committed and not waited for (`present_gpu_ahead`), with the
    /// GPU's buffer it replaces: on screen until then.
    ahead: Option<Option<u64>>,
    back: usize,
    present: Present,
    /// Rectangles copied into the scanout buffers last frame: with two
    /// flipped buffers, the back buffer is two frames old and needs them too.
    prev_damage: Vec<(i32, i32, u32, u32)>,
    drm_modes: Vec<drm::control::Mode>,
    current: drm::control::Mode,
    /// Mode the UI returns to after playback (the user's refresh rate, or Auto).
    pub ui_mode: Mode,
    /// What the policy chose on its own at boot ("Auto").
    pub auto_mode: Mode,
    pub info: DisplayInfo,
    vrr_on: bool,
    /// The HDR signal the TV gets, if any (see [`Self::set_hdr`]): the
    /// buffers are then 10-bit BT.2020 and the UI is converted into them.
    hdr: Option<SdrInHdr>,
    /// `max bpc` and the `HDR_OUTPUT_METADATA` blob while in HDR.
    sdr_bpc: Option<u64>,
    hdr_blob: Option<u64>,
    /// Video and UI planes, if the driver has them (see `planes`).
    planes: Option<planes::Planes>,
    /// The primary plane through atomic commits, for GPU buffers shown
    /// with their fence (`present_gpu`), if the driver can.
    primary: Option<planes::Primary>,
    /// The primary plane shows a buffer of another size, scaled: the next
    /// one of the screen's size must set the plane's rectangles again.
    scaled: bool,
    /// The mode (width, height, refresh) in which the display refused to
    /// scale the primary plane: not asked again there.
    no_scaling: Option<Mode>,
    /// The video plane shows video now (not the UI buffers).
    in_planes: bool,
    ui_bufs: Option<UiBuffers>,
    /// The UI buffer on screen; the other is drawn into.
    ui_front: usize,
    /// UI shown in the last plane commit, and the GPU's buffer it is
    /// (else one of `ui_bufs`).
    ui_on: bool,
    ui_gpu_front: Option<u64>,
    /// Video framebuffers let go of: destroyed after the next flip (taking
    /// one away while the screen shows it would turn its plane off).
    retired: Vec<VideoFb>,
    /// Buffers the GPU drew the UI into, made framebuffers once (by their
    /// key and whether alpha is kept for the UI plane), the one on screen,
    /// and those the screen left since the caller last took them back
    /// ([`Self::take_released`]).
    gpu_fbs: Vec<((u64, bool), framebuffer::Handle)>,
    gpu_front: Option<u64>,
    released: Vec<u64>,
    /// The dumb buffers missed what the GPU drew: the next CPU frame is
    /// copied whole, and shown with a flip even in damage mode.
    dumb_stale: bool,
}

/// A buffer the GPU drew the UI into, as the display takes it: its planes'
/// GEM handles on the display's own card fd (a GBM device made on
/// [`KmsDisplay::card_fd`]), pitches and offsets, format and modifier.
/// `key` names it among the buffers the caller reuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuBuffer {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub handles: [u32; 4],
    pub pitches: [u32; 4],
    pub offsets: [u32; 4],
}

impl KmsDisplay {
    /// Open `/dev/dri/cardN` and take over its first connected output, at
    /// the user's preferred refresh rate if the TV offers it.
    pub fn open(
        path: &Path,
        policy: &DisplayPolicy,
        preferred_size: Option<(u32, u32)>,
        preferred_hz: Option<f64>,
    ) -> io::Result<Self> {
        let card = Card(OpenOptions::new().read(true).write(true).open(path)?);
        let gpu = crate::gpu::Gpu::for_card(path);
        let driver = card
            .get_driver()
            .map(|d| d.name().to_string_lossy().into_owned())
            .unwrap_or_default();
        let present = if COPYING_DRIVERS.contains(&driver.as_str()) {
            Present::Damage
        } else {
            Present::Flip
        };
        let res = card.resource_handles()?;

        let conn = pick_connector(&card, &res, policy)?;
        let conn_name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());

        let edid = read_edid(&card, conn.handle());
        let vrr_capable = prop_value(&card, conn.handle(), "vrr_capable").is_some_and(|v| v != 0);
        let max_bpc = prop_value(&card, conn.handle(), "max bpc").map(|v| {
            (
                v,
                prop_range_max(&card, conn.handle(), "max bpc").unwrap_or(v),
            )
        });
        let hdr_metadata = prop_value(&card, conn.handle(), "HDR_OUTPUT_METADATA").is_some();
        let usable_modes: Vec<drm::control::Mode> =
            conn.modes().iter().filter(|m| usable(m)).copied().collect();
        let offered: Vec<Mode> = usable_modes.iter().map(to_mode).collect();
        let native = preferred_panel(&usable_modes);

        // The CRTC currently driving this connector (firmware/boot state).
        let current_crtc = conn
            .current_encoder()
            .and_then(|e| card.get_encoder(e).ok())
            .and_then(|e| e.crtc());
        let current_mode = current_crtc
            .and_then(|c| card.get_crtc(c).ok())
            .and_then(|c| c.mode());

        let (auto, drm_mode) = choose_start_mode(
            policy,
            &conn,
            &offered,
            &usable_modes,
            current_mode,
            preferred_size,
            preferred_hz,
        )?;

        let crtc = pick_crtc(&card, &res, &conn, current_crtc)?;

        let (w, h) = drm_mode.size();
        let (b0, f0, m0) = scanout_buffer(&card, (w as u32, h as u32), false)?;
        let (b1, f1, m1) = scanout_buffer(&card, (w as u32, h as u32), false)?;
        card.set_crtc(crtc, Some(f0), (0, 0), &[conn.handle()], Some(drm_mode))?;
        // Video planes only where scanout is real (not a copy to a host).
        let planes = if present == Present::Flip {
            planes::find(&card, crtc)
        } else {
            None
        };
        let primary = if present == Present::Flip {
            planes::primary(&card, crtc)
        } else {
            None
        };

        let mode = to_mode(&drm_mode);
        log::info!(
            "display: {conn_name} {} ({}), {} modes offered{}, driver {driver}, render node {}, present {present:?}",
            mode.label(),
            if current_mode.map(|m| to_mode(&m)) == Some(mode) { "kept firmware mode" } else { "mode set" },
            offered.len(),
            edid.as_ref().and_then(|e| e.name.as_ref()).map(|n| format!(", TV: {n}")).unwrap_or_default(),
            gpu.render_node
                .as_ref()
                .map(|r| format!("{} ({})", r.display(), gpu.render_driver))
                .unwrap_or_else(|| "none".into())
        );

        Ok(Self {
            card,
            crtc,
            connector: conn.handle(),
            buffers: [b0, b1],
            maps: [m0, m1],
            fbs: [f0, f1],
            last_flip: None,
            flip_pending: false,
            ahead: None,
            // Damage mode draws into the buffer on screen.
            back: if present == Present::Flip { 1 } else { 0 },
            present,
            prev_damage: Vec::new(),
            drm_modes: usable_modes,
            current: drm_mode,
            ui_mode: mode,
            auto_mode: auto,
            info: DisplayInfo {
                connector: conn_name,
                mode,
                edid,
                offered,
                native,
                vrr_capable,
                driver,
                render_node: gpu.render_node,
                card_node: Some(path.to_path_buf()),
                plane_formats: planes.as_ref().map_or_else(Vec::new, |p| p.formats.clone()),
                max_bpc,
                hdr_metadata,
                video_planes: planes.is_some(),
            },
            vrr_on: false,
            hdr: None,
            sdr_bpc: None,
            hdr_blob: None,
            planes,
            primary,
            scaled: false,
            no_scaling: None,
            in_planes: false,
            ui_bufs: None,
            ui_front: 0,
            ui_on: false,
            ui_gpu_front: None,
            retired: Vec::new(),
            gpu_fbs: Vec::new(),
            gpu_front: None,
            released: Vec::new(),
            dumb_stale: false,
        })
    }

    pub fn present_mode(&self) -> Present {
        self.present
    }

    pub fn size(&self) -> (u32, u32) {
        (self.info.mode.width, self.info.mode.height)
    }

    /// Pixels per row of the back buffer (pitch / 4).
    pub fn stride(&self) -> usize {
        use drm::buffer::Buffer;
        self.buffers[self.back].pitch() as usize / 4
    }

    /// The HDR signal the TV gets (None: SDR). While it is on, the buffers
    /// are XRGB2101010 in that signal; [`Self::sdr_in_hdr`] converts SDR
    /// pixels for them.
    pub fn hdr(&self) -> Option<Eotf> {
        self.hdr.as_ref().map(|h| h.eotf)
    }

    pub fn sdr_in_hdr(&self) -> Option<&SdrInHdr> {
        self.hdr.as_ref()
    }
}

/// The connected output to take over.
fn pick_connector(
    card: &Card,
    res: &drm::control::ResourceHandles,
    policy: &DisplayPolicy,
) -> io::Result<connector::Info> {
    // Connected outputs the policy allows, most preferred first; the
    // first one offering a UI mode the policy accepts wins.
    let mut candidates: Vec<(usize, connector::Info)> = res
        .connectors()
        .iter()
        .filter_map(|&h| card.get_connector(h, true).ok())
        .filter(|c| c.state() == connector::State::Connected)
        .filter_map(|c| policy.output_rank(c.interface().as_str()).map(|r| (r, c)))
        .collect();
    candidates.sort_by_key(|(rank, c)| (*rank, c.interface_id()));
    let candidates: Vec<connector::Info> = candidates.into_iter().map(|(_, c)| c).collect();
    candidates
        .iter()
        .find(|c| {
            let offered: Vec<Mode> = c.modes().iter().filter(|m| usable(m)).map(to_mode).collect();
            let native = preferred_panel(c.modes());
            let ok = modes::choose_auto_ui_mode(policy, &offered, None, native).is_some();
            if !ok {
                log::warn!(
                    "display: {}-{} skipped: none of its {} modes matches the UI policy",
                    c.interface().as_str(),
                    c.interface_id(),
                    offered.len()
                );
            }
            ok
        })
        // None offers one (a laptop's panel alone): the most preferred
        // one, at its own mode (modes::auto_or_native).
        .or_else(|| candidates.iter().find(|c| c.modes().iter().any(usable)))
        .cloned()
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no connected output that display-modes.toml allows")
        })
}

/// The mode to start in, and the one the policy picks on its own (Auto):
/// the user's preferred size and refresh rate if the TV offers them, else
/// Auto. The firmware's timing is kept when it is that mode.
fn choose_start_mode(
    policy: &DisplayPolicy,
    conn: &connector::Info,
    offered: &[Mode],
    usable_modes: &[drm::control::Mode],
    current_mode: Option<drm::control::Mode>,
    preferred_size: Option<(u32, u32)>,
    preferred_hz: Option<f64>,
) -> io::Result<(Mode, drm::control::Mode)> {
    let firmware = current_mode.as_ref().map(to_mode);
    let native = preferred_panel(usable_modes);
    let auto = match modes::choose_auto_ui_mode(policy, offered, firmware, native) {
        Some(m) => m,
        None => {
            let m = modes::native_mode(offered)
                .ok_or_else(|| io::Error::other("display offers no usable mode"))?;
            log::warn!(
                "display: {}-{} offers no mode in display-modes.toml `ui`; using its own, {}",
                conn.interface().as_str(),
                conn.interface_id(),
                m.label()
            );
            m
        }
    };
    let wanted =
        modes::apply_preferences(offered, auto, preferred_size, preferred_hz).unwrap_or(auto);
    if let Some((w, h)) = preferred_size.filter(|&s| s != wanted.size()) {
        log::warn!(
            "display: preferred {w}x{h} isn't offered; using {}",
            wanted.size_label()
        );
    }
    if let Some(hz) = preferred_hz
        .filter(|&hz| (wanted.refresh - hz).abs() >= matte_policy::UI_REFRESH_TOLERANCE_HZ)
    {
        log::warn!(
            "display: preferred {hz} Hz isn't offered at {}; using {}",
            wanted.size_label(),
            wanted.rate_label()
        );
    }
    let drm_mode = current_mode
        .filter(|m| to_mode(m) == wanted)
        .or_else(|| usable_modes.iter().find(|m| to_mode(m) == wanted).copied())
        .expect("chosen mode comes from the offered list");
    Ok((auto, drm_mode))
}

/// The CRTC driving `conn` now (firmware/boot state), else one its
/// encoders can drive.
fn pick_crtc(
    card: &Card,
    res: &drm::control::ResourceHandles,
    conn: &connector::Info,
    current_crtc: Option<crtc::Handle>,
) -> io::Result<crtc::Handle> {
    let crtc = match current_crtc {
        Some(c) => c,
        None => {
            // Pick a CRTC one of the connector's encoders can drive.
            let enc = conn
                .encoders()
                .iter()
                .filter_map(|&e| card.get_encoder(e).ok())
                .next()
                .ok_or_else(|| io::Error::other("connector has no encoder"))?;
            *res.filter_crtcs(enc.possible_crtcs())
                .first()
                .ok_or_else(|| io::Error::other("no usable CRTC"))?
        }
    };
    Ok(crtc)
}

impl Drop for KmsDisplay {
    fn drop(&mut self) {
        let _ = self.leave_planes();
        for (_, fb) in self.gpu_fbs.drain(..) {
            let _ = self.card.destroy_framebuffer(fb);
        }
        for (fb, db) in self.fbs.iter().zip(self.buffers.iter()) {
            let _ = self.card.destroy_framebuffer(*fb);
            let _ = self.card.destroy_dumb_buffer(*db);
        }
    }
}

fn find_prop<T: drm::control::ResourceHandle>(
    card: &Card,
    obj: T,
    name: &str,
) -> Option<drm::control::property::Handle> {
    let props = card.get_properties(obj).ok()?;
    let (handles, _) = props.as_props_and_values();
    handles.iter().copied().find(|h| {
        card.get_property(*h)
            .is_ok_and(|i| i.name().to_bytes() == name.as_bytes())
    })
}

fn prop_value<T: drm::control::ResourceHandle>(card: &Card, obj: T, name: &str) -> Option<u64> {
    let props = card.get_properties(obj).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles
        .iter()
        .zip(values)
        .find(|(h, _)| {
            card.get_property(**h)
                .is_ok_and(|i| i.name().to_bytes() == name.as_bytes())
        })
        .map(|(_, v)| *v)
}

/// The raw value of `value` in the enum property `name`.
fn enum_value<T: drm::control::ResourceHandle>(
    card: &Card,
    obj: T,
    name: &str,
    value: &str,
) -> Option<u64> {
    let prop = find_prop(card, obj, name)?;
    match card.get_property(prop).ok()?.value_type() {
        drm::control::property::ValueType::Enum(e) => e
            .values()
            .1
            .iter()
            .find(|v| v.name().to_bytes() == value.as_bytes())
            .map(|v| v.value()),
        _ => None,
    }
}

/// The upper bound of a range property.
fn prop_range_max<T: drm::control::ResourceHandle>(card: &Card, obj: T, name: &str) -> Option<u64> {
    let props = card.get_properties(obj).ok()?;
    let (handles, _) = props.as_props_and_values();
    let info = handles
        .iter()
        .filter_map(|h| card.get_property(*h).ok())
        .find(|i| i.name().to_bytes() == name.as_bytes())?;
    match info.value_type() {
        drm::control::property::ValueType::UnsignedRange(_, max) => Some(*max),
        _ => None,
    }
}

fn read_edid(card: &Card, conn: connector::Handle) -> Option<Edid> {
    let props = card.get_properties(conn).ok()?;
    let (handles, values) = props.as_props_and_values();
    for (h, v) in handles.iter().zip(values) {
        let info = card.get_property(*h).ok()?;
        if info.name().to_bytes() == b"EDID" && *v != 0 {
            let blob = card.get_property_blob(*v).ok()?;
            return match edid::parse(&blob) {
                Ok(e) => Some(e),
                Err(err) => {
                    log::warn!("display: unreadable EDID ({err:?})");
                    None
                }
            };
        }
    }
    None
}

/// The `/dev/dri/card*` whose connected outputs rank best in the policy's
/// `outputs` (laptops with two GPUs: the one the TV is plugged into).
pub fn find_card(policy: &DisplayPolicy) -> Option<std::path::PathBuf> {
    let mut cards: Vec<_> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("card"))
        })
        .collect();
    cards.sort();
    let best_rank = |p: &std::path::PathBuf| -> Option<usize> {
        let f = OpenOptions::new().read(true).write(true).open(p).ok()?;
        let card = Card(f);
        let res = card.resource_handles().ok()?;
        res.connectors()
            .iter()
            .filter_map(|&c| card.get_connector(c, false).ok())
            .filter(|i| i.state() == connector::State::Connected)
            .filter_map(|i| policy.output_rank(i.interface().as_str()))
            .min()
    };
    cards
        .into_iter()
        .filter_map(|p| best_rank(&p).map(|r| (r, p)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::buffers::{copy_into, in_formats_modifiers};
    use super::present::{flip_instant, monotonic_now};
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn in_formats_lists_a_formats_modifiers() {
        // Two formats (XR24, NV12), three modifiers: linear for both,
        // X-tiled for XR24 only, Y-tiled for NV12 only.
        let xr24 = u32::from_le_bytes(*b"XR24");
        let nv12 = u32::from_le_bytes(*b"NV12");
        let mut b = Vec::new();
        for v in [1u32, 0, 2, 24, 3, 32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&xr24.to_le_bytes());
        b.extend_from_slice(&nv12.to_le_bytes());
        for (mask, modifier) in [
            (0b11u64, 0u64),
            (0b01, 0x0100000000000001),
            (0b10, 0x0100000000000002),
        ] {
            b.extend_from_slice(&mask.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&modifier.to_le_bytes());
        }
        assert_eq!(in_formats_modifiers(&b, xr24), vec![0, 0x0100000000000001]);
        assert_eq!(in_formats_modifiers(&b, nv12), vec![0, 0x0100000000000002]);
        assert!(in_formats_modifiers(&b, 0x1234).is_empty());
        assert!(in_formats_modifiers(&b[..10], xr24).is_empty());
    }

    #[test]
    fn flip_time_comes_from_the_kernel_timestamp() {
        let now = Instant::now();
        let mono = Duration::from_secs(1000);
        // Flipped 7 ms before the event was read.
        assert_eq!(
            flip_instant(mono - Duration::from_millis(7), mono, now),
            now - Duration::from_millis(7)
        );
        // Nonsense timestamps: when the event was read.
        assert_eq!(flip_instant(Duration::ZERO, mono, now), now);
        assert_eq!(
            flip_instant(mono + Duration::from_millis(5), mono, now),
            now
        );
        assert_eq!(flip_instant(mono - Duration::from_secs(5), mono, now), now);
        // Same clock as Instant: a stamp taken now lands within a millisecond.
        let stamp = monotonic_now();
        let t = flip_instant(stamp, monotonic_now(), Instant::now());
        assert!(Instant::now().duration_since(t) < Duration::from_millis(5));
    }

    /// Two scanout buffers flipped every frame, a shadow frame changed in
    /// random rectangles: after every flip, the buffer on screen must equal
    /// the shadow exactly.
    #[test]
    fn flipped_buffers_always_show_the_whole_frame() {
        let (w, h, pitch) = (64u32, 48u32, 70usize); // pitch > width, like real buffers
        let mut shadow = vec![0u32; (w * h) as usize];
        let mut bufs = [
            vec![0u32; pitch * h as usize],
            vec![0u32; pitch * h as usize],
        ];
        let mut back = 1;
        let mut prev: Vec<(i32, i32, u32, u32)> = Vec::new();
        let mut seed = 0x2545F491u32;
        let mut rnd = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        for frame in 1..=500u32 {
            // Change one to three rectangles (some off the edge).
            let mut damage = Vec::new();
            for _ in 0..1 + rnd(3) {
                let (x, y) = (rnd(w + 8) as i32 - 4, rnd(h + 8) as i32 - 4);
                let (dw, dh) = (1 + rnd(20), 1 + rnd(20));
                for yy in y.max(0)..(y + dh as i32).min(h as i32) {
                    for xx in x.max(0)..(x + dw as i32).min(w as i32) {
                        shadow[(yy as u32 * w + xx as u32) as usize] = frame * 7919 + xx as u32;
                    }
                }
                damage.push((x, y, dw, dh));
            }
            let rects = copy_rects(&damage, &prev, w, h);
            copy_into(&mut bufs[back], pitch, &shadow, w as usize, &rects);
            prev = damage;
            // Flip: the back buffer is now on screen.
            let front = back;
            back ^= 1;
            for y in 0..h as usize {
                assert_eq!(
                    &bufs[front][y * pitch..y * pitch + w as usize],
                    &shadow[y * w as usize..(y + 1) * w as usize],
                    "frame {frame}, row {y}"
                );
            }
        }
    }

    #[test]
    fn without_last_frame_the_back_buffer_would_be_stale() {
        // The same scenario, forgetting last frame's damage, must fail:
        // proves the test above can catch the mistake.
        let (w, h) = (8u32, 1u32);
        let mut shadow = vec![0u32; 8];
        let mut bufs = [vec![0u32; 8], vec![0u32; 8]];
        shadow[0] = 1; // frame 1 changes pixel 0, drawn into buffer 1
        copy_into(
            &mut bufs[1],
            8,
            &shadow,
            8,
            &copy_rects(&[(0, 0, 1, 1)], &[], w, h),
        );
        shadow[7] = 2; // frame 2 changes pixel 7, drawn into buffer 0
        copy_into(
            &mut bufs[0],
            8,
            &shadow,
            8,
            &copy_rects(&[(7, 0, 1, 1)], &[], w, h),
        );
        assert_ne!(bufs[0], shadow, "buffer 0 misses frame 1's change");
    }
}
