//! Pushing the state into the window: the menus, Home, Quick settings and
//! the toast. Each screen's own part is synced by its module.

use super::*;

pub(super) fn icon(name: &str, ui: &AppWindow) -> SharedString {
    let i = ui.global::<crate::Icons>();
    match name {
        "wifi" => i.get_wifi(),
        "monitor" => i.get_monitor(),
        "remote" => i.get_remote(),
        "accessibility" => i.get_accessibility(),
        "info" => i.get_info(),
        "activity" => i.get_activity(),
        "bluetooth" => i.get_bluetooth(),
        "gamepad" => i.get_gamepad(),
        "mouse" => i.get_mouse(),
        "battery" => i.get_battery(),
        "headphones" => i.get_headphones(),
        "keyboard" => i.get_keyboard(),
        "ethernet" => i.get_ethernet(),
        "volume" => i.get_volume(),
        "tv" => i.get_tv(),
        "alert" => i.get_alert(),
        "gear" => i.get_gear(),
        "folder" => i.get_folder(),
        "search" => i.get_search(),
        "film" => i.get_film(),
        "grid" => i.get_grid(),
        "moon" => i.get_moon(),
        _ => SharedString::new(),
    }
}

impl Shell {
    /// The VPN works: traffic goes through it (decision 0032).
    fn vpn_connected(&self) -> bool {
        self.net
            .as_ref()
            .and_then(|n| n.vpn.as_ref())
            .is_some_and(|v| v.state == VpnState::Connected)
    }

    /// The VPN's kill switch blocks the internet until it connects.
    fn vpn_blocked(&self) -> bool {
        self.net
            .as_ref()
            .and_then(|n| n.vpn.as_ref())
            .is_some_and(|v| v.blocked == VpnBlocked::Internet)
    }

