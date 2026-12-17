//! One managed link: DHCP while it is up, DNS, its status.

use super::*;

/// Where the DNS servers go: a folder of its own, so sandboxed apps with
/// the network permission get it (read-only) and nothing else of /run
/// (decision 0037). /etc/resolv.conf links here, on the host and in every
/// app's payload.
pub const RESOLV: &str = "/run/dns/resolv.conf";

pub(super) fn write_resolv(text: &str) {
    let tmp = "/run/dns/resolv.conf.tmp";
    if std::fs::create_dir_all("/run/dns")
        .and_then(|_| std::fs::write(tmp, text))
        .and_then(|_| std::fs::rename(tmp, RESOLV))
        .is_err()
    {
        log::warn!("cannot write {RESOLV}");
    }
}

pub(super) fn iface_status(
    name: &str,
    kind: LinkKind,
    state: LinkState,
    lease: Option<&dhcp::Lease>,
) -> Interface {
    let mac = mac_of(name);
    Interface {
        name: name.into(),
        kind,
        mac: mac
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
        state,
        ipv4: lease.map(|l| Ipv4Config {
            address: l.address.to_string(),
            prefix_len: l.prefix_len(),
            gateway: l.router.map(|r| r.to_string()),
            dns: l.dns.iter().map(|d| d.to_string()).collect(),
            lease_secs: l.lease_secs,
        }),
        // Filled in by State::set_iface.
        ipv6_dns: Vec::new(),
        manual_dns: Vec::new(),
    }
}

/// One managed link: DHCP while it is up (cable in, or Wi-Fi associated),
/// nothing while it's down, until it goes away. Fed by the kernel's link
/// events (links.rs) and, for Wi-Fi, by iwd changing networks.
pub(super) struct Link<'a> {
    pub(super) name: String,
    pub(super) kind: LinkKind,
    pub(super) mac: [u8; 6],
    pub(super) ctl: Ctl,
    pub(super) shared: &'a Shared,
    /// IFF_LOWER_UP: carrier, or Wi-Fi associated.
    pub(super) up: bool,
    /// The lease and when it was granted.
    pub(super) lease: Option<(dhcp::Lease, Instant)>,
    /// When the link last went down.
    pub(super) last_down: Option<Instant>,
    /// When to act next (start DHCP, renew, rebind, give up the lease).
    pub(super) next: Instant,
    /// Renew the lease at once, though it isn't due: the hostname changed.
    pub(super) announce: bool,
}

/// What a link event asks of the thread.
pub(super) enum After {
    Continue,
    /// What was underway (a DHCP exchange) is out of date.
    Restart,
    Exit,
}

