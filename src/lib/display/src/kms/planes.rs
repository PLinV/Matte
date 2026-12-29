//! Video on a display plane (decision 0017).
//!
//! The player's frames, decoded on the GPU, are shown as they are: each
//! decoder surface, a DMA-BUF, becomes a framebuffer once, and goes on the
//! video plane (the primary plane when it takes YCbCr, else an overlay:
//! decision 0044), which scales it and converts it from YCbCr. The UI goes
//! on a plane above it, with its own alpha. One atomic commit per refresh changes both together.
//! Nothing of the picture passes through the CPU.

use super::{enum_value, find_prop, prop_value, Card};
use drm::buffer::Handle as BufferHandle;
use drm::control::{
    atomic::AtomicModeReq, crtc, framebuffer, plane, property, Device as ControlDevice, FbCmd2Flags,
};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};

const NV12: u32 = u32::from_le_bytes(*b"NV12");
const ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
/// DRM_FORMAT_MOD_INVALID: the buffer's layout is implicit.
pub(super) const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// The properties a plane is driven with.
struct PlaneProps {
    fb_id: property::Handle,
    crtc_id: property::Handle,
    src: [property::Handle; 4],
    crtc_rect: [property::Handle; 4],
    /// COLOR_ENCODING and its values for BT.601, BT.709, BT.2020.
    encoding: Option<(property::Handle, [Option<u64>; 3])>,
    /// COLOR_RANGE and its values for limited, full.
    range: Option<(property::Handle, [Option<u64>; 2])>,
    /// IN_FENCE_FD: the fence the display waits on before it reads the
    /// plane's new buffer (explicit sync).
    in_fence: Option<property::Handle>,
}

impl PlaneProps {
    fn read(card: &Card, p: plane::Handle) -> Option<Self> {
        let get = |n: &str| find_prop(card, p, n);
        let encoding = get("COLOR_ENCODING").map(|h| {
            (
                h,
                [
                    "ITU-R BT.601 YCbCr",
                    "ITU-R BT.709 YCbCr",
                    "ITU-R BT.2020 YCbCr",
                ]
                .map(|v| enum_value(card, p, "COLOR_ENCODING", v)),
            )
        });
        let range = get("COLOR_RANGE").map(|h| {
            (
                h,
                ["YCbCr limited range", "YCbCr full range"]
                    .map(|v| enum_value(card, p, "COLOR_RANGE", v)),
            )
        });
        Some(Self {
            in_fence: get("IN_FENCE_FD"),
            fb_id: get("FB_ID")?,
            crtc_id: get("CRTC_ID")?,
            src: [get("SRC_X")?, get("SRC_Y")?, get("SRC_W")?, get("SRC_H")?],
            crtc_rect: [
                get("CRTC_X")?,
                get("CRTC_Y")?,
                get("CRTC_W")?,
                get("CRTC_H")?,
            ],
            encoding,
            range,
        })
    }
}

/// The planes video playback uses on our CRTC.
pub(super) struct Planes {
    /// The primary plane: the UI alone outside playback.
    primary: plane::Handle,
    pp: PlaneProps,
    pub(super) video: plane::Handle,
    vp: PlaneProps,
    /// DRM fourccs accepted by the video plane.
    pub(super) formats: Vec<u32>,
    pub(super) ui: plane::Handle,
    up: PlaneProps,
    /// The zpos of the video and UI planes, when they must be set to put
    /// the UI above (both mutable).
    zpos: Option<(property::Handle, u64, property::Handle, u64)>,
}

/// What the choice needs to know of a plane.
#[derive(Debug, Clone)]
struct PlaneDesc {
    primary: bool,
    overlay: bool,
    formats: Vec<u32>,
    /// zpos: its value, whether it can be set, and its range.
    zpos: Option<Zpos>,
}

#[derive(Debug, Clone, Copy)]
struct Zpos {
    value: u64,
    mutable: bool,
    range: (u64, u64),
}

/// The chosen planes, as indexes of the list: video, UI, and the zpos to
/// set on each if the UI is only above once they are set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Choice {
    video: usize,
    ui: usize,
    zpos: Option<(u64, u64)>,
}

/// `upper` is drawn above `lower` as they are. Without zpos, the primary
/// plane is the bottom one; two overlays without zpos are taken as stacked
/// in the right order (the atomic test says otherwise).
fn above(upper: &PlaneDesc, lower: &PlaneDesc) -> bool {
    match (upper.zpos, lower.zpos) {
        (Some(u), Some(l)) => u.value > l.value,
        _ if upper.primary => false,
        _ => true,
    }
}

