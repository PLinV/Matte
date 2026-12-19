# 0019: Settings by what the viewer wants

**Decision.** Settings categories follow what the viewer is trying to
do, not the subsystem behind it, and each setting appears in exactly one
place. In order, most used first:

1. **Network & internet**: Wi-Fi, Ethernet, connection details, VPN (a page of its own).
2. **Display**: Picture (Resolution, Refresh rate), Video (HDR, Match
   content frame rate), TV (what the TV reports, HDMI-CEC, Wake switches
   TV input), then Advanced, a page for what hardly anyone changes (Tone
   mapping, Prefer refresh rate multiples, Sleep when the TV turns off,
   Software video decoding last).
3. **Sound**: output devices and their own pages.
4. **Remotes & devices**: Bluetooth (switch, paired devices, pairing),
   every input device read and its profile, the remote and controller
   maps, Keyboard layout last.
5. **Accessibility**: Subtitles (size, colour, background; decision 0050),
   Reduce motion.
6. **Storage**: how much is free, then what takes the space. A card
   says "X free of Y" for the internal storage (Y: its partitions'
   sizes; X: what's free outside the read-only system's `/`, `/boot`),
   its bar split into System, Apps and Free; until every app is
   measured, System and Apps are one Used. Below it, the apps, largest
   first (program, data and cache, as on their page; by name while
   they're measured, so nothing moves under the focus), each opening
   its page (Clear, Uninstall), Back returning here and measuring them
   again; then one line per USB drive (volume label, else model): "X
   free of Y", or its size when nothing on it is mounted. Read from
   sysfs, the mount table and `statvfs`, off the UI thread, each time
   the page opens or a drive comes or goes. Optical drives, empty slots
   and an eMMC's boot areas aren't shown. Mounting and ejecting stay
   with Files.
7. **System**: About, Clock (Time zone), Standby (Screen saver), Power (Power button, Restart,
   Power off), then Diagnostics and Advanced, pages for what hardly
   anyone needs (Advanced: Time server, decision 0035). Power button:
   Sleep (default), Power off or Show menu.

   **Diagnostics**, a page of System rather than a category (it is for
   developers and for finding what's wrong, not for every day): three
   switches (UI frame rate, system stats, error details), then a row for
   each page, so it is never one long list:
   Debug bridge (where it runs), Display (the TV, its mode, the sound it
   declares; its Resolutions, every mode the TV offers, a page below
   it), Signal (what the box sends and the TV takes), Hardware decoders
   (VA-API, V4L2), Audio, Bluetooth, Batteries (when there are some) and
   Services (init's, each restartable). Each row says the gist: the TV's
   name, how many devices, how many services stopped.

**Why.** Bluetooth is a transport, not a thing the viewer holds: a remote
or controller is found under Remotes & devices however it connects, and
Bluetooth headphones are an output under Sound. Keyboard layout was
changed in one category and shown in another; HDMI-CEC sat in System
while the CEC remote was in Input. Restarting services is maintenance,
so it moved off System's own page, away from Restart and Power off, to
Diagnostics' read-only pages it helps with. HDR, tone mapping and frame rate matching
decide the signal sent to the TV, so they stay under Display rather than
in a separate Playback category.

**Search.** A search bar sits above the categories. OK opens the system
keyboard; the words typed (each one, in any order, hyphens and case
ignored: "wifi" finds Wi-Fi) are looked for in every row's name, value
and description, its section and its page. The pages searched are each
category's own and the settings pages one row away (Display > Advanced,
System > Advanced and Updates, an audio or Bluetooth device's page);
lists to pick from (time zones, names, VPN fields) and apps' pages are
not. Results are grouped under their page's name; OK on one opens that
page as if its rows had been pressed, focus on the row, so Back walks
out of it as usual.
