# 0004: Refresh-rate matching policy

* Setting `match_frame_rate`: Always (default), Seamless only, Off. Every
  content rate is matched when the TV offers it; there is no film-only mode
  (removed: the box adapts to whatever plays). Old settings files that say
  `film-only` read as Always.
* Exact match first: 23.976 content gets 23.976 Hz, never 24.
* Integer multiples, up to five times, are accepted if no exact match (50 Hz
  for 25 fps, 120 Hz for 24 fps), or before it with "Prefer refresh rate
  multiples" (below). At 1080p, 1440p and 2160p.
* Resolution changes for playback only upward (issue #95,
  `[resolution_matching]` in display-modes.toml): a video larger than the
  UI's mode (a 2160p film with the UI at 1080p, chosen in Settings or
  because the TV takes 2160p at 24-30 Hz only) plays at the smallest
  `[[playback]]` resolution the TV offers that holds it, at the rate
  matching picks there, else the UI's rate, else the highest below it.
  Never with Off or Seamless only: those never blank the TV. Smaller
  videos keep the UI's resolution. The UI is drawn at the new size
  meanwhile (the shell follows any change of the screen's size).
* Playback starts paused; the shell switches mode and only then sends Play,
  so audio is not cut while the TV resyncs.
* After a video ends the shell stays in the playback mode for
  `linger_secs` (8 s) so a queue of episodes blanks the TV once.
* Video an app feeds the player itself (`OpenStream`, decision 0040) is
  matched the same way when the app gives its frame rate. It gives it for a
  video that fills the screen only: a preview in a page must not blank the
  TV. Without a rate the display stays as it is. A new stream (a seek)
  keeps the mode, and the UI's comes back after the same linger.

Code: `src/lib/display/src/modes.rs` (tested); the choice is the Video Playback
API's (`src/lib/playback/src/display.rs`), the shell does the switch
(decision 0027).

## The UI's own resolution and refresh rate (added later)

Settings > Picture > Advanced > Resolution and Refresh rate set the mode the
box and its menus run at. Choices are Auto (the `ui` list of
display-modes.toml) and **every** mode the TV offers: all its resolutions
(largest first, the EDID's preferred one marked native) and all its rates
at the current resolution, above 60 Hz too. Nothing is listed that the TV
doesn't offer, and the policy file doesn't filter the user's choice: it
only decides Auto. Interlaced and double-scan modes are dropped (1080i would
read as a second 60 Hz). Playback matching switches away from the rate and
comes back to it.

For a monitor that marks 2560×1440 as preferred and offers it at 60 or
59.94 Hz, Auto tries that size before keeping a firmware mode or using
the TV list. These monitors can accept 2160p and shrink it internally.
While at that native size the player matches rates at the same size,
even for a 2160p video. A manual 2160p selection still works. Without a
matching preferred mode the existing resolution policy applies.

A new resolution gets new scanout buffers; the 1920x1080 UI is scaled to
fit (2/3 at 720p, 2x at 2160p) and, on a screen that isn't 16:9, centred
with black bars. A resolution change keeps the saved rate when the TV
offers it there, else the rate returns to Auto (the rate closest to Auto's).

A new mode is tried at once and must be confirmed ("Keep 50 Hz?", "Keep
720p 60 Hz?"); without an answer within 15 s, or on Back, Home or Power,
the previous mode returns. "Go back" has the initial focus, so pressing OK
on a black screen recovers the picture. The settings (`ui_resolution`,
`ui_refresh_hz`) are saved only on Keep, so a mode the TV can't show never
survives a reboot. At boot, a saved mode the TV no longer offers (another
TV) falls back to Auto.

The QEMU board boots with a simulated TV's EDID (tools/make-edid.py: 1080p
at 23.976 to 120 Hz, 720p, 640x480, HDR10 and HLG) instead of QEMU's 60 Hz
monitor, so these paths run in the VM.

## Seamless matching with variable refresh rate (added later)

"Match content frame rate" has three values:

- **Always**: mode switch to the content's rate (the TV blanks briefly).
- **Seamless only**: never switch modes; use variable refresh rate. The
  CRTC's `VRR_ENABLED` is set for the video and cleared when it stops, and
  each frame is presented `k` times where `k` is the smallest multiple that
  lands inside the TV's VRR range (24 fps on 48-120 Hz: 48 Hz, x2; 23.976:
  71.93 Hz, x3, since 47.95 is below 48). If the content already divides the
  current refresh evenly (30 fps at 60 Hz) nothing changes.
- **Off**: video plays at the user's refresh rate.

Seamless needs both a VRR range in the TV's EDID (HDMI 2.1 VRR in the HDMI
Forum VSDB, or AMD FreeSync's VSDB; byte layouts checked against
edid-decode) and the driver's `vrr_capable` on the connector. Without
either, it is listed greyed out on the setting's screen with the reason
("Your TV doesn't report VRR", "...the GPU driver can't drive it") and can't
be chosen. A saved "Seamless only" (from another TV) shows and behaves as
Off and stays saved for when VRR is back. Every multi-value setting works
this way (its own screen, each option explained, unavailable ones greyed
with why): HDR Auto on an SDR TV, Always on a TV with a single rate. `[refresh_matching] vrr` in display-modes.toml can forbid it.

Playback follows the decision: the mode switch (or VRR) happens when the
player reports the stream, before it starts, and the shell shows each
frame on the refresh where it is due (decision 0003). Not done: with VRR
on, frames still go out at the display's refresh cadence; flipping at the
content's own cadence needs the video plane. virtio-gpu has no VRR, so in
QEMU the "GPU can't" path is what runs; amdgpu reports `vrr_capable` on
VRR TVs.

## Prefer refresh rate multiples (added later)

At 24 Hz what is drawn over a video (the player's controls, Quick
settings, a toast) moves 24 times a second and stutters. Settings >
Picture > Advanced > **Prefer refresh rate multiples** (`prefer_refresh_multiples`,
on by default; off keeps the exact rate) picks the
lowest multiple of the video's rate from 50 Hz up (`SMOOTH_HZ`): 24 fps
at 72 Hz, else 120; 25 fps at 50; 30 fps at 60. Each frame is shown the
same number of times, so the video doesn't judder either. Without a
multiple that high, the highest multiple offered (24 fps at 48 Hz, else
24). Multiples go up to 240 Hz, and only to rates `[[playback]]` lists
(72, 100 and 120 Hz were added) and only with `allow_multiples`. With
Seamless only, the VRR rate is chosen the same way inside the TV's range.

The switch is greyed out (outlined, as an unavailable option) while Match
content frame rate is Off, or does nothing on this TV: OK on it says to
turn matching on first. Greyed out, it shows off whatever is saved; the
saved value is kept and shows again once matching is back.
