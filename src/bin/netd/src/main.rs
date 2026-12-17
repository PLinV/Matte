//! matte-netd: network links.
//!
//! Policy (all of it is here):
//! - Ethernet interfaces are brought up and configured with DHCPv4 when a
//!   cable is present. Address removed when the cable goes away. Links
//!   are followed through the kernel's link events (links.rs): adapters
//!   plugged in later are managed, unplugged ones forgotten.
//! - Leases are renewed (unicast at T1), rebound (broadcast at T2) and
//!   dropped when they expire (RFC 2131).
//! - Wi-Fi: iwd associates (see wifi.rs); once the link is up netd
//!   configures it with DHCPv4 exactly like Ethernet.
//! - With both up, Ethernet wins: its default route has the lower metric
//!   (100 vs 600) and its DNS servers are the ones written.
//! - VPN: a WireGuard tunnel over the preferred link (see vpn.rs). Its DNS
//!   servers, if it has any, replace the link's while it works.
//! - The clock is set from the network (see sntp.rs).
//! - IPv6: the kernel configures it (SLAAC); netd reads the DNS servers
//!   routers announce (see ra.rs).
//! - DNS servers (typed in Settings, else DHCP's then the IPv6 router's,
//!   see dns.rs) are written to /run/dns/resolv.conf (the read-only root
//!   links /etc/resolv.conf there).
//!
//! Only with `--manage` does netd change anything. Without it (desktop
//! development) it observes the host's interfaces read-only.

mod ctl;
mod dhcp;
mod dns;
mod lease;
mod links;
mod manage;
mod name;
mod ra;
mod sntp;
mod tailscale;
mod testbed;
mod vpn;
mod wg;
mod wifi;

use ctl::*;
use lease::*;
use manage::*;

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use matte_ipc::*;

pub type Shared = Arc<Mutex<State>>;

/// Default-route metric per link kind: lower wins.
fn route_metric(kind: LinkKind) -> u16 {
    match kind {
        LinkKind::Ethernet => 100,
        LinkKind::Wifi => 600,
    }
}

#[derive(Default)]
pub struct State {
    pub status: NetStatus,
    publisher: Publisher,
    /// The last failed Wi-Fi connection: kept here, not only in the polled
    /// status, so a poll that started before the failure can't erase it.
    wifi_error: Option<WifiError>,
    /// The DNS servers: the links', the VPN's (dns.rs).
    dns: dns::Resolvers,
    /// /run/dns/resolv.conf as last written.
    resolv: Option<String>,
    /// Time servers per interface, from its lease.
    ntp: Vec<(String, LinkKind, Vec<Ipv4Addr>)>,
    /// Since when the VPN is connected, while it is.
    vpn_since: Option<Instant>,
    /// The VPN status as vpn.rs (WireGuard) gives it; `status.vpn` adds
    /// Tailscale's part, and its state while it is the VPN in use
    /// (tailscale.rs).
    wireguard: Option<VpnStatus>,
    tailscale: TailscaleStatus,
    tailscale_state: Option<VpnState>,
}

/// What asking for the time depends on.
#[derive(Debug, Clone, PartialEq)]
struct ClockNetwork {
    /// The box's addresses, one per connected link.
    addresses: Vec<String>,
    /// The preferred link's time servers.
    servers: Vec<String>,
    vpn: Option<(VpnState, VpnBlocked)>,
}

impl State {
    fn set_ntp(&mut self, name: &str, kind: LinkKind, servers: Vec<Ipv4Addr>) {
        self.ntp.retain(|(n, _, _)| n != name);
        if !servers.is_empty() {
            self.ntp.push((name.to_string(), kind, servers));
        }
        sntp::wake();
    }

    fn clock_network(&self) -> ClockNetwork {
        ClockNetwork {
            addresses: self
                .status
                .interfaces
                .iter()
                .filter(|i| i.state == LinkState::Connected)
                .filter_map(|i| Some(i.ipv4.as_ref()?.address.clone()))
                .collect(),
            // Ethernet's, then Wi-Fi's.
            servers: self
                .ntp
                .iter()
                .find(|n| n.1 == LinkKind::Ethernet)
                .or_else(|| self.ntp.first())
                .map(|n| n.2.iter().map(|a| a.to_string()).collect())
                .unwrap_or_default(),
            vpn: self
                .status
                .vpn
                .as_ref()
                .map(|v| (v.state.clone(), v.blocked)),
        }
    }