impl Link<'_> {
    fn metric(&self) -> u16 {
        route_metric(self.kind)
    }

    fn set(&self, state: LinkState) {
        let lease = self.lease.as_ref().map(|(l, _)| l);
        self.shared
            .lock()
            .unwrap()
            .set_iface(iface_status(&self.name, self.kind, state, lease));
    }

    fn drop_lease(&mut self, why: &str) {
        if let Some((l, _)) = self.lease.take() {
            log::info!("{}: {why}, address {} removed", self.name, l.address);
            if let Some(gw) = l.router {
                self.ctl.del_default_route(&self.name, gw, self.metric());
            }
            let _ = self
                .ctl
                .set_addr(&self.name, Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED);
            let mut st = self.shared.lock().unwrap();
            st.set_dns(&self.name, self.kind, None);
            st.set_ntp(&self.name, self.kind, vec![]);
        }
    }

    /// Configure the interface for `new`, changing only what differs from
    /// the lease it replaces (address and netmask, route, DNS servers).
    fn apply(&mut self, new: dhcp::Lease) {
        let old = self.lease.take().map(|(l, _)| l);
        let metric = self.metric();
        let addr_changed = old
            .as_ref()
            .is_none_or(|o| o.address != new.address || o.netmask != new.netmask);
        let route_changed = addr_changed || old.as_ref().is_some_and(|o| o.router != new.router);
        if let Some(o) = &old {
            if route_changed {
                if let Some(gw) = o.router {
                    self.ctl.del_default_route(&self.name, gw, metric);
                }
            }
            if addr_changed {
                let _ = self
                    .ctl
                    .set_addr(&self.name, Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED);
            }
        }
        if addr_changed {
            if let Err(e) = self.ctl.set_addr(&self.name, new.address, new.netmask) {
                log::error!("{}: cannot set address: {e}", self.name);
            }
        }
        if route_changed {
            if let Some(gw) = new.router {
                if let Err(e) = self.ctl.add_default_route(&self.name, gw, metric) {
                    log::error!("{}: cannot add route: {e}", self.name);
                }
            }
        }
        if old.as_ref().is_none_or(|o| o.dns != new.dns) {
            self.shared
                .lock()
                .unwrap()
                .set_dns(&self.name, self.kind, Some(new.dns.clone()));
        }
        if old.as_ref().is_none_or(|o| o.ntp != new.ntp) {
            self.shared
                .lock()
                .unwrap()
                .set_ntp(&self.name, self.kind, new.ntp.clone());
        }
        if old.as_ref().is_none_or(|o| !o.same_config(&new)) {
            log::info!(
                "{}: {}/{} via {} (lease {} s from {})",
                self.name,
                new.address,
                new.prefix_len(),
                new.router
                    .map(|r| r.to_string())
                    .unwrap_or_else(|| "-".into()),
                new.lease_secs,
                new.server
            );
        } else {
            log::debug!("{}: lease renewed ({} s)", self.name, new.lease_secs);
        }
        self.next = Instant::now() + new.t1();
        self.lease = Some((new, Instant::now()));
        self.set(LinkState::Connected);
    }

    fn on(&mut self, ev: links::Event) -> After {
        match ev {
            links::Event::Gone => After::Exit,
            links::Event::Rejoin => {
                // Wi-Fi polls iwd every second: a link that went down since
                // already dropped the old network's lease (one held now is
                // from the new network).
                if self
                    .last_down
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                {
                    return After::Continue;
                }
                if self.lease.is_some() {
                    self.drop_lease("joined another network");
                }
                ra::rejoined(self.shared, &self.name);
                self.next = Instant::now();
                if self.up {
                    self.set(LinkState::Configuring);
                }
                After::Restart
            }
            links::Event::Renamed => {
                // Without a lease yet, renewed as soon as there is one: an
                // exchange under way may have sent the old hostname.
                self.announce = true;
                if self.lease.is_some() {
                    self.next = Instant::now();
                }
                After::Continue
            }
            links::Event::Flags(f) => {
                // Ethernet is ours to bring up; Wi-Fi's iwd's (it powers
                // the radio off by taking the interface down).
                if self.kind == LinkKind::Ethernet && f & links::IFF_UP == 0 {
                    log::info!("{}: was down, bringing it up", self.name);
                    if let Err(e) = self.ctl.set_up(&self.name) {
                        log::error!("{}: cannot bring up: {e}", self.name);
                    }
                }
                let up = f & links::IFF_LOWER_UP != 0;
                if up == self.up {
                    return After::Continue;
                }
                self.up = up;
                if up {
                    self.next = Instant::now();
                    self.set(LinkState::Configuring);
                } else {
                    self.last_down = Some(Instant::now());
                    self.drop_lease("link down");
                    self.set(LinkState::NoCarrier);
                }
                After::Restart
            }
        }
    }

    /// Events that came while DHCP ran: whether its result still stands.
    fn drain(&mut self, rx: &Receiver<links::Event>) -> After {
        let mut after = After::Continue;
        loop {
            match rx.try_recv() {
                Ok(ev) => match self.on(ev) {
                    After::Exit => return After::Exit,
                    After::Restart => after = After::Restart,
                    After::Continue => {}
                },
                Err(TryRecvError::Empty) => return after,
                Err(TryRecvError::Disconnected) => return After::Exit,
            }
        }
    }

    /// The DHCP step that is due.
    fn act(&mut self, rx: &Receiver<links::Event>) -> After {
        let Some((lease, got)) = self.lease.clone() else {
            self.set(LinkState::Configuring);
            self.announce = false;
            let r = acquire(&self.name, self.mac);
            let after = self.drain(rx);
            if !matches!(after, After::Continue) {
                return after;
            }
            match r {
                Ok(l) => {
                    self.apply(l);
                    if self.announce {
                        self.next = Instant::now();
                    }
                }
                Err(e) => {
                    log::warn!("{}: {e}", self.name);
                    self.set(LinkState::Failed);
                    self.next = Instant::now() + Duration::from_secs(10);
                }
            }
            return After::Continue;
        };
        let due = lease.phase(got.elapsed());
        let early = std::mem::take(&mut self.announce) && due == dhcp::Phase::Bound;
        let phase = if early {
            log::info!("{}: renewing the lease to send the new hostname", self.name);
            dhcp::Phase::Renewing
        } else {
            due
        };
        match phase {
            dhcp::Phase::Bound => self.next = got + lease.t1(),
            dhcp::Phase::Expired => {
                self.drop_lease("lease expired");
                self.next = Instant::now();
            }
            dhcp::Phase::Renewing | dhcp::Phase::Rebinding => {
                let r = renew(&self.name, self.mac, &lease, phase);
                let after = self.drain(rx);
                if !matches!(after, After::Continue) {
                    return after;
                }
                match r {
                    Renewal::Extended(l) => self.apply(l),
                    Renewal::Refused => {
                        self.drop_lease("the DHCP server refused to extend the lease");
                        self.next = Instant::now();
                    }
                    Renewal::NoAnswer if early => {
                        log::warn!(
                            "{}: no answer; the new hostname goes with the next renewal",
                            self.name
                        );
                        self.next = got + lease.t1();
                    }
                    Renewal::NoAnswer => {
                        // Keep the address until the lease really expires.
                        let wait = lease.retry_in(got.elapsed());
                        log::warn!(
                            "{}: no answer {} the lease; next try in {} s",
                            self.name,
                            if phase == dhcp::Phase::Renewing {
                                "renewing"
                            } else {
                                "rebinding"
                            },
                            wait.as_secs()
                        );
                        self.next = Instant::now() + wait;
                    }
                }
            }
        }
        After::Continue
    }
}

