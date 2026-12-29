//! What only system apps may ask.

use super::*;

/// What only system apps may ask (decision 0022). Tagged `call`: it
/// travels inside an `AppRequest`, whose tag is `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "kebab-case")]
pub enum SystemRequest {
    /// Send `Display`, `InputDevices` and `Apps` now and whenever they
    /// change.
    Subscribe,
    /// Run the menus at this resolution and refresh rate (`None`: Auto,
    /// the policy's choice), as Settings > Picture > Advanced offers them. The shell
    /// switches, asks the viewer to keep it (going back by itself if they
    /// can't answer) and saves it only if kept: `ModeResult` says how it
    /// went.
    SetUiMode {
        resolution: Option<(u32, u32)>,
        refresh_hz: Option<f64>,
    },
    /// Open the power menu (Sleep, Restart, Power off) with `focus`
    /// focused: the viewer confirms there.
    PowerMenu { focus: PowerAction },
    /// An app was installed, updated or removed (the App Store): read the
    /// apps' folders again. Home, All apps and the `Apps` news follow.
    ReloadApps,
    /// Open app `id` at its start screen, over this one (Back comes back
    /// here), as Home would: the App Store's Open.
    OpenApp { id: String },
    /// Live TV (decision 0034): play `channel` with the system player.
    /// Channel up and down go through `zap`, in its order (the list the
    /// viewer tuned from); `channel` should be in it. `PlaybackEnded`
    /// says when it stops, its `url` the `tv://` URI of the channel last
    /// watched.
    Watch {
        channel: ChannelRef,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        zap: Vec<ChannelRef>,
    },
    /// Mark a channel as a favourite, or not.
    SetFavourite {
        channel: ChannelRef,
        favourite: bool,
    },
    /// Ask the channel providers whose lineup or guide is getting old to
    /// publish them again, one after the other, without a screen.
    RefreshLive,
    /// Play `channel` muted in `rect` of the app's stage (1920x1080), over
    /// what the app draws, while the app is on screen and nothing else
    /// plays (`None`: no preview). Live TV's guide.
    Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<ChannelRef>,
        rect: Rect,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerAction {
    Sleep,
    Restart,
    PowerOff,
}

/// Tagged `news`: it travels inside an `AppEvent`, whose tag is `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "news", rename_all = "kebab-case")]
pub enum SystemEvent {
    /// The output the shell drives; `None` when it owns none (a desktop
    /// window).
    Display { display: Option<DisplayInfo> },
    /// Remotes, keyboards and controllers the shell reads; `None` where
    /// keys come from a window or a script instead.
    InputDevices {
        devices: Option<Vec<InputDeviceInfo>>,
    },
    /// Every app the system knows.
    Apps { apps: Vec<AppInfo> },
    /// How `SetUiMode` went: `kept` if the viewer kept it; `message` says
    /// what happened, for a toast.
    ModeResult { kept: bool, message: String },
    /// Live TV: what the channel providers published, the favourites or
    /// the channels watched changed (read them with `matte_live::Store`);
    /// `refreshing`, the providers publishing again right now.
    LiveTv {
        revision: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refreshing: Vec<String>,
    },
}

/// A display mode on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireMode {
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
}

/// The output, as Settings shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub connector: String,
    pub tv_name: Option<String>,
    pub mode: WireMode,
    pub ui_mode: WireMode,
    pub auto_mode: WireMode,
    pub offered: Vec<WireMode>,
    pub native: Option<(u32, u32)>,
    pub hdr_pq: bool,
    pub hdr_hlg: bool,
    pub tv_vrr: Option<(f64, f64)>,
    pub vrr_capable: bool,
    /// The TV's EDID as read, for the app to parse.
    pub edid: Option<Vec<u8>>,
    pub driver: String,
    pub max_bpc: Option<(u64, u64)>,
    pub hdr_metadata: bool,
    pub video_planes: bool,
    /// What draws the UI (decision 0044): "GPU · <its OpenGL>", or "CPU"
    /// and why the GPU doesn't.
    #[serde(default)]
    pub ui_renderer: String,
    /// The size the UI is drawn at, before it is scaled to the mode's.
    #[serde(default)]
    pub ui_size: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceInfo {
    /// Its stable key (`matte_input::InputDevice::key`), the key of its
    /// keyboard layout in the settings.
    #[serde(default)]
    pub key: String,
    pub name: String,
    /// "keyboard", "gamepad" or "remote".
    pub kind: String,
    /// "usb", "bluetooth", "built-in", "virtual" or "other".
    pub bus: String,
}

/// An app as Settings > System > Apps lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    /// Built into the system, or installed (and from where).
    pub source: AppSource,
    /// The folder its manifest is in.
    pub dir: String,
    /// Its icon: a square picture (absolute path), if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// It accepts the `launch` intent: it has an icon on Home and in the
    /// Apps tab.
    pub launcher: bool,
    /// The URIs its `uri` intent accepts, as written in its manifest
    /// ("file", "tmdb://movie").
    pub uris: Vec<String>,
    /// The URI patterns it is the one to open (others may handle them too).
    pub default_for: Vec<String>,
    pub running: bool,
    /// Channels it shows on Home.
    pub channels: usize,
    /// It is a channel provider (its manifest `provides` "live-tv").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live_tv: bool,
    /// Live channels it published.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub live_channels: usize,
    /// What's wrong with its manifest, if it couldn't be loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(crate) fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppSource {
    /// Part of the system image (`/usr/share/matte/apps`).
    System,
    /// Installed by appd from a signed OCI artifact, run in its sandbox
    /// (`/data/appd/apps`, decisions 0035 to 0038).
    Sandboxed,
}