    fn set_clock(&mut self, clock: ClockStatus) {
        if self.status.clock.as_ref() != Some(&clock) {
            self.status.clock = Some(clock);
            self.notify();
        }
    }

    /// A link's DHCP lease, with its DNS servers, or none any more.
    fn set_dns(&mut self, name: &str, kind: LinkKind, lease: Option<Vec<Ipv4Addr>>) {
        self.dns.set_lease(name, kind, lease);
        self.dns_changed();
    }

    /// The VPN's servers, if any; without them, whether the links' are kept
    /// from being used.
    fn set_vpn_dns(&mut self, servers: Vec<Ipv4Addr>, blocked: bool) {
        if self.dns.set_vpn(servers, blocked) {
            self.write_resolv();
        }
    }

    /// The servers typed in Settings, per link.
    fn set_manual_dns(
        &mut self,
        manual: std::collections::BTreeMap<String, Vec<std::net::IpAddr>>,
    ) {
        if self.dns.set_manual(manual) {
            self.dns_changed();
        }
    }

    /// A router announced DNS servers; whether that changes them.
    fn announce_dns(
        &mut self,
        name: &str,
        kind: LinkKind,
        servers: &[std::net::Ipv6Addr],
        lifetime: u32,
        now: Instant,
    ) -> bool {
        let changed = self.dns.announce(name, kind, servers, lifetime, now);
        if changed {
            self.dns_changed();
        }
        changed
    }

    /// What `name`'s router announced no longer holds.
    fn forget_announced_dns(&mut self, name: &str) {
        if self.dns.forget_announced(name) {
            self.dns_changed();
        }
    }

    fn expire_dns(&mut self, now: Instant) {
        if self.dns.expire(now) {
            self.dns_changed();
        }
    }

    /// Ethernet's, then Wi-Fi's, whatever the VPN.
    fn link_dns(&self) -> Vec<dns::Nameserver> {
        self.dns.link_servers()
    }

    /// Tailscale's MagicDNS, for this tailnet domain, or off.
    fn set_magic_dns(&mut self, domain: Option<String>) {
        if self.dns.set_magic(domain) {
            self.write_resolv();
        }
    }

    fn write_resolv(&mut self) {
        let text = dns::resolv_conf(&self.dns.servers(), self.dns.search());
        if self.resolv.as_ref() != Some(&text) {
            write_resolv(&text);
            self.resolv = Some(text);
        }
    }

    /// The servers changed: in the file, and in the links' status.
    fn dns_changed(&mut self) {
        self.write_resolv();
        let mut interfaces = std::mem::take(&mut self.status.interfaces);
        let mut changed = false;
        for i in &mut interfaces {
            changed |= self.dns_status(i);
        }
        self.status.interfaces = interfaces;
        if changed {
            self.notify();
        }
    }

    /// A link's DNS servers in its status; whether they changed.
    fn dns_status(&self, i: &mut Interface) -> bool {
        let strings = |v: Vec<dns::Nameserver>| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let ipv6 = strings(self.dns.announced(&i.name));
        let manual = strings(self.dns.manual(&i.name));
        let changed = i.ipv6_dns != ipv6 || i.manual_dns != manual;
        i.ipv6_dns = ipv6;
        i.manual_dns = manual;
        changed
    }

    /// Change Tailscale's part of the VPN status: `state` is `Some` while
    /// it is the VPN in use.
    fn set_tailscale(&mut self, f: impl FnOnce(&mut TailscaleStatus, &mut Option<VpnState>)) {
        f(&mut self.tailscale, &mut self.tailscale_state);
        self.publish_vpn();
    }

    /// vpn.rs's status (WireGuard).
    fn set_vpn(&mut self, vpn: VpnStatus) {
        self.wireguard = Some(vpn);
        self.publish_vpn();
    }

    /// vpn.rs's status, with Tailscale's.
    fn publish_vpn(&mut self) {
        let Some(mut vpn) = self.wireguard.clone() else {
            return;
        };
        vpn.tailscale = Box::new(self.tailscale.clone());
        if let Some(state) = &self.tailscale_state {
            vpn.active = Some(TAILSCALE.into());
            vpn.state = state.clone();
        }
        if vpn.state != VpnState::Connected {
            self.vpn_since = None;
        } else if self.vpn_since.is_none() {
            self.vpn_since = Some(Instant::now());
        }
        if self.status.vpn.as_ref() != Some(&vpn) {
            self.status.vpn = Some(vpn);
            self.notify();
            sntp::wake();
        }
    }

