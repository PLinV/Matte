//! Which interfaces netd manages, from the kernel's link events.
//!
//! An rtnetlink socket (NETLINK_ROUTE, RTMGRP_LINK) reports every link as
//! it appears (RTM_NEWLINK), changes (flags: IFF_UP, IFF_LOWER_UP, i.e.
//! carrier) and goes away (RTM_DELLINK). Each managed link gets a thread
//! (`manage_link`) fed with those events over a channel:
//! - Ethernet links are managed as soon as they appear, including USB
//!   adapters plugged in later;
//! - Wi-Fi links only once iwd reports them as its station (`adopt_wifi`):
//!   an interface iwd runs as an access point must not get a DHCP client.
//!
//! A link that goes away (an adapter unplugged), or comes back under the
//! same name with a new index, ends its thread: a replugged adapter starts
//! from scratch. If the socket overflows (ENOBUFS: events were lost), a new
//! socket lists the links again and they are compared.

use crate::{link_kind, manage_link, Shared};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use matte_ipc::LinkKind;

pub const IFF_UP: u32 = libc::IFF_UP as u32;
pub const IFF_LOWER_UP: u32 = 0x10000;

/// What a link thread is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The link's flags now (IFF_UP, IFF_LOWER_UP...).
    Flags(u32),
    /// iwd joined another network on this station: the lease is not valid
    /// there.
    Rejoin,
    /// The hostname changed: a link with a lease tells its DHCP server.
    Renamed,
    /// The link is gone (or renamed, or replaced): the thread ends.
    Gone,
}

struct Thread {
    index: i32,
    tx: Sender<Event>,
}

struct Registry {
    shared: Shared,
    /// Every link the kernel has: index -> (name, flags).
    present: HashMap<i32, (String, u32)>,
    /// Managed links by name.
    threads: HashMap<String, Thread>,
    /// Wi-Fi stations iwd reported (by name).
    wifi: HashSet<String>,
}

static REG: OnceLock<Mutex<Registry>> = OnceLock::new();

impl Registry {
    fn wanted(&self, name: &str) -> Option<LinkKind> {
        match link_kind(name)? {
            LinkKind::Wifi if !self.wifi.contains(name) => None,
            k => Some(k),
        }
    }

    fn end(&mut self, name: &str) {
        if let Some(t) = self.threads.remove(name) {
            let _ = t.tx.send(Event::Gone);
        }
    }

    fn new_link(&mut self, index: i32, name: &str, flags: u32) {
        // Renamed: the old name's thread ends.
        if let Some((old, _)) = self.present.get(&index) {
            if old != name {
                let old = old.clone();
                self.end(&old);
            }
        }
        self.present.insert(index, (name.to_string(), flags));
        if self.threads.get(name).is_some_and(|t| t.index != index) {
            // Same name, another device: we missed its removal.
            self.end(name);
        }
        if let Some(t) = self.threads.get(name) {
            if t.tx.send(Event::Flags(flags)).is_err() {
                self.threads.remove(name);
            }
            return;
        }
        self.spawn(index, name, flags);
    }

    fn spawn(&mut self, index: i32, name: &str, flags: u32) {
        let Some(kind) = self.wanted(name) else {
            return;
        };
        let (tx, rx) = channel();
        let (n, shared) = (name.to_string(), self.shared.clone());
        log::info!("{name}: managed ({kind:?})");
        std::thread::spawn(move || manage_link(n, kind, flags, rx, shared));
        self.threads.insert(name.to_string(), Thread { index, tx });
    }

    fn del_link(&mut self, index: i32) {
        if let Some((name, _)) = self.present.remove(&index) {
            if self.threads.get(&name).is_some_and(|t| t.index == index) {
                log::info!("{name}: gone");
                self.end(&name);
            }
            // A Wi-Fi adapter that comes back is taken on again once iwd
            // reports it as a station.
            self.wifi.remove(&name);
        }
    }
}

fn reg() -> Option<std::sync::MutexGuard<'static, Registry>> {
    REG.get().map(|r| r.lock().unwrap())
}

/// iwd runs `name` as its station: manage it (from now on, until it goes
/// away). Called at every Wi-Fi poll.
pub fn adopt_wifi(name: &str) {
    let Some(mut r) = reg() else { return };
    if !r.wifi.insert(name.to_string()) || r.threads.contains_key(name) {
        return;
    }
    if let Some((&index, (_, flags))) = r.present.iter().find(|(_, (n, _))| n == name) {
        let flags = *flags;
        r.spawn(index, name, flags);
    }
}

/// The station joined another network.
pub fn rejoin(name: &str) {
    if let Some(r) = reg() {
        if let Some(t) = r.threads.get(name) {
            let _ = t.tx.send(Event::Rejoin);
        }
    }
}