/// Video on a plane taking YCbCr (NV12), the UI on one taking ARGB8888 above
/// it. The video plane is the primary when it can be (the UI then needs one
/// overlay), else the lowest overlay that can; the UI plane the lowest one
/// above it, or one whose zpos can be set so.
fn choose(planes: &[PlaneDesc]) -> Option<Choice> {
    let z = |p: &PlaneDesc| p.zpos.map_or(0, |z| z.value);
    let mut video: Vec<usize> = (0..planes.len())
        .filter(|&i| (planes[i].primary || planes[i].overlay) && planes[i].formats.contains(&NV12))
        .collect();
    video.sort_by_key(|&i| (!planes[i].primary, z(&planes[i]), i));
    let mut ui: Vec<usize> = (0..planes.len())
        .filter(|&i| {
            (planes[i].primary || planes[i].overlay) && planes[i].formats.contains(&ARGB8888)
        })
        .collect();
    ui.sort_by_key(|&i| (z(&planes[i]), i));
    for &v in &video {
        let vd = &planes[v];
        for &u in ui.iter().filter(|&&u| u != v) {
            let ud = &planes[u];
            if above(ud, vd) {
                return Some(Choice {
                    video: v,
                    ui: u,
                    zpos: None,
                });
            }
        }
        // None is above as things are: one whose zpos can be set.
        for &u in ui.iter().filter(|&&u| u != v) {
            if let (Some(vz), Some(uz)) = (vd.zpos, planes[u].zpos) {
                if !(vz.mutable && uz.mutable) {
                    continue;
                }
                let vset = vz.range.0;
                let uset = (vset + 1).max(uz.range.0);
                if uset <= uz.range.1 {
                    return Some(Choice {
                        video: v,
                        ui: u,
                        zpos: Some((vset, uset)),
                    });
                }
            }
        }
    }
    None
}

fn describe(card: &Card, h: plane::Handle, info: &plane::Info) -> PlaneDesc {
    let kind = |name: &str| {
        let v = prop_value(card, h, "type");
        v.is_some() && v == enum_value(card, h, "type", name)
    };
    let zpos = find_prop(card, h, "zpos").and_then(|p| {
        let i = card.get_property(p).ok()?;
        let range = match i.value_type() {
            property::ValueType::UnsignedRange(a, b) => (*a, *b),
            _ => (0, u64::MAX),
        };
        Some(Zpos {
            value: prop_value(card, h, "zpos")?,
            mutable: i.mutable(),
            range,
        })
    });
    PlaneDesc {
        primary: kind("Primary"),
        overlay: kind("Overlay"),
        formats: info.formats().to_vec(),
        zpos,
    }
}

/// The planes for video and UI on `crtc` (see `choose`). Needs the atomic
/// API (asked for here). None if the driver has no such pair.
pub(super) fn find(card: &Card, crtc: crtc::Handle) -> Option<Planes> {
    use drm::ClientCapability;
    use drm::Device;
    if let Err(e) = card.set_client_capability(ClientCapability::Atomic, true) {
        log::info!("display: no atomic modesetting ({e}): video is composed by the CPU");
        return None;
    }
    let res = card.resource_handles().ok()?;
    let ours: Vec<(plane::Handle, PlaneDesc)> = card
        .plane_handles()
        .ok()?
        .into_iter()
        .filter_map(|h| card.get_plane(h).ok().map(|i| (h, i)))
        .filter(|(_, i)| res.filter_crtcs(i.possible_crtcs()).contains(&crtc))
        .map(|(h, i)| (h, describe(card, h, &i)))
        .collect();
    let descs: Vec<PlaneDesc> = ours.iter().map(|(_, d)| d.clone()).collect();
    let primary = ours.iter().find(|(_, d)| d.primary)?.0;
    let Some(c) = choose(&descs) else {
        log::info!(
            "display: no plane for YCbCr video under one for the UI ({} planes): video is composed",
            ours.len()
        );
        return None;
    };
    let (video, ui) = (ours[c.video].0, ours[c.ui].0);
    let zpos = match c.zpos {
        Some((v, u)) => Some((
            find_prop(card, video, "zpos")?,
            v,
            find_prop(card, ui, "zpos")?,
            u,
        )),
        None => None,
    };
    let planes = Planes {
        primary,
        pp: PlaneProps::read(card, primary)?,
        video,
        vp: PlaneProps::read(card, video)?,
        formats: ours[c.video].1.formats.clone(),
        ui,
        up: PlaneProps::read(card, ui)?,
        zpos,
    };
    log::info!(
        "display: video plane {}{}, UI plane {} above it{}",
        u32::from(video),
        if video == primary { " (primary)" } else { "" },
        u32::from(ui),
        if zpos.is_some() { " (zpos set)" } else { "" }
    );
    Some(planes)
}