    pub fn set_wifi(&mut self, mut wifi: Option<WifiStatus>) {
        if let Some(w) = &mut wifi {
            w.last_error = self.wifi_error.clone();
        }
        if self.status.wifi != wifi {
            self.status.wifi = wifi;
            self.notify();
        }
    }

    fn set_iface(&mut self, mut iface: Interface) {
        // Down: what its router announced no longer holds.
        if !ra::has_carrier(iface.state) && self.dns.forget_announced(&iface.name) {
            self.write_resolv();
        }
        self.dns_status(&mut iface);
        match self
            .status
            .interfaces
            .iter_mut()
            .find(|i| i.name == iface.name)
        {
            Some(i) if *i == iface => return,
            Some(i) => *i = iface,
            None => {
                self.status.interfaces.push(iface);
                self.status.interfaces.sort_by(|a, b| a.name.cmp(&b.name));
            }
        }
        self.notify();
        vpn::wake();
        tailscale::wake();
        sntp::wake();
        ra::wake();
    }

    /// A Wi-Fi connection failed: shown with the next status.
    pub fn set_wifi_error(&mut self, e: WifiError) {
        self.wifi_error = Some(e);
        let wifi = self.status.wifi.clone();
        self.set_wifi(wifi);
    }

    fn remove_iface(&mut self, name: &str) {
        let before = self.status.interfaces.len();
        self.status.interfaces.retain(|i| i.name != name);
        if self.dns.forget_announced(name) {
            self.write_resolv();
        }
        if self.status.interfaces.len() != before {
            self.notify();
            vpn::wake();
            tailscale::wake();
            sntp::wake();
            ra::wake();
        }
    }

    fn notify(&mut self) {
        self.publisher
            .publish(&NetResponse::Status(self.status.clone()));
    }
}

fn sysfs(iface: &str, file: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/net/{iface}/{file}"))
        .ok()
        .map(|s| s.trim().to_string())
}

fn link_kind(iface: &str) -> Option<LinkKind> {
    if std::path::Path::new(&format!("/sys/class/net/{iface}/wireless")).exists()
        || std::path::Path::new(&format!("/sys/class/net/{iface}/phy80211")).exists()
    {
        return Some(LinkKind::Wifi);
    }
    // ARPHRD_ETHER, and a real device (virtual bridges/veths have no device link).
    let is_ether = sysfs(iface, "type").as_deref() == Some("1");
    let has_device = std::path::Path::new(&format!("/sys/class/net/{iface}/device")).exists();
    (is_ether && has_device).then_some(LinkKind::Ethernet)
}

fn interfaces() -> Vec<(String, LinkKind)> {
    let mut v: Vec<_> = std::fs::read_dir("/sys/class/net")
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    link_kind(&name).map(|k| (name, k))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn mac_of(iface: &str) -> [u8; 6] {
    let mut mac = [0u8; 6];
    if let Some(s) = sysfs(iface, "address") {
        for (i, part) in s.split(':').take(6).enumerate() {
            mac[i] = u8::from_str_radix(part, 16).unwrap_or(0);
        }
    }
    mac
}

fn carrier(iface: &str) -> bool {
    sysfs(iface, "carrier").as_deref() == Some("1")
}

/// Read-only view of the host's network (desktop development).
fn observe(shared: Shared) {
    loop {
        let route = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
        let dns: Vec<String> = std::fs::read_to_string("/etc/resolv.conf")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix("nameserver ").map(|s| s.trim().to_string()))
            .filter(|s| s.parse::<Ipv4Addr>().is_ok())
            .collect();
        let addrs = ipv4_addrs();
        for (name, kind) in interfaces() {
            let gw = route.lines().skip(1).find_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                (f.len() > 2 && f[0] == name && f[1] == "00000000")
                    .then(|| u32::from_str_radix(f[2], 16).ok())
                    .flatten()
                    .map(|g| Ipv4Addr::from(u32::from_be(g)).to_string())
            });
            let ipv4 = addrs
                .iter()
                .find(|(n, _, _)| *n == name)
                .map(|(_, a, p)| Ipv4Config {
                    address: a.to_string(),
                    prefix_len: *p,
                    gateway: gw,
                    dns: dns.clone(),
                    lease_secs: 0,
                });
            let state = match (carrier(&name), &ipv4) {
                (_, Some(_)) => LinkState::Connected,
                (true, None) => LinkState::Configuring,
                (false, None) => LinkState::NoCarrier,
            };
            let mut i = iface_status(&name, kind, state, None);
            i.ipv4 = ipv4;
            shared.lock().unwrap().set_iface(i);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn ipv4_addrs() -> Vec<(String, Ipv4Addr, u8)> {
    let mut out = Vec::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 {
        return out;
    }
    let mut p = ifap;
    while !p.is_null() {
        let ifa = unsafe { &*p };
        if !ifa.ifa_addr.is_null() && unsafe { (*ifa.ifa_addr).sa_family } as i32 == libc::AF_INET {
            let a = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
            let m = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
            let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            out.push((
                name,
                Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)),
                u32::from_be(m.sin_addr.s_addr).count_ones() as u8,
            ));
        }
        p = ifa.ifa_next;
    }
    unsafe { libc::freeifaddrs(ifap) };
    out
}