    fn quick_tiles(&self, ui: &AppWindow, audio: &AudioPage) -> Vec<QuickTileData> {
        let connected = self.net.as_ref().and_then(|n| {
            n.interfaces
                .iter()
                .find(|i| i.state == LinkState::Connected)
        });
        let has_wifi = self
            .net
            .as_ref()
            .is_some_and(|n| n.interfaces.iter().any(|i| i.kind == LinkKind::Wifi));
        let wifi_ssid = match self
            .net
            .as_ref()
            .and_then(|n| n.wifi.as_ref())
            .map(|w| &w.state)
        {
            Some(WifiState::Connected { ssid }) => Some(ssid.clone()),
            _ => None,
        };
        let (net_label, net_value) = match connected {
            Some(i) if i.kind == LinkKind::Wifi => {
                ("Wi-Fi".into(), wifi_ssid.unwrap_or_else(|| tr!("Connected")))
            }
            Some(_) => (tr!("Network"), "Ethernet".to_string()),
            None if self.net.is_none() => (tr!("Network"), tr!("Service not running")),
            None if has_wifi && !self.store.get().wifi_enabled => ("Wi-Fi".into(), tr!("Off")),
            None => (
                if has_wifi { "Wi-Fi".into() } else { tr!("Network") },
                tr!("Not connected"),
            ),
        };
        let net_value = if self.vpn_connected() {
            format!("{net_value} · VPN")
        } else if self.vpn_blocked() {
            tr!("Blocked by VPN")
        } else {
            net_value
        };
        let audio_value = audio
            .options
            .get(audio.current)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| tr!("None"));
        let tile = |label: String, value: String, ic: &str, active: bool| QuickTileData {
            label: label.into(),
            value: value.into(),
            icon: icon(ic, ui),
            active,
        };
        vec![
            tile(
                net_label,
                net_value,
                if connected.is_some_and(|i| i.kind == LinkKind::Ethernet) {
                    "ethernet"
                } else {
                    "wifi"
                },
                connected.is_some(),
            ),
            tile(tr!("Audio output"), audio_value, "volume", false),
            {
                let (value, running) = self.sleep_timer_label();
                tile(tr!("Sleep timer"), value, "moon", running)
            },
            tile(tr!("Screen saver"), tr!("Start now"), "monitor", false),
        ]
    }

    /// What changes with time alone: the clock, the player controls
    /// hiding, the confirm countdown.
    pub(super) fn sync_tick(&mut self) {
        self.arm_tick();
        let Some(ui) = self.ui.upgrade() else { return };
        self.sync_clock(&ui);
        self.sync_screen_saver(&ui);
        self.sync_player_controls(&ui);
        if let Some(d) = self
            .nav
            .dialog
            .filter(|d| matches!(d.kind, DialogKind::ConfirmMode | DialogKind::SleepSoon))
        {
            let (_, body, _) = self.dialog_content(d.kind);
            ui.set_dialog_body(body.into());
        }
    }

    /// Push the state into the window: everything that can be on screen
    /// now (lists of screens that aren't shown keep what they had).
    /// Push the state to the window, after anything changed; then the
    /// timer for the next deadline.
    pub fn sync(&mut self) {
        self.lyrics_follow();
        self.housekeeping();
        self.sync_markers();
        self.sync_window();
    }

    pub fn show_ui_fps(&self) -> bool {
        self.store.get().show_ui_fps
    }

    pub fn menu_sharpness(&self) -> matte_settings::MenuSharpness {
        self.store.get().menu_sharpness
    }

    /// The GPU was timed for Auto menu sharpness: kept for the next boots.
    pub fn gpu_measured(&mut self, measured: (String, u64)) {
        if let Err(e) = self.store.update(move |s| s.gpu_layer_us = Some(measured.clone())) {
            log::warn!("settings: the GPU's time isn't saved: {e}");
        }
    }

    /// The UI's frames a second (below 0: not shown) and their time.
    pub fn set_ui_fps(&self, fps: i32, time: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_ui_fps(fps);
            ui.set_ui_frame_time(time.into());
        }
    }

    fn sync_window(&mut self) {
        // Built for this sync by `fill_cache`, or nothing: never kept past it.
        let cache = self.cache.take();
        let Some(ui) = self.ui.upgrade() else { return };
        let cached_quick = cache.and_then(|c| c.quick_audio);
        self.sync_screen(&ui);
        self.sync_screen_saver(&ui);
        self.sync_home(&ui);
        self.sync_quick(&ui, cached_quick);
        self.sync_low_battery(&ui);
        self.sync_volume(&ui);

        let screen = self.nav.screen;
        if screen == Screen::Keyboard {
            self.sync_keyboard(&ui);
        }

        self.sync_player(&ui);
        self.sync_live(&ui);
        self.sync_live_tab(&ui);

        self.sync_clock(&ui);

        self.sync_toast(&ui);
    }

    /// The screen shown, the dialog over it, and the network and VPN
    /// icons.
    fn sync_screen(&self, ui: &AppWindow) {
        let n = &self.nav;
        ui.set_reduce_motion(self.store.get().reduce_motion);
        ui.set_screen(n.screen.index());
        ui.set_splash_hold(self.setup.splash_hold);
        ui.set_quick_open(n.quick_open);
        ui.set_dialog_open(n.dialog.is_some());
        ui.set_dialog_focus(n.dialog.map(|d| d.focus as i32).unwrap_or(0));
        if let Some(d) = n.dialog {
            let (title, body, options) = self.dialog_content(d.kind);
            ui.set_dialog_title(title.into());
            ui.set_dialog_body(body.into());
            update_model(&self.m_dialog, options);
        }
        let net_connected = self.net.as_ref().and_then(|n| {
            n.interfaces
                .iter()
                .find(|i| i.state == LinkState::Connected)
        });
        ui.set_network_icon(icon(
            match net_connected {
                Some(i) if i.kind == LinkKind::Ethernet => "ethernet",
                Some(_) => "wifi",
                None => "alert",
            },
            ui,
        ));
        ui.set_vpn_connected(self.vpn_connected());
        ui.set_vpn_blocked(self.vpn_blocked());
    }

    /// Home and the Apps tab (their list is filled once, in `new`).
    fn sync_home(&self, ui: &AppWindow) {
        let n = &self.nav;
        ui.set_home_zone(n.home_zone.index());
        ui.set_home_top(n.home_top as i32);
        ui.set_home_app(n.home_app as i32);
        ui.set_home_moving(n.home_moving);
        ui.set_home_can_uninstall(
            n.home_moving
                && self
                    .home_ids
                    .get(n.home_app)
                    .and_then(|id| self.apps.registry.get(id))
                    .is_some_and(|a| a.sandboxed()),
        );
        ui.set_home_row(n.home_card.0 as i32);
        ui.set_home_card(n.home_card.1 as i32);
        ui.set_all_apps_focus(n.all_apps as i32);
    }

    /// Quick settings: focus, the list open in the panel, the music's
    /// card, and the tiles and the list while the panel is open.
    fn sync_quick(&self, ui: &AppWindow, cached_quick: Option<AudioPage>) {
        let n = &self.nav;
        // Focus in the notifications: no tile or button has it.
        ui.set_quick_focus(if n.quick_notif.is_some() || n.quick_music.is_some() {
            -1
        } else {
            n.quick as i32
        });
        // The list open in the panel: the audio outputs or the sleep timer.
        let list = (n.quick_audio.map(|f| (f, tr!("Audio output"))))
            .or(n.quick_timer.map(|f| (f, tr!("Sleep timer"))));
        ui.set_quick_list_open(list.is_some());
        ui.set_quick_list_title(list.as_ref().map_or("", |l| l.1.as_str()).into());
        ui.set_quick_list_focus(list.as_ref().map_or(-1, |l| l.0 as i32));
        ui.set_quick_music(self.music_on());
        if let Some(now) = self.player.now.as_ref().filter(|_| self.music_on()) {
            ui.set_quick_music_title(now.title.as_str().into());
            ui.set_quick_music_subtitle(now.subtitle.as_str().into());
            let art = self.music.art.as_ref();
            ui.set_quick_music_has_cover(art.is_some());
            ui.set_home_music_cover(art.map(|a| a.home.clone()).unwrap_or_default());
            ui.set_quick_music_cover(art.map(|a| a.quick.clone()).unwrap_or_default());
            ui.set_quick_music_backdrop(art.map(|a| a.card.clone()).unwrap_or_default());
        }
        self.sync_quick_music_progress(ui);
        ui.set_quick_music_focus(n.quick_music.map(|i| i as i32).unwrap_or(-1));
        ui.set_quick_notif_focus(n.quick_notif.map(|i| i as i32).unwrap_or(-1));
        if n.quick_open {
            let page = cached_quick.unwrap_or_else(|| self.audio_page());
            update_model(&self.m_quick, self.quick_tiles(ui, &page));
            let rows = match n.quick_timer {
                Some(_) => self.sleep_timer_rows(),
                None => page.rows(),
            };
            update_model(&self.m_quick_list, rows);
        }
    }

    /// The toast, while one shows.
    fn sync_toast(&self, ui: &AppWindow) {
        match &self.toast {
            Some((text, tone, _)) => {
                ui.set_toast_text(text.as_str().into());
                ui.set_toast_tone(*tone);
                ui.set_toast_has_icon(self.toast_icon.is_some());
                ui.set_toast_icon(self.toast_icon.clone().unwrap_or_default());
                ui.set_toast_visible(true);
            }
            None => ui.set_toast_visible(false),
        }
    }
}
