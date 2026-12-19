//! Made-up devices and networks for headless screenshots
//! (`matte-settings --headless --script "tv net-demo ... shot:x.png"`): the
//! steps the SDK hands over (`App::on_script_step`).

use crate::{DisplayState, Settings, Update};
use matte_display::Mode;
use std::rc::Rc;

/// Run one of the demo steps; whether `step` is one.
pub fn step(s: &mut Settings, step: &str) -> bool {
    if matches!(step, "tv" | "tv-novrr" | "tv-basic") {
        s.display = Some(Rc::new(fake_tv(step)));
    } else if step == "apps-demo" {
        // The system's two apps, one installed (open, with a row on Home)
        // and a folder whose manifest is wrong.
        use matte_app::{AppInfo, AppSource};
        let app = |id: &str, name: &str, source, dir: &str, handles: &[&str]| AppInfo {
            id: id.into(),
            name: name.into(),
            version: "0.1.0".into(),
            source,
            dir: dir.into(),
            // The system's apps' own icons, from the source tree.
            icon: dir
                .strip_prefix("/usr/share/matte/apps/")
                .map(|a| format!("{}/../{a}/icon.png", env!("CARGO_MANIFEST_DIR"))),
            handles: handles.iter().map(|h| h.to_string()).collect(),
            default_for: vec![],
            running: false,
            channels: 0,
            live_tv: false,
            live_channels: 0,
            error: None,
        };
        s.apps = vec![
            AppInfo {
                default_for: vec!["file".into()],
                channels: 1,
                ..app(
                    "matte.files",
                    "Files",
                    AppSource::System,
                    "/usr/share/matte/apps/files",
                    &["file"],
                )
            },
            AppInfo {
                running: true,
                ..app(
                    "matte.settings",
                    "Settings",
                    AppSource::System,
                    "/usr/share/matte/apps/settings",
                    &["settings"],
                )
            },
            AppInfo {
                version: "2.3.1".into(),
                channels: 2,
                ..app(
                    "org.example.movies",
                    "Movies",
                    AppSource::Installed,
                    "/data/apps/movies",
                    &["tmdb://movie", "tmdb://show"],
                )
            },
            AppInfo {
                error: Some("id `My App`: lowercase letters, digits, dots and dashes only".into()),
                ..app("", "myapp", AppSource::Installed, "/data/apps/myapp", &[])
            },
        ];
    } else if step == "audio-demo" {
        // An AV receiver on HDMI and a USB headset, the headset in use.
        use matte_ipc::*;
        let fmts = |v: &[&str]| v.iter().map(|f| f.to_string()).collect::<Vec<_>>();
        let out = |id: &str, name: &str, kind, pass: &[&str], ch, pcm: &str| AudioOutput {
            id: id.into(),
            name: name.into(),
            kind,
            connected: true,
            supported_passthrough: fmts(pass),
            passthrough: fmts(pass),
            max_pcm_channels: ch,
            device_max_channels: ch,
            delay_ms: 0,
            pcm: Some(pcm.into()),
            pcm_rates: vec![44100, 48000],
            pcm_bits: vec![16],
            pcm_channels: vec![2],
            pcm_rate: None,
            pcm_sample_bits: None,
            volume_percent: pass.is_empty().then_some(50),
            details: AudioDetails::default(),
            codec: None,
            codecs: vec![],
        };
        let f = |name: &str, channels, rates: &[u32], bits: &[u32], max_kbps| AudioFormatCaps {
            name: name.into(),
            channels,
            rates: rates.to_vec(),
            bits: bits.to_vec(),
            max_kbps,
        };
        let avr = AudioDetails {
            connection: "HDMI".into(),
            card: "HDA Intel PCH".into(),
            chip: Some("Intel Kabylake HDMI".into()),
            formats: vec![
                f(
                    "LPCM",
                    8,
                    &[32000, 44100, 48000, 88200, 96000, 176400, 192000],
                    &[16, 20, 24],
                    None,
                ),
                f("AC-3", 8, &[32000, 44100, 48000], &[], Some(640)),
                f("E-AC-3", 8, &[44100, 48000], &[], None),
                f("Dolby TrueHD", 8, &[48000, 96000, 192000], &[], None),
                f("DTS-HD", 8, &[48000, 96000, 192000], &[], None),
            ],
            speakers: ["FL/FR", "LFE", "FC", "RL/RR", "RLC/RRC"]
                .map(String::from)
                .to_vec(),
            latency_ms: Some(20),
            sample_formats: vec![],
        };
        let headset = AudioDetails {
            connection: "USB".into(),
            card: "Logitech USB Headset".into(),
            chip: Some("USB 046d:0a44".into()),
            formats: vec![f("LPCM", 2, &[44100, 48000], &[16], None)],
            speakers: vec![],
            latency_ms: None,
            sample_formats: vec!["S16_LE".into()],
        };
        let status = AudioStatus {
            outputs: vec![
                AudioOutput {
                    details: avr,
                    pcm_rates: vec![44100, 48000, 88200, 96000],
                    pcm_bits: vec![16, 24],
                    pcm_channels: vec![2, 6, 8],
                    ..out(
                        "hdmi:110c2f00:AVR-X2800H",
                        "AVR-X2800H",
                        OutputKind::Hdmi,
                        &["ac3", "eac3", "truehd", "dtshd-ma"],
                        8,
                        "hw:0,3",
                    )
                },
                AudioOutput {
                    details: headset,
                    ..out(
                        "usb:046d:0a44:Logitech USB Headset",
                        "Logitech USB Headset",
                        OutputKind::Usb,
                        &[],
                        2,
                        "hw:1,0",
                    )
                },
                AudioOutput {
                    details: AudioDetails {
                        connection: "Bluetooth".into(),
                        card: "bluez-alsa".into(),
                        chip: Some("A2DP · AAC".into()),
                        formats: vec![f("AAC", 2, &[48000], &[16], None)],
                        ..Default::default()
                    },
                    codec: Some("AAC".into()),
                    codecs: vec!["LDAC".into(), "aptX".into(), "AAC".into(), "SBC".into()],
                    ..out(
                        "bt:AC:80:0A:00:00:02:WH-1000XM4",
                        "WH-1000XM4",
                        OutputKind::Bluetooth,
                        &[],
                        2,
                        "bluealsa:DEV=AC:80:0A:00:00:02,PROFILE=a2dp",
                    )
                },
            ],
            active: Some("usb:046d:0a44:Logitech USB Headset".into()),
            volume_method: Some(VolumeMethod::Software),
        };
        s.update(Update::Audio(Some(status)));
    } else if step == "bt-demo" {
        // A paired Xbox controller (connected) and headphones (off),
        // and what a scan found, a keyboard waiting for its code.
        use matte_ipc::*;
        let dev =
            |address: &str, name: &str, kind, paired, connected, rssi, battery, audio| BtDevice {
                address: address.into(),
                name: name.into(),
                kind,
                paired,
                connected,
                busy: false,
                rssi,
                battery,
                audio,
                profiles: if audio {
                    vec![BtProfile::Audio, BtProfile::Calls, BtProfile::Remote]
                } else {
                    vec![]
                },
            };
        let status = BtStatus {
            adapter: Some(BtAdapter {
                name: "Matte".into(),
                address: "8C:F8:C5:12:34:56".into(),
                powered: true,
                discovering: true,
            }),
            devices: vec![
                dev(
                    "98:7A:14:00:00:01",
                    "Xbox Wireless Controller",
                    BtDeviceKind::Controller,
                    true,
                    true,
                    None,
                    Some(80),
                    false,
                ),
                dev(
                    "AC:80:0A:00:00:02",
                    "WH-1000XM4",
                    BtDeviceKind::Headphones,
                    true,
                    false,
                    None,
                    None,
                    true,
                ),
                dev(
                    "A0:5A:5E:00:00:03",
                    "DualSense Wireless Controller",
                    BtDeviceKind::Controller,
                    false,
                    false,
                    Some(-52),
                    None,
                    false,
                ),
                dev(
                    "F4:73:35:00:00:04",
                    "Keyboard K380",
                    BtDeviceKind::Keyboard,
                    false,
                    false,
                    Some(-60),
                    None,
                    false,
                ),
                dev(
                    "10:94:97:00:00:05",
                    "JBL Flip 6",
                    BtDeviceKind::Speaker,
                    false,
                    false,
                    Some(-78),
                    None,
                    true,
                ),
            ],
            prompt: Some(BtPrompt {
                address: "F4:73:35:00:00:04".into(),
                name: "Keyboard K380".into(),
                code: "482915".into(),
            }),
            last_error: None,
        };
        s.update(Update::Bt(Some(status)));
    } else if step == "bridge-demo" {
        // The debug bridge on (decision 0065): a shell open, two computers
        // allowed always. With net-demo before it, the box's address.
        use matte_ipc::*;
        let ago = |secs: i64| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
                - secs
        };
        let _ = s.store.update(|st| st.debug_bridge = true);
        s.update(Update::Bridge(Some(BridgeStatus {
            listening: true,
            port: 6574,
            error: None,
            fingerprint: "8C1D 44E0 A9F2 3B76".into(),
            asking: None,
            computers: vec![
                BridgeComputer {
                    name: "dev-laptop".into(),
                    fingerprint: "aa".into(),
                    last_seen: ago(120),
                },
                BridgeComputer {
                    name: "build-server".into(),
                    fingerprint: "bb".into(),
                    last_seen: ago(3 * 86_400),
                },
            ],
            sessions: vec![BridgeSession {
                name: "dev-laptop".into(),
                address: "192.168.1.42".into(),
                fingerprint: "aa".into(),
                since: ago(120),
            }],
        })));
    } else if step == "battery-demo" {
        s.update(Update::Batteries(matte_settings::batteries::demo()));
    } else if step == "net-demo" {
        // Ethernet and Wi-Fi both connected.
        use matte_ipc::*;
        let iface = |name: &str, kind, mac: &str, address: &str| Interface {
            name: name.into(),
            kind,
            mac: mac.into(),
            state: LinkState::Connected,
            ipv4: Some(Ipv4Config {
                address: address.into(),
                prefix_len: 24,
                gateway: Some("192.168.1.1".into()),
                dns: vec!["192.168.1.1".into()],
                lease_secs: 86_400,
            }),
            ipv6_dns: vec![],
            manual_dns: vec![],
        };
        // Wi-Fi from a box router that hands out several DNS servers, IPv6
        // ones too: a long DNS row.
        let mut wifi = iface("wlan0", LinkKind::Wifi, "02:00:00:00:00:00", "192.168.1.21");
        if let Some(c) = wifi.ipv4.as_mut() {
            c.dns = vec![
                "192.168.1.1".into(),
                "192.0.2.14".into(),
                "192.0.2.15".into(),
            ];
        }
        wifi.ipv6_dns = vec!["2001:db8:b90:a0:7604:46b0:4977:1".into()];
        let status = NetStatus {
            interfaces: vec![
                iface(
                    "eth0",
                    LinkKind::Ethernet,
                    "52:54:00:12:34:56",
                    "192.168.1.20",
                ),
                wifi,
            ],
            wifi: Some(WifiStatus {
                device: "wlan0".into(),
                enabled: true,
                state: WifiState::Connected {
                    ssid: "Living Room".into(),
                },
                scanning: false,
                networks: vec![
                    WifiNetwork {
                        ssid: "Living Room".into(),
                        security: WifiSecurity::Psk,
                        signal_dbm: -48,
                        known: true,
                        connected: true,
                    },
                    WifiNetwork {
                        ssid: "Neighbour 5G".into(),
                        security: WifiSecurity::Psk,
                        signal_dbm: -83,
                        known: false,
                        connected: false,
                    },
                ],
                last_error: None,
            }),
            vpn: None,
            clock: Some(ClockStatus {
                server: Some("time.cloudflare.com".into()),
                error: None,
            }),
        };
        s.update(Update::Net(Some(status)));
    } else if step == "ethernet-demo" {
        // On a cable, Wi-Fi in range but not joined (setup turns it off).
        use matte_ipc::*;
        let status = NetStatus {
            interfaces: vec![Interface {
                name: "eth0".into(),
                kind: LinkKind::Ethernet,
                mac: "52:54:00:12:34:56".into(),
                state: LinkState::Connected,
                ipv4: Some(Ipv4Config {
                    address: "192.168.1.20".into(),
                    prefix_len: 24,
                    gateway: Some("192.168.1.1".into()),
                    dns: vec!["192.168.1.1".into()],
                    lease_secs: 86_400,
                }),
                ipv6_dns: vec![],
                manual_dns: vec![],
            }],
            wifi: Some(WifiStatus {
                device: "wlan0".into(),
                enabled: true,
                state: WifiState::Disconnected,
                scanning: false,
                networks: vec![],
                last_error: None,
            }),
            vpn: None,
            clock: None,
        };
        s.update(Update::Net(Some(status)));
    } else if step == "input-demo" {
        // What Settings > Remotes & devices lists on a box with a few devices.
        use matte_input::{Bus, DeviceKind, InputDevice};
        let dev = |name: &str, kind, bus| InputDevice {
            key: format!("usb:046d:c31c:{name}"),
            id: 0,
            name: name.into(),
            kind,
            bus,
        };
        let list = vec![
            dev("Logitech K120", DeviceKind::Keyboard, Bus::Usb),
            dev(
                "Logitech K120 Consumer Control",
                DeviceKind::Remote,
                Bus::Usb,
            ),
            dev(
                "Xbox Wireless Controller",
                DeviceKind::Gamepad,
                Bus::Bluetooth,
            ),
            dev("SMK Bluetooth Remote", DeviceKind::Remote, Bus::Bluetooth),
        ];
        s.input_devices = Some(list);
    } else if step == "wifi-demo" {
        use matte_ipc::*;
        let net = |ssid: &str, security, signal_dbm, known, connected| WifiNetwork {
            ssid: ssid.into(),
            security,
            signal_dbm,
            known,
            connected,
        };
        let status = NetStatus {
            interfaces: vec![],
            wifi: Some(WifiStatus {
                device: "wlan0".into(),
                enabled: true,
                state: WifiState::Disconnected,
                scanning: false,
                networks: vec![
                    net("Living Room", WifiSecurity::Psk, -48, true, false),
                    net("Matte-Test", WifiSecurity::Psk, -60, false, false),
                    net("Cafe Guest", WifiSecurity::Open, -70, false, false),
                    net("Office", WifiSecurity::Enterprise, -74, false, false),
                    net("Neighbour 5G", WifiSecurity::Psk, -83, false, false),
                ],
                last_error: None,
            }),
            vpn: None,
            clock: Some(ClockStatus {
                server: Some("time.cloudflare.com".into()),
                error: None,
            }),
        };
        s.update(Update::Net(Some(status)));
    } else if step == "vpn-demo" {
        // Two saved, one in use.
        use matte_ipc::*;
        let vpn = |id: &str, name: &str, routes: &[&str], dns: &[&str]| VpnProfile {
            id: id.into(),
            name: name.into(),
            address: "10.8.0.2/32".into(),
            endpoint: "vpn.example.org:51820".into(),
            public_key: "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=".into(),
            preshared_key: true,
            routes: routes.iter().map(|r| r.to_string()).collect(),
            server_routes: routes.iter().map(|r| r.to_string()).collect(),
            dns: dns.iter().map(|d| d.to_string()).collect(),
            mtu: Some(1280),
            listen_port: None,
            keepalive: None,
            notes: vec![],
        };
        let mut net = s.net.clone().unwrap_or_default();
        net.vpn = Some(VpnStatus {
            profiles: vec![
                vpn("00000001", "Home", &["192.168.1.0/24"], &["192.168.1.1"]),
                vpn("00000002", "Travel", &["0.0.0.0/0"], &[]),
            ],
            active: Some("00000001".into()),
            state: VpnState::Connected,
            ..Default::default()
        });
        let _ = s.store.update(|s| {
            s.vpn_active = Some("00000001".into());
            s.vpn_at_startup = Some("00000001".into());
        });
        s.update(Update::Net(Some(net)));
    } else if step == "vpn-blocked" {
        // After vpn-demo: Travel is in use, and its server is gone.
        use matte_ipc::*;
        let mut net = s.net.clone().unwrap_or_default();
        if let Some(v) = &mut net.vpn {
            v.active = Some("00000002".into());
            v.state = VpnState::Failed {
                message: "The VPN server doesn't answer".into(),
            };
            v.kill_switch = true;
            v.blocked = VpnBlocked::Internet;
        }
        let _ = s.store.update(|s| {
            s.vpn_active = Some("00000002".into());
            s.vpn_at_startup = s.vpn_active.clone();
            s.vpn_kill_switch = vec!["00000002".into()];
        });
        s.update(Update::Net(Some(net)));
    } else if let Some(what) = step.strip_prefix("tailscale-demo:") {
        s.tailscale_demo(what);
    } else if let Some(query) = step.strip_prefix("search:") {
        // Typed in the search bar (`+` for a space).
        s.search_typed(query.replace('+', " "));
    } else if step == "vpn-stats" {
        s.vpn_demo_stats();
    } else if let Some(path) = step.strip_prefix("vpn-file:") {
        // A configuration read from a drive.
        let text = std::fs::read_to_string(path).expect("vpn-file");
        s.vpn_review("Home".into(), text);
    } else {
        return false;
    }
    true
}