fn main() {
    matte_ipc::logger::init("netd");
    // QEMU smoke test only: run a WPA2 access point with a DHCP server.
    if let Some(i) = std::env::args().position(|a| a == "--testbed-ap") {
        let iface = std::env::args()
            .nth(i + 1)
            .unwrap_or_else(|| "wlan1".into());
        testbed::run(&iface);
    }
    // The same for the VPN: its server.
    if std::env::args().any(|a| a == "--testbed-vpn") {
        testbed::run_vpn();
    }
    let manage = std::env::args().any(|a| a == "--manage");
    let shared: Shared = Arc::new(Mutex::new(State::default()));

    if manage {
        // Loopback first: local sockets need it.
        if let Ok(ctl) = Ctl::new() {
            let _ = ctl.set_addr("lo", Ipv4Addr::LOCALHOST, Ipv4Addr::new(255, 0, 0, 0));
            let _ = ctl.set_up("lo");
        }
        // Before any link is configured: the kill switch may have to be up,
        // and DHCP sends the hostname.
        vpn::prepare(&shared);
        name::start();
        std::thread::spawn(name::run);
        // Links as the kernel reports them: Ethernet ones, including USB
        // adapters plugged in later, are managed at once; Wi-Fi ones when
        // iwd reports them as stations (wifi.rs). See links.rs.
        {
            let shared = shared.clone();
            std::thread::spawn(move || links::run(shared));
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || vpn::run(shared));
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || tailscale::run(shared));
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || ra::run(shared));
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || sntp::run(shared));
        }
        let shared = shared.clone();
        std::thread::spawn(move || wifi::run(shared));
    } else {
        log::info!("observe-only mode (pass --manage to configure interfaces)");
        let shared = shared.clone();
        std::thread::spawn(move || observe(shared));
    }

    let server = match Server::bind("netd") {
        Ok(s) => s,
        Err(e) => {
            log::error!("cannot bind socket: {e}");
            std::process::exit(1);
        }
    };
    server.serve(move |mut c| {
        while let Ok(Some(req)) = c.recv::<NetRequest>() {
            match req {
                NetRequest::Status => {
                    let s = shared.lock().unwrap().status.clone();
                    if c.send(&NetResponse::Status(s)).is_err() {
                        return;
                    }
                }
                NetRequest::WifiScan
                | NetRequest::WifiConnect { .. }
                | NetRequest::WifiDisconnect
                | NetRequest::WifiForget { .. } => {
                    let reply = match wifi::command(&shared, req) {
                        Ok(()) => NetResponse::Ok,
                        Err(message) => NetResponse::Error { message },
                    };
                    if c.send(&reply).is_err() {
                        return;
                    }
                }
                NetRequest::VpnStats => {
                    if c.send(&vpn::stats(&shared)).is_err() {
                        return;
                    }
                }
                NetRequest::TailscaleInstall
                | NetRequest::TailscaleLogout
                | NetRequest::TailscaleRemove => {
                    if c.send(&tailscale::command(&shared, req)).is_err() {
                        return;
                    }
                }
                NetRequest::VpnImport { .. }
                | NetRequest::VpnEdit { .. }
                | NetRequest::VpnRemove { .. } => {
                    if c.send(&vpn::command(req)).is_err() {
                        return;
                    }
                }
                NetRequest::Subscribe => {
                    let st = shared.lock().unwrap();
                    st.publisher
                        .subscribe(&c, &NetResponse::Status(st.status.clone()));
                }
            }
        }
    });
}
