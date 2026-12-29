# 0019: Settings by what the viewer wants

**Decision.** Settings categories follow what the viewer is trying to
do, not the subsystem behind it, and each setting appears in exactly one
place. Everyday settings are on a category's own page; what hardly
anyone changes is on a page below it, usually named Advanced. In order:

1. **Picture**: HDR, Tone mapping, Match content frame rate, then what
   the TV reports. Advanced: the menus' Resolution, Refresh rate and Menu sharpness,
   Prefer refresh rate multiples, and Software video decoding, a page of
   its own (the mode, and the codecs where the viewer chooses them;
   decision 0063).
2. **Sound**: Audio output, then Audio devices: each device's page
   (name, Bluetooth codec, Surround sound, Audio delay; its Advanced:
   passthrough formats and the PCM sent), and Disabled devices.
3. **Subtitles & accessibility**: Subtitles, a page with its sample above
   Size (size, colour, background, brightness in HDR; decision 0050),
   then Reduce motion.
4. **Network**: Wi-Fi, Ethernet, connection details, VPN (pages of its
   own). Advanced: each link's DNS servers (decision 0051).
5. **Bluetooth**: the switch, paired devices and their pages, pairing.
   Remotes & controllers, a page: every input device read and its
   profile, the batteries of those not connected over Bluetooth
   (decision 0036), and the remote and controller maps.
6. **General**: a row for each of its pages. Language & region (the
   language, and Location: the country). Keyboard (the layout of
   keyboards without their own, then each keyboard plugged in with its
   own). Date & time (Time zone, how the clock was set; Advanced: Time
   server, decision 0035). Power & TV (Power button: Sleep, the default,
   Power off or Show menu; Screen saver; Sleep, after it; Restart; Power off; then what
   the TV and the box do to each other over HDMI-CEC: Sleep when the TV
   turns off, Wake switches TV input). Privacy (what is looked up on the
   internet about the viewer's music, decision 0061).
7. **System**: About (Name, Updates, Kernel, Uptime), Apps and Storage,
   then Developer.

   **Storage**, a page of System: how much is free, then what takes the
   space. A card says "X free of Y" for the internal storage (Y: its
   partitions' sizes; X: what's free outside the read-only system's `/`,
   `/boot`), its bar split into System, Apps and Free; until every app is
   measured, System and Apps are one Used. Below it, the apps, largest
   first (program, data and cache, as on their page; by name while
   they're measured, so nothing moves under the focus), each opening its
   page (Clear, Uninstall), Back returning here and measuring them
   again; then one line per USB drive (volume label, else model): "X
   free of Y", or its size when nothing on it is mounted. Read from
   sysfs, the mount table and `statvfs`, off the UI thread, each time the
   page opens or a drive comes or goes. Optical drives, empty slots and
   an eMMC's boot areas aren't shown. Mounting and ejecting stay with
   Files.

   **Developer**, a page of System rather than a category (it is for
   developers and for finding what's wrong, not for every day): three
   switches (UI frame rate, system stats, error details), then a row for
   each page, so it is never one long list:
   Debug bridge (where it runs), Display (the TV, its mode, the sound it
   declares; its Resolutions, every mode the TV offers, a page below
   it), Signal (what the box sends and the TV takes), Hardware decoders
   (VA-API, V4L2), Audio, Bluetooth, Batteries (when there are some) and
   Services (init's, each restartable). Each row says the gist: the TV's
   name, how many devices, how many services stopped.

A `settings:` link names a category (`settings:network`) or one of these
pages (`settings:subtitles`, `remotes`, `apps`, `storage`, `developer`).
Until December 2026 the categories were Network & internet, Display,
Sound, Remotes & devices, Accessibility, Apps, Storage and System; links
to their names (`settings:display`, `devices`, `diagnostics`) still open
where those settings are now.

**Why.** Picture and Sound come first: they are what a TV is changed
for. Each category's own page stays short, so the few rows the viewer
came for are on screen at once, and the rest is a row away. Bluetooth is
its own category because pairing is what it is opened for; the remotes
and controllers read, however they connect, are a page of it, and
Bluetooth headphones are still an output under Sound. What is set once
and rarely again (language, keyboard, clock, power, privacy) is gathered
under General, and what describes the box itself (its name, version,
apps, storage) under System. HDMI-CEC's switches sit with power, since
they decide when the box sleeps and wakes. Restarting services is
maintenance, so it lives on Developer's read-only pages it helps with,
away from Restart and Power off.

**Search.** A search bar sits above the categories. OK opens the system
keyboard; the words typed (each one, in any order, hyphens and case
ignored: "wifi" finds Wi-Fi) are looked for in every row's name, value
and description, its section and its page. The pages searched are each
category's own and the settings pages under them, three deep (Picture >
Advanced > Software video decoding, Sound > Audio devices > a device >
Advanced, General's pages, System > Developer and its pages); lists to
pick from (time zones, countries, names, apps, VPN fields) and apps'
pages are not. Results are grouped under their page's name; OK on one
opens that page as if its rows had been pressed, focus on the row, so
Back walks out of it as usual.