/// The hostname changed.
pub fn renamed() {
    if let Some(r) = reg() {
        for t in r.threads.values() {
            let _ = t.tx.send(Event::Renamed);
        }
    }
}

// ------------------------------------------------------------ netlink ------

const NLMSG_HDR: usize = 16;
const IFINFO: usize = 16;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWLINK: u16 = 16;
const RTM_DELLINK: u16 = 17;
const RTM_GETLINK: u16 = 18;
const IFLA_IFNAME: u16 = 3;
const RTMGRP_LINK: u32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum Msg {
    New {
        index: i32,
        name: String,
        flags: u32,
    },
    Del {
        index: i32,
    },
    /// The end of a dump.
    Done,
    /// The request failed (errno).
    Error(i32),
}

fn align(n: usize) -> usize {
    (n + 3) & !3
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// The link messages in one datagram from the kernel.
pub fn parse(buf: &[u8]) -> Vec<Msg> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + NLMSG_HDR <= buf.len() {
        let Some(len) = u32_at(buf, i).map(|l| l as usize) else {
            break;
        };
        if len < NLMSG_HDR || i + len > buf.len() {
            break;
        }
        let kind = u16_at(buf, i + 4).unwrap_or(0);
        let body = &buf[i + NLMSG_HDR..i + len];
        match kind {
            NLMSG_DONE => out.push(Msg::Done),
            // nlmsgerr: errno (negative), then the request. 0 is an ack.
            NLMSG_ERROR => match u32_at(body, 0).map(|e| e as i32) {
                Some(0) => {}
                e => out.push(Msg::Error(e.unwrap_or(-libc::EIO).saturating_neg())),
            },
            RTM_NEWLINK | RTM_DELLINK if body.len() >= IFINFO => {
                let index = u32_at(body, 4).unwrap_or(0) as i32;
                let flags = u32_at(body, 8).unwrap_or(0);
                if kind == RTM_DELLINK {
                    out.push(Msg::Del { index });
                } else if let Some(name) = ifname(&body[IFINFO..]) {
                    out.push(Msg::New { index, name, flags });
                }
            }
            _ => {}
        }
        i += align(len);
    }
    out
}

fn ifname(mut attrs: &[u8]) -> Option<String> {
    while attrs.len() >= 4 {
        let len = u16_at(attrs, 0)? as usize;
        let kind = u16_at(attrs, 2)?;
        if len < 4 || len > attrs.len() {
            return None;
        }
        if kind == IFLA_IFNAME {
            let v = &attrs[4..len];
            let end = v.iter().position(|&b| b == 0).unwrap_or(v.len());
            return std::str::from_utf8(&v[..end]).ok().map(str::to_string);
        }
        attrs = attrs.get(align(len)..).unwrap_or_default();
    }
    None
}

struct Netlink(i32);

impl Drop for Netlink {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

impl Netlink {
    fn open() -> std::io::Result<Self> {
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                libc::NETLINK_ROUTE,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let s = Self(fd);
        // Room for a burst of events (a hub of adapters plugged at once).
        let size: libc::c_int = 1 << 18;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &size as *const _ as *const _,
                std::mem::size_of::<libc::c_int>() as u32,
            )
        };
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_groups = RTMGRP_LINK;
        if unsafe {
            libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(s)
    }