/// The primary plane, driven by atomic commits to show a buffer the GPU
/// drew with the fence its drawing ends with (explicit sync, decision
/// 0044), or one of another size, which the display scales.
pub(super) struct Primary {
    plane: plane::Handle,
    pp: PlaneProps,
    in_fence: property::Handle,
}

impl Primary {
    /// A commit putting `fb` on the plane once `fence` signals; the rest of
    /// the plane (size, place, CRTC) as it is.
    pub(super) fn flip(&self, fb: framebuffer::Handle, fence: BorrowedFd<'_>) -> AtomicModeReq {
        use std::os::fd::AsRawFd;
        let mut req = AtomicModeReq::new();
        req.add_property(
            self.plane,
            self.pp.fb_id,
            property::Value::Framebuffer(Some(fb)),
        );
        req.add_raw_property(
            self.plane.into(),
            self.in_fence,
            fence.as_raw_fd() as i64 as u64,
        );
        req
    }

    /// A commit putting the whole of `fb` (`from` its size) on the whole
    /// screen (`to`), scaled by the display if they differ, once `fence`
    /// signals, if given.
    pub(super) fn fit(
        &self,
        crtc: crtc::Handle,
        fb: framebuffer::Handle,
        from: (u32, u32),
        to: (u32, u32),
        fence: Option<BorrowedFd<'_>>,
    ) -> AtomicModeReq {
        use std::os::fd::AsRawFd;
        let mut req = AtomicModeReq::new();
        set_plane(
            &mut req,
            self.plane,
            &self.pp,
            Some((fb, crtc, [0, 0, from.0, from.1], (0, 0, to.0, to.1))),
        );
        if let Some(f) = fence {
            req.add_raw_property(self.plane.into(), self.in_fence, f.as_raw_fd() as i64 as u64);
        }
        req
    }
}

/// The primary plane of `crtc` for [`Primary::flip`], if the driver has the
/// atomic API and takes fences on it.
pub(super) fn primary(card: &Card, crtc: crtc::Handle) -> Option<Primary> {
    use drm::ClientCapability;
    use drm::Device;
    card.set_client_capability(ClientCapability::Atomic, true)
        .ok()?;
    let res = card.resource_handles().ok()?;
    card.plane_handles()
        .ok()?
        .into_iter()
        .filter(|&h| {
            card.get_plane(h)
                .is_ok_and(|i| res.filter_crtcs(i.possible_crtcs()).contains(&crtc))
        })
        .filter(|&h| {
            let v = prop_value(card, h, "type");
            v.is_some() && v == enum_value(card, h, "type", "Primary")
        })
        .find_map(|h| {
            let pp = PlaneProps::read(card, h)?;
            Some(Primary {
                plane: h,
                in_fence: pp.in_fence?,
                pp,
            })
        })
}

/// A DMA-BUF's layout, as the player's decoder made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dmabuf {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub offsets: [u32; 4],
    pub pitches: [u32; 4],
}

/// A decoder surface as a framebuffer. The framebuffer keeps the memory
/// alive for the display even after the player let go.
#[derive(Debug)]
pub struct VideoFb {
    pub(super) fb: framebuffer::Handle,
}

impl VideoFb {
    pub fn handle(&self) -> framebuffer::Handle {
        self.fb
    }
}