/// A simulated TV running the menus at 1080p.
/// `tv`: 4K HDR TV, VRR 48-120 Hz, every broadcast and film rate up to
/// 120 Hz at 1080p and 60 at 2160p, a few PC resolutions, GPU with VRR.
/// `tv-novrr`: the same TV, GPU without VRR.
/// `tv-basic`: 1080p SDR, 50 and 60 Hz only, no VRR.
fn fake_tv(kind: &str) -> DisplayState {
    let m = Mode::new(1920, 1080, 60.0);
    let film = [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0];
    let mut tv: Vec<Mode> = film.iter().map(|&r| Mode::new(3840, 2160, r)).collect();
    tv.extend(
        film.iter()
            .chain(&[100.0, 119.88, 120.0])
            .map(|&r| Mode::new(1920, 1080, r)),
    );
    tv.extend([
        Mode::new(2560, 1440, 60.0),
        Mode::new(2560, 1440, 120.0),
        Mode::new(1280, 720, 60.0),
    ]);
    tv.extend([
        Mode::new(1280, 720, 50.0),
        Mode::new(1024, 768, 60.0),
        Mode::new(640, 480, 60.0),
    ]);
    let (gpu_vrr, tv_vrr, hdr, offered) = match kind {
        "tv" => (true, Some((48.0, 120.0)), true, tv),
        "tv-novrr" => (false, Some((48.0, 120.0)), true, tv),
        _ => (false, None, false, vec![Mode::new(1920, 1080, 50.0), m]),
    };
    DisplayState {
        connector: "HDMI-A-1".into(),
        tv_name: Some("Simulated TV".into()),
        mode: m,
        ui_mode: m,
        auto_mode: m,
        native: Some(offered[0].size()),
        offered,
        hdr_pq: hdr,
        hdr_hlg: hdr,
        tv_vrr,
        vrr_capable: gpu_vrr,
        video_planes: false,
        ui_renderer: "GPU · Mesa Intel(R) Graphics, OpenGL ES 3.2".into(),
        // The QEMU board's simulated TV, for the full TVs.
        edid: hdr
            .then(|| {
                let bin =
                    include_bytes!("../../../../external/board/qemu/firmware/edid/matte-tv.bin");
                matte_display::edid::parse(bin).ok()
            })
            .flatten(),
        driver: if gpu_vrr { "amdgpu" } else { "i915" }.into(),
        max_bpc: Some((8, 12)),
        hdr_metadata: hdr,
    }
}