    /// Ask for every link (answered as RTM_NEWLINK messages, then DONE).
    fn dump(&self, seq: u32) -> std::io::Result<()> {
        let mut m = [0u8; NLMSG_HDR + IFINFO];
        m[0..4].copy_from_slice(&((NLMSG_HDR + IFINFO) as u32).to_ne_bytes());
        m[4..6].copy_from_slice(&RTM_GETLINK.to_ne_bytes());
        m[6..8].copy_from_slice(&((libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16).to_ne_bytes());
        m[8..12].copy_from_slice(&seq.to_ne_bytes());
        // ifinfomsg: AF_UNSPEC, every link.
        let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        kernel.nl_family = libc::AF_NETLINK as u16;
        let n = unsafe {
            libc::sendto(
                self.0,
                m.as_ptr().cast(),
                m.len(),
                0,
                &kernel as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = unsafe { libc::recv(self.0, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

/// Follow the kernel's links forever (in its own thread).
pub fn run(shared: Shared) {
    let _ = REG.set(Mutex::new(Registry {
        shared,
        present: HashMap::new(),
        threads: HashMap::new(),
        wifi: HashSet::new(),
    }));
    loop {
        match follow() {
            // Events were lost: start over with a new socket and listing.
            Ok(()) => log::warn!("link events overflowed; listing links again"),
            Err(e) => {
                log::error!("link events: {e}; trying again");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// Follow link events until an error, or until some are lost (`Ok`).
fn follow() -> std::io::Result<()> {
    let nl = Netlink::open()?;
    nl.dump(1)?;
    // Links seen during a dump: those absent at its end are gone.
    let mut listing: Option<HashSet<i32>> = Some(HashSet::new());
    let mut announced = false;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match nl.recv(&mut buf) {
            Ok(n) => n,
            Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for m in parse(&buf[..n]) {
            let mut r = reg().expect("registry");
            match m {
                Msg::New { index, name, flags } => {
                    if let Some(l) = &mut listing {
                        l.insert(index);
                    }
                    r.new_link(index, &name, flags);
                }
                Msg::Del { index } => r.del_link(index),
                Msg::Error(e) => return Err(std::io::Error::from_raw_os_error(e)),
                Msg::Done => {
                    if let Some(seen) = listing.take() {
                        let stale: Vec<i32> = r
                            .present
                            .keys()
                            .filter(|i| !seen.contains(i))
                            .copied()
                            .collect();
                        for i in stale {
                            r.del_link(i);
                        }
                        if !announced {
                            announced = true;
                            if !r.present.values().any(|(n, _)| link_kind(n).is_some()) {
                                log::warn!("no supported network interfaces");
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nlmsg(kind: u16, index: i32, flags: u32, name: Option<&str>) -> Vec<u8> {
        let mut body = vec![0u8; IFINFO];
        body[4..8].copy_from_slice(&index.to_ne_bytes());
        body[8..12].copy_from_slice(&flags.to_ne_bytes());
        // An attribute before the name, as the kernel sends (IFLA_MTU).
        body.extend_from_slice(&8u16.to_ne_bytes());
        body.extend_from_slice(&4u16.to_ne_bytes());
        body.extend_from_slice(&1500u32.to_ne_bytes());
        if let Some(n) = name {
            let len = 4 + n.len() + 1;
            body.extend_from_slice(&(len as u16).to_ne_bytes());
            body.extend_from_slice(&IFLA_IFNAME.to_ne_bytes());
            body.extend_from_slice(n.as_bytes());
            body.push(0);
            body.resize(align(body.len()), 0);
        }
        let mut m = vec![0u8; NLMSG_HDR];
        m[0..4].copy_from_slice(&((NLMSG_HDR + body.len()) as u32).to_ne_bytes());
        m[4..6].copy_from_slice(&kind.to_ne_bytes());
        m.extend(body);
        m
    }

    #[test]
    fn parses_link_events() {
        let mut buf = nlmsg(RTM_NEWLINK, 3, IFF_UP | IFF_LOWER_UP, Some("eth1"));
        buf.extend(nlmsg(RTM_DELLINK, 4, 0, Some("eth2")));
        buf.extend(nlmsg(RTM_NEWLINK, 5, 0, None)); // no name: skipped
        let mut done = vec![0u8; NLMSG_HDR + 4];
        done[0..4].copy_from_slice(&((NLMSG_HDR + 4) as u32).to_ne_bytes());
        done[4..6].copy_from_slice(&NLMSG_DONE.to_ne_bytes());
        buf.extend(done);
        assert_eq!(
            parse(&buf),
            vec![
                Msg::New {
                    index: 3,
                    name: "eth1".into(),
                    flags: IFF_UP | IFF_LOWER_UP
                },
                Msg::Del { index: 4 },
                Msg::Done
            ]
        );
    }

    #[test]
    fn errors_and_acks() {
        let mut m = vec![0u8; NLMSG_HDR + 4];
        m[0..4].copy_from_slice(&((NLMSG_HDR + 4) as u32).to_ne_bytes());
        m[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        assert!(parse(&m).is_empty(), "an ack");
        m[NLMSG_HDR..].copy_from_slice(&(-libc::EBUSY).to_ne_bytes());
        assert_eq!(parse(&m), vec![Msg::Error(libc::EBUSY)]);
    }

    /// The real kernel: a dump lists loopback, flags and all.
    #[test]
    fn kernel_dump_lists_loopback() {
        let nl = Netlink::open().unwrap();
        nl.dump(1).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut all = Vec::new();
        while !all.contains(&Msg::Done) {
            let n = nl.recv(&mut buf).unwrap();
            all.extend(parse(&buf[..n]));
        }
        assert!(
            all.iter().any(
                |m| matches!(m, Msg::New { name, flags, .. } if name == "lo" && flags & IFF_UP != 0)
            ),
            "{all:?}"
        );
    }

    #[test]
    fn truncated_messages_are_ignored() {
        let buf = nlmsg(RTM_NEWLINK, 3, 0, Some("eth1"));
        assert!(parse(&buf[..buf.len() - 3]).is_empty());
        assert!(parse(&buf[..10]).is_empty());
    }
}