/// A framebuffer of the DMA-BUFs `fds` (one per plane of `d`, planes of
/// one buffer giving the same buffer). By its fourcc as it is: the
/// Raspberry Pis' 10-bit frames are P030 (in Broadcom's SAND layout,
/// decision 0045), which drm-fourcc doesn't name.
pub(super) fn import(card: &Card, fds: &[BorrowedFd<'_>], d: &Dmabuf) -> io::Result<VideoFb> {
    let n = d.planes as usize;
    if n == 0 || n > 4 || fds.len() < n {
        return Err(io::Error::other("bad plane count"));
    }
    let mut gem = [None; 4];
    let mut result = Ok(());
    for (g, fd) in gem.iter_mut().zip(fds).take(n) {
        // The same buffer twice gives the same handle.
        match card.prime_fd_to_buffer(*fd) {
            Ok(h) => *g = Some(h),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    let fb = result.and_then(|()| {
        let with_modifier = d.modifier != MOD_INVALID;
        let handles = gem.map(|h| h.map_or(0, u32::from));
        let modifier = std::array::from_fn(|i| {
            if with_modifier && i < n {
                d.modifier
            } else {
                0
            }
        });
        let cmd = drm_ffi::mode::add_fb2(
            card.as_fd(),
            d.width,
            d.height,
            d.fourcc,
            &handles,
            &d.pitches,
            &d.offsets,
            &modifier,
            if with_modifier {
                FbCmd2Flags::MODIFIERS.bits()
            } else {
                0
            },
        )?;
        drm::control::from_u32::<framebuffer::Handle>(cmd.fb_id)
            .ok_or_else(|| io::Error::other("the driver gave framebuffer 0"))
    });
    // The framebuffer holds the memory now. The handles go at once (each
    // once): a buffer imported twice gets the same handle, which closing
    // later for one framebuffer would take from the other.
    let mut closed: Vec<BufferHandle> = Vec::new();
    for h in gem.into_iter().flatten() {
        if !closed.contains(&h) {
            let _ = card.close_buffer(h);
            closed.push(h);
        }
    }
    Ok(VideoFb { fb: fb? })
}

pub(super) fn release(card: &Card, f: VideoFb) {
    let _ = card.destroy_framebuffer(f.fb);
}

/// Where a frame goes: the picture (x, y, w, h) of `fb`, onto (x, y, w, h)
/// of the screen; its YCbCr matrix (0 BT.601, 1 BT.709, 2 BT.2020) and range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub fb: framebuffer::Handle,
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    pub encoding: u8,
    pub full_range: bool,
}

/// A plane's content: framebuffer, CRTC, source and screen rectangles.
type PlaneSetup = (
    framebuffer::Handle,
    crtc::Handle,
    [u32; 4],
    (i32, i32, u32, u32),
);

fn set_plane(req: &mut AtomicModeReq, p: plane::Handle, pp: &PlaneProps, on: Option<PlaneSetup>) {
    use property::Value;
    match on {
        Some((fb, crtc, src, dst)) => {
            req.add_property(p, pp.fb_id, Value::Framebuffer(Some(fb)));
            req.add_property(p, pp.crtc_id, Value::CRTC(Some(crtc)));
            for (h, v) in pp.src.iter().zip(src) {
                // 16.16 fixed point.
                req.add_property(p, *h, Value::UnsignedRange((v as u64) << 16));
            }
            let rect = [dst.0 as i64, dst.1 as i64, dst.2 as i64, dst.3 as i64];
            for (i, (h, v)) in pp.crtc_rect.iter().zip(rect).enumerate() {
                req.add_property(
                    p,
                    *h,
                    if i < 2 {
                        Value::SignedRange(v)
                    } else {
                        Value::UnsignedRange(v as u64)
                    },
                );
            }
        }
        None => {
            req.add_property(p, pp.fb_id, Value::Framebuffer(None));
            req.add_property(p, pp.crtc_id, Value::CRTC(None));
        }
    }
}

impl Planes {
    /// Whether the UI plane takes a fence (IN_FENCE_FD).
    pub(super) fn ui_takes_fence(&self) -> bool {
        self.up.in_fence.is_some()
    }

    /// A commit showing `video` with the UI framebuffer `ui` (full screen,
    /// `size`) over it, or no UI; the display waits for `ui_fence` (the
    /// GPU drawing it) first, if given. The primary plane, if neither, is
    /// off.
    pub(super) fn request(
        &self,
        crtc: crtc::Handle,
        size: (u32, u32),
        video: &Placement,
        ui: Option<framebuffer::Handle>,
        ui_fence: Option<BorrowedFd<'_>>,
    ) -> AtomicModeReq {
        let mut req = AtomicModeReq::new();
        if self.primary != self.video && self.primary != self.ui {
            set_plane(&mut req, self.primary, &self.pp, None);
        }
        set_plane(
            &mut req,
            self.video,
            &self.vp,
            Some((video.fb, crtc, video.src, video.dst)),
        );
        if let Some((h, values)) = &self.vp.encoding {
            if let Some(v) = values[video.encoding.min(2) as usize] {
                req.add_raw_property(self.video.into(), *h, v);
            }
        }
        if let Some((h, values)) = &self.vp.range {
            if let Some(v) = values[video.full_range as usize] {
                req.add_raw_property(self.video.into(), *h, v);
            }
        }
        if let Some((vh, v, uh, u)) = self.zpos {
            req.add_raw_property(self.video.into(), vh, v);
            req.add_raw_property(self.ui.into(), uh, u);
        }
        let full = [0, 0, size.0, size.1];
        set_plane(
            &mut req,
            self.ui,
            &self.up,
            ui.map(|fb| (fb, crtc, full, (0, 0, size.0, size.1))),
        );
        if let (Some(_), Some(f), Some(h)) = (ui, ui_fence, self.up.in_fence) {
            use std::os::fd::AsRawFd;
            req.add_raw_property(self.ui.into(), h, f.as_raw_fd() as i64 as u64);
        }
        req
    }

    /// A commit putting the UI back on the primary plane alone (`fb`, full
    /// screen), the others off: how the screen is outside playback.
    pub(super) fn request_ui_only(
        &self,
        crtc: crtc::Handle,
        size: (u32, u32),
        fb: framebuffer::Handle,
    ) -> AtomicModeReq {
        let mut req = AtomicModeReq::new();
        let full = [0, 0, size.0, size.1];
        set_plane(
            &mut req,
            self.primary,
            &self.pp,
            Some((fb, crtc, full, (0, 0, size.0, size.1))),
        );
        for (p, pp) in [(self.video, &self.vp), (self.ui, &self.up)] {
            if p != self.primary {
                set_plane(&mut req, p, pp, None);
            }
        }
        req
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

    fn plane(primary: bool, formats: &[u32], zpos: Option<(u64, bool)>) -> PlaneDesc {
        PlaneDesc {
            primary,
            overlay: !primary,
            formats: formats.to_vec(),
            zpos: zpos.map(|(value, mutable)| Zpos {
                value,
                mutable,
                range: (0, 7),
            }),
        }
    }

    #[test]
    fn nv12_on_the_primary_goes_under_an_overlay() {
        // Intel: every plane takes NV12; video on the primary.
        let planes = [
            plane(true, &[XRGB8888, ARGB8888, NV12], Some((0, false))),
            plane(false, &[XRGB8888, ARGB8888, NV12], Some((1, false))),
            plane(false, &[XRGB8888, ARGB8888, NV12], Some((2, false))),
        ];
        assert_eq!(
            choose(&planes),
            Some(Choice {
                video: 0,
                ui: 1,
                zpos: None
            })
        );
    }

    #[test]
    fn nv12_on_an_overlay_only_with_another_overlay_above() {
        let planes = [
            plane(true, &[XRGB8888, ARGB8888], Some((0, false))),
            plane(false, &[ARGB8888, NV12], Some((1, false))),
            plane(false, &[ARGB8888], Some((2, false))),
        ];
        assert_eq!(
            choose(&planes),
            Some(Choice {
                video: 1,
                ui: 2,
                zpos: None
            })
        );
    }

    #[test]
    fn nv12_on_the_only_overlay_above_the_primary_is_no_use() {
        // AMD-like: the UI can't go under the video.
        let planes = [
            plane(true, &[XRGB8888, ARGB8888], Some((2, false))),
            plane(false, &[ARGB8888, NV12], Some((3, false))),
        ];
        assert_eq!(choose(&planes), None);
    }

    #[test]
    fn a_mutable_zpos_puts_the_ui_above_the_video() {
        let planes = [
            plane(true, &[XRGB8888, ARGB8888], Some((0, true))),
            plane(false, &[ARGB8888, NV12], Some((1, true))),
        ];
        assert_eq!(
            choose(&planes),
            Some(Choice {
                video: 1,
                ui: 0,
                zpos: Some((0, 1))
            })
        );
    }

    #[test]
    fn without_zpos_the_primary_is_the_bottom() {
        let planes = [
            plane(true, &[XRGB8888, ARGB8888, NV12], None),
            plane(false, &[ARGB8888], None),
        ];
        assert_eq!(
            choose(&planes),
            Some(Choice {
                video: 0,
                ui: 1,
                zpos: None
            })
        );
        let planes = [plane(true, &[ARGB8888], None), plane(false, &[NV12], None)];
        assert_eq!(choose(&planes), None, "the primary can't be above");
    }

    #[test]
    fn no_plane_takes_ycbcr() {
        let planes = [
            plane(true, &[XRGB8888, ARGB8888], Some((0, false))),
            plane(false, &[ARGB8888], Some((1, false))),
        ];
        assert_eq!(choose(&planes), None);
    }
}