/// Manage one interface until it goes away (`flags`: its flags when it
/// was found).
pub fn manage_link(
    name: String,
    kind: LinkKind,
    flags: u32,
    rx: Receiver<links::Event>,
    shared: Shared,
) {
    let ctl = match Ctl::new() {
        Ok(c) => c,
        Err(e) => return log::error!("{name}: {e}"),
    };
    if flags & links::IFF_UP == 0 {
        if let Err(e) = ctl.set_up(&name) {
            log::error!("{name}: cannot bring up: {e}");
        }
    }
    let mut link = Link {
        mac: mac_of(&name),
        name,
        kind,
        ctl,
        shared: &shared,
        up: flags & links::IFF_LOWER_UP != 0,
        lease: None,
        last_down: None,
        next: Instant::now(),
        announce: false,
    };
    link.set(if link.up {
        LinkState::Configuring
    } else {
        LinkState::NoCarrier
    });
    loop {
        let ev = if link.up {
            match rx.recv_timeout(link.next.saturating_duration_since(Instant::now())) {
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(ev) => Some(ev),
                Err(_) => break,
            }
        };
        let after = match ev {
            Some(ev) => link.on(ev),
            None => link.act(&rx),
        };
        if matches!(after, After::Exit) {
            break;
        }
    }
    // Gone: its address and route went with it, its DNS servers and
    // status must go too.
    link.drop_lease("gone");
    shared.lock().unwrap().remove_iface(&link.name);
}
