//! QEMU smoke test only (`matte-netd --testbed-ap wlan1`, started by the
//! QEMU board's services.d/wifi-testbed.toml): a WPA2 access point on the
//! second simulated radio, so the box's real Wi-Fi path (iwd station, the
//! shell's password entry, netd's DHCP) runs end to end inside the VM.
//!
//! iwd runs the access point itself (Device.Mode = "ap", AccessPoint.Start);
//! this adds the address and a minimal DHCP server that leases one address.

use crate::{udp_on, wg, Ctl};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;
use matte_dbus::{managed_objects, prop};
use zbus::blocking::Connection;
use zbus::zvariant::Value;

pub const SSID: &str = "Matte-Test";
pub const PASSPHRASE: &str = "mattetest1234";
const AP_ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const LEASE_ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 10);

/// The server of the VPN on the test stick (tools/make-test-drive.sh), in
/// this same network stack (`matte-netd --testbed-vpn`, services.d/
/// vpn-testbed.toml). The handshake is real; data isn't tried here, since
/// both ends' addresses are the box's own (tools/vpn-test.sh does).
pub fn run_vpn() -> ! {
    use matte_wireguard::{parse_cidrs, Key};
    const IFACE: &str = "wgtest";
    let key = |k| Key::parse(k).expect("test key");
    let peer = wg::Peer {
        public_key: key("zA4c6G+bGs1wRecz6h5Vn6plUK+OKb6mCTlrIuReZwU="),
        preshared_key: None,
        endpoint: None,
        allowed_ips: parse_cidrs("10.99.0.2/32").expect("test network").0,
        keepalive: 0,
    };
    let private = key("oA59WyApt7XRLmZtXf+9c2wrRPBJpO0GxmP2Z9Sq82w=");
    let up = || -> std::io::Result<()> {
        if wg::index(IFACE).is_none() {
            wg::create(IFACE, 1420)?;
        }
        wg::configure(IFACE, &private, Some(51820), &[peer])?;
        Ctl::new()?.set_up(IFACE)
    };
    match up() {
        Ok(()) => log::info!("testbed: WireGuard server up on {IFACE}"),
        Err(e) => log::error!("testbed: WireGuard server: {e}"),
    }
    loop {
        std::thread::park();
    }
}

fn device_path(conn: &Connection, iface: &str) -> Option<String> {
    let objs = managed_objects(conn, "net.connman.iwd", "/").ok()?;
    objs.iter().find_map(|(p, ifs)| {
        (prop::<String>(ifs.get("net.connman.iwd.Device")?, "Name")? == iface)
            .then(|| p.to_string())
    })
}

pub fn run(iface: &str) -> ! {
    let conn = loop {
        match Connection::system() {
            Ok(c) => break c,
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    };
    let dev = loop {
        match device_path(&conn, iface) {
            Some(p) => break p,
            None => std::thread::sleep(Duration::from_millis(500)),
        }
    };
    let set_mode = conn.call_method(
        Some("net.connman.iwd"),
        dev.as_str(),
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &("net.connman.iwd.Device", "Mode", Value::from("ap")),
    );
    if let Err(e) = set_mode {
        log::error!("testbed: {iface}: cannot switch to access point mode: {e}");
    }
    loop {
        match conn.call_method(
            Some("net.connman.iwd"),
            dev.as_str(),
            Some("net.connman.iwd.AccessPoint"),
            "Start",
            &(SSID, PASSPHRASE),
        ) {
            Ok(_) => break,
            Err(e) => {
                log::warn!("testbed: starting the access point: {e}");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
    // Both radios belong to this one network stack, so the DHCP reply
    // reaches wlan0 from an address that is local (wlan1's). Linux drops
    // such packets as martians unless accept_local is on. Only this test
    // setup needs it: a real access point is another machine.
    if let Err(e) = std::fs::write("/proc/sys/net/ipv4/conf/all/accept_local", "1") {
        log::error!("testbed: cannot set accept_local: {e}");
    }
    let ctl = Ctl::new().expect("ioctl socket");
    if let Err(e) = ctl.set_addr(iface, AP_ADDR, Ipv4Addr::new(255, 255, 255, 0)) {
        log::error!("testbed: {iface}: cannot set {AP_ADDR}: {e}");
    }
    log::info!("testbed: access point {SSID} (WPA2) up on {iface}, {AP_ADDR}");
    serve_dhcp(iface)
}

/// Lease LEASE_ADDR to whoever asks (one client: the box under test).
fn serve_dhcp(iface: &str) -> ! {
    let sock = loop {
        match udp_on(iface, 67) {
            Ok(s) => break s,
            Err(e) => {
                log::warn!("testbed: DHCP socket: {e}");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    };
    let mut buf = [0u8; 1500];
    loop {
        let Ok(n) = sock.recv(&mut buf) else { continue };
        let p = &buf[..n];
        if n < 240 || p[0] != 1 || p[236..240] != [99, 130, 83, 99] {
            continue;
        }
        let Some(kind) = option(p, 53).and_then(|v| v.first().copied()) else {
            continue;
        };
        log::info!(
            "testbed: DHCP {} from {:02x?}, hostname {}",
            if kind == 1 { "discover" } else { "request" },
            &p[28..34],
            option(p, 12).map_or("none".into(), String::from_utf8_lossy)
        );
        let reply_kind = match kind {
            1 => 2, // DISCOVER -> OFFER
            3 => 5, // REQUEST -> ACK
            _ => continue,
        };
        let mut r = vec![0u8; 240];
        r[0] = 2; // BOOTREPLY
        r[1] = 1;
        r[2] = 6;
        r[4..8].copy_from_slice(&p[4..8]); // xid
        r[10..12].copy_from_slice(&p[10..12]); // flags
        r[16..20].copy_from_slice(&LEASE_ADDR.octets());
        r[20..24].copy_from_slice(&AP_ADDR.octets());
        r[28..44].copy_from_slice(&p[28..44]); // chaddr
        r[236..240].copy_from_slice(&[99, 130, 83, 99]);
        let a = AP_ADDR.octets();
        r.extend_from_slice(&[
            53, 1, reply_kind, 54, 4, a[0], a[1], a[2], a[3], 51, 4, 0, 0, 0x0e, 0x10,
        ]);
        r.extend_from_slice(&[
            1, 4, 255, 255, 255, 0, 3, 4, a[0], a[1], a[2], a[3], 6, 4, a[0], a[1], a[2], a[3], 255,
        ]);
        if sock
            .send_to(&r, SocketAddrV4::new(Ipv4Addr::BROADCAST, 68))
            .is_ok()
            && reply_kind == 5
        {
            log::info!("testbed: leased {LEASE_ADDR}");
        }
    }
}

fn option(p: &[u8], code: u8) -> Option<&[u8]> {
    let mut i = 240;
    while i + 1 < p.len() {
        match p[i] {
            255 => return None,
            0 => i += 1,
            c => {
                let len = p[i + 1] as usize;
                let v = p.get(i + 2..i + 2 + len)?;
                if c == code {
                    return Some(v);
                }
                i += 2 + len;
            }
        }
    }
    None
}
