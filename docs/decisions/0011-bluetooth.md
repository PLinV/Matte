# 0011: Bluetooth with BlueZ and bluez-alsa

## Decision

- **BlueZ** (`bluetoothd`) does the radio work: discovery, pairing and
  bonding (keys in `/data/bluetooth`, root only), and the profiles. Game
  controllers, keyboards and remotes become input devices: HID over
  Bluetooth Classic and HID over GATT (LE, Xbox controllers) both go
  through uhid (`UserspaceHID`), so the kernel's HID drivers (playstation,
  microsoft, nintendo, generic) bind them exactly as over USB, and the shell
  reads them like any other controller (decision 0005).
- **bluez-alsa** sends sound to headphones and speakers over A2DP, with
  the codecs and profiles `policy/bluetooth.toml` gives (decision 0021). It is an ALSA plugin: the player opens
  `bluealsa:DEV=<address>,PROFILE=a2dp` like any PCM (wrapped in `plug`,
  which converts rate and format). The plugin's delay includes the
  Bluetooth link, so the audio clock stays right. When switching audio
  tracks in a movie the player reopens the Bluetooth stream at the seek,
  even when both tracks use the same PCM format. After a drop alone the
  headset can stay silent while the plugin still accepts samples.
- **btd** is our side, the way netd is for iwd (decision 0009): it follows
  BlueZ's objects through its D-Bus signals (decision 0020) and gives the shell a `BtStatus`; it scans,
  pairs and connects on the shell's request; its agent answers BlueZ's pairing questions only for
  pairings the user started from Settings, and sends the code a keyboard
  must type to the shell. The agent is registered again whenever
  bluetoothd's bus name changes (it restarted, however quickly), and
  paired headphones are then asked back as at boot. A scan the shell stops renewing ends after two
  minutes.
- **Auto connect**, per paired device (on by default; the addresses with
  it off are the setting `bt_auto_connect_off`), says whether the box
  connects to it by itself when it's in range. btd applies it at every
  poll:
  - *On*: the device is trusted, so BlueZ takes its connections without
    asking (controllers, keyboards and most headphones connect by
    themselves when switched on). Headphones and speakers are also asked to
    connect: at boot, when Bluetooth is switched on, then every minute while
    they aren't connected. Not while another one is connected (paging the
    radio would stutter its sound), nor during a scan or a pairing, nor
    after the user disconnected one (until it has connected again).
  - *Off*: not trusted. A connection the device starts goes to the agent,
    which refuses it unless the user picked Connect; one that gets through
    anyway (BlueZ connects bonded LE devices when they advertise) is
    disconnected. Turning it off doesn't end the connection there is.
- **audiod** lists each connected A2DP device (bluez-alsa's PCM objects on
  D-Bus) as an output of kind Bluetooth, with the codec, rate and delay in
  its details. Like any output it gets its own settings, and Auto moves
  sound to it when it connects (the device that arrived last).
- **Bluetooth on/off** is a setting (`bluetooth_enabled`, on by default),
  like Wi-Fi's (decision 0009): off powers the adapter down through BlueZ
  (`Adapter1.Powered`), which disconnects every device; pairings are kept.
  btd applies the setting at every poll (within a second of a change, and
  at boot), and is the only one to power the adapter: BlueZ's `AutoEnable`
  is off, so a box with Bluetooth off never turns the radio on, even for a
  moment at boot. Switched back on, btd asks paired headphones to
  reconnect, as at boot. Requests other than stopping a scan are refused
  while it is off ("Bluetooth is off").
- **The shell**: Settings > Bluetooth starts with the
  switch. While Bluetooth is on, it lists paired devices and the devices a
  scan finds while the page is open; OK pairs. A paired device opens its
  own page: its status, Auto connect, Connect or Disconnect, Forget.
  Headphones and speakers that aren't connected stay in the audio output
  lists (Settings > Sound, Quick settings) while paired and Bluetooth is
  on: choosing one there connects it, and sound goes to it once it is. Connections and failures are notifications.

This revisits decision 0001 ("no alsa-lib plugins"), as it said to once
Bluetooth audio was needed. bluez-alsa does only A2DP and the codec; no
routing or policy is taken from us, which is what 0001 was about.
PipeWire, which 0001 named, would bring its whole graph for this.

## Kernel and firmware

Every board: `BT`, BR/EDR and LE, `btusb` (Intel, Realtek, MediaTek,
Broadcom radios in PCs are USB devices), `UHID`. Intel board: firmware for
the Bluetooth half of the Wi-Fi cards it supports (AX200, AX201, AX210,
AX211), built in (`board/intel/firmware.list`). The AMD board has the
driver but no firmware: Realtek and MediaTek radios need theirs.

## Testing

The QEMU board has a testbed, like Wi-Fi's: BlueZ's controller emulator
(`btvirt`, package bluez-btvirt) makes two virtual controllers through the
kernel's hci_vhci. hci0 is the box's adapter; hci1 is "Matte Test Speaker",
discoverable, with an A2DP sink (a second bluez-alsa) and an agent that
accepts anything (`matte-btd --testbed-peer hci1`, which is also BlueZ's
default agent there). The smoke test opens Settings > Bluetooth, waits for
the scan to find the speaker, pairs it with OK, checks it connects and
becomes the active output, switches Bluetooth off (the speaker
disconnects) and on again (btd brings it back), turns its Auto connect
off (off and on again no longer brings it back, Connect does) and on, and
plays a video to it.

Controllers can't be emulated that way. `run-qemu.sh` takes
`--bt-host vvvv:pppp` to pass the host's USB adapter to the VM (the QEMU
kernel has the Intel firmware too), to pair real controllers and
headphones. The headless renders use a simulated `BtStatus` (`bt-demo`).

## Not done

LE Audio. Codecs, the A2DP sink and HFP/HSP: decision 0021. Bluetooth
volume stays in software like other outputs (decision 0021 says why).
