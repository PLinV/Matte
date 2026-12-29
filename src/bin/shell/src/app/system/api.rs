//! The system API (decision 0022): what system apps are told about the
//! display, the input devices and the apps, and what they ask.

use super::*;

impl Shell {
    pub(in crate::app) fn display_info(&self) -> Option<DisplayInfo> {
        let d = self.display()?;
        Some(DisplayInfo {
            connector: d.connector.clone(),
            tv_name: d.tv_name.clone(),
            mode: wire(d.mode),
            ui_mode: wire(d.ui_mode),
            auto_mode: wire(d.auto_mode),
            offered: d.offered.iter().copied().map(wire).collect(),
            native: d.native,
            hdr_pq: d.hdr_pq,
            hdr_hlg: d.hdr_hlg,
            tv_vrr: d.tv_vrr,
            vrr_capable: d.vrr_capable,
            edid: d.edid.as_ref().map(|e| e.raw.clone()),
            driver: d.driver.clone(),
            max_bpc: d.max_bpc,
            hdr_metadata: d.hdr_metadata,
            video_planes: d.video_planes,
            ui_renderer: d.ui_renderer.clone(),
            ui_size: d.ui_size,
        })
    }

    pub(in crate::app) fn input_devices_info(&self) -> Option<Vec<InputDeviceInfo>> {
        use matte_input::{Bus, DeviceKind};
        self.input_devices.as_ref().map(|list| {
            list.iter()
                .map(|d| InputDeviceInfo {
                    key: d.key.clone(),
                    name: d.name.clone(),
                    kind: match d.kind {
                        DeviceKind::Keyboard => "keyboard",
                        DeviceKind::Gamepad => "gamepad",
                        DeviceKind::Remote => "remote",
                    }
                    .into(),
                    bus: match d.bus {
                        Bus::Usb => "usb",
                        Bus::Bluetooth => "bluetooth",
                        Bus::BuiltIn => "built-in",
                        Bus::Virtual => "virtual",
                        Bus::Other => "other",
                    }
                    .into(),
                })
                .collect()
        })
    }

    /// System apps that subscribed get the display, the input devices and
    /// the apps again at the next sync, whatever changed.
    pub(in crate::app) fn system_news(&mut self) {
        self.apps.news = None;
    }

    /// Send the system news to the apps that subscribed, if it changed
    /// since they last got it (called on every sync).
    pub(in crate::app) fn send_system_news(&mut self) {
        if !self.apps.running.iter().any(|r| r.system_events) {
            return;
        }
        let news = (
            self.display_info(),
            self.input_devices_info(),
            self.app_infos(),
            self.live_news(),
        );
        if self.apps.news.as_ref() == Some(&news) {
            return;
        }
        // What changed only (a guide published many times over doesn't
        // send the apps list each time).
        let old = self.apps.news.take();
        let mut events = Vec::new();
        if old.as_ref().is_none_or(|o| o.0 != news.0) {
            events.push(SystemEvent::Display {
                display: news.0.clone(),
            });
        }
        if old.as_ref().is_none_or(|o| o.1 != news.1) {
            events.push(SystemEvent::InputDevices {
                devices: news.1.clone(),
            });
        }
        if old.as_ref().is_none_or(|o| o.2 != news.2) {
            events.push(SystemEvent::Apps {
                apps: news.2.clone(),
            });
        }
        if old.as_ref().is_none_or(|o| o.3 != news.3) {
            events.push(SystemEvent::LiveTv {
                revision: news.3 .0,
                refreshing: news.3 .1.clone(),
            });
        }
        self.send_news(&events);
        self.apps.news = Some(news);
    }

    /// The system's news as it is now.
    pub(in crate::app) fn system_news_events(&self) -> [SystemEvent; 4] {
        let (revision, refreshing) = self.live_news();
        [
            SystemEvent::Display {
                display: self.display_info(),
            },
            SystemEvent::InputDevices {
                devices: self.input_devices_info(),
            },
            SystemEvent::Apps {
                apps: self.app_infos(),
            },
            SystemEvent::LiveTv {
                revision,
                refreshing,
            },
        ]
    }

    fn send_news(&self, events: &[SystemEvent]) {
        for r in self.apps.running.iter().filter(|r| r.system_events) {
            for e in events {
                r.send(&AppEvent::System(e.clone()));
            }
        }
    }

    /// A system API request from the app of run `generation`.
    pub(in crate::app) fn system_request(&mut self, generation: u64, req: SystemRequest) {
        let Some(r) = self
            .apps
            .running
            .iter_mut()
            .find(|r| r.generation == generation)
        else {
            return;
        };
        let system = self.apps.registry.get(&r.id).is_some_and(|a| a.system());
        if !system {
            log::warn!(
                "apps: {} isn't a system app and used the system API: stopped",
                r.id
            );
            r.kill();
            return;
        }
        log::info!("apps: {} asks {req:?}", r.id);
        match req {
            SystemRequest::Subscribe => {
                r.system_events = true;
                self.system_news();
            }
            SystemRequest::SetUiMode {
                resolution,
                refresh_hz,
            } => self.pick_mode(resolution, refresh_hz, Some(generation)),
            SystemRequest::PowerMenu { focus } => {
                self.nav.dialog = Some(Dialog {
                    kind: DialogKind::Power,
                    focus: match focus {
                        PowerAction::Sleep => POWER_SLEEP,
                        PowerAction::Restart => POWER_RESTART,
                        PowerAction::PowerOff => POWER_OFF,
                    },
                });
            }
            SystemRequest::ReloadApps => self.apps_reload(),
            SystemRequest::OpenApp { id } => {
                // As its icon would, if it accepts launch.
                if self.apps.registry.launchable().any(|a| a.manifest.id == id) {
                    self.launch(&id, Intent::Launch);
                } else {
                    log::info!("apps: {id} doesn't accept launch; not opened");
                }
            }
            SystemRequest::Watch { channel, zap } => {
                let top = self
                    .apps
                    .running
                    .last()
                    .is_some_and(|t| t.generation == generation);
                if top {
                    self.watch(generation, channel, zap);
                } else {
                    log::info!("apps: asked to watch while not on screen; ignored");
                }
            }
            SystemRequest::SetFavourite { channel, favourite } => {
                match self.live.store.set_favourite(&channel, favourite) {
                    Ok(true) => self.live_changed(),
                    Ok(false) => {}
                    Err(e) => self.save_failed(e),
                }
            }
            SystemRequest::RefreshLive => self.refresh_live(),
            SystemRequest::Preview { channel, rect } => {
                let top = self
                    .apps
                    .running
                    .last()
                    .is_some_and(|t| t.generation == generation);
                if top {
                    self.preview_request(generation, channel, rect);
                }
            }
        }
    }
}
