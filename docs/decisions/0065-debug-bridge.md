# 0065: The debug bridge, a root shell over the network in development builds

**Problem.** Working on a box means a root shell on it. Development builds
have one on the serial port (`serial-shell`), but most boxes on a desk have
no serial cable plugged in (a Raspberry Pi's UART, an Intel NUC has none),
and logs (`just hw-logs`) only come off the stick afterwards. A shell over
the network is what a developer reaches for; an open root port on a TV is
what nobody wants.

## Decision

- **Development builds only.** `matte-bridged` is in images with
  `BR2_PACKAGE_MATTE_DEBUG_BRIDGE` (set by `dev.fragment`, next to the
  serial shell's BusyBox), started from the dev overlay's
  `services.d/debug-bridge.toml`. Release images have no shell to give and
  no bridge: neither the binary nor the service.
- **Off until turned on, on the box.** Settings > System > Diagnostics > Debug
  bridge (`debug_bridge` in settings.toml) opens TCP port 6574
  (`debug_bridge_port`, only in the file), IPv4 and IPv6. Off, nothing
  listens; turning it off ends every shell open. The page (and its row) is only there
  where bridged runs. It shows the address and port to type
  (`192.168.1.20:6574`), the command for the computer, and the box's key.
- **The viewer allows each computer, on the TV.** A computer the box
  doesn't know is shown in a dialog over whatever is on screen, the screen
  woken if it slept: its name, address and key, *Always allow this
  computer* (a checkbox), *Allow*, *Don't allow* (focused first). Back,
  or the dialog closed any other way, is no. Nobody answering within a
  minute is no. One computer is asked about at a time; an address refused
  can't ask again for 30 s, so nobody on the network can keep the TV
  asking. Every shell that starts is a toast kept in the notifications.
- **Keys, not passwords.** Each side has an Ed25519 key, made the first
  time (`/data/bridge/key` on the box, `~/.config/matte-bridge/key` on the
  computer). They speak TLS 1.3 with raw public keys (RFC 7250): rustls
  and ring, already in the image. The handshake proves each side holds its
  key; what the key may do is decided after it. A computer is known by its
  key's SHA-256: *Always allow* keeps that in `/data/bridge/computers.toml`,
  and Settings lists those computers (OK forgets one, and ends its
  shells). The TV and the computer show the first 64 bits ("3F2A 91C0 77B1
  0E5D") to compare by eye.
- **The computer remembers the box** by address, the first time
  (`known_boxes`), and refuses one whose key changed (another box at that
  address, or its data partition erased) until `matte-bridge forget`.
- **A root shell, as ssh gives one.** `matte-bridge connect HOST` opens a
  login shell (`/bin/sh -l`) on a terminal; `matte-bridge connect HOST --
  COMMAND` runs `sh -c COMMAND` on pipes, its exit status the command's,
  stdin passed on (`cat > /tmp/x < file` copies a file). `-t` gives a
  command a terminal (`top`). The shell runs as root in a session of its
  own, with a clean environment and `/data/bridge/home` as home; it is
  hung up, then killed, when the computer goes. bridged mounts devpts at
  /dev/pts the first time a terminal is needed: nothing else on the box
  uses one.
- **Only the shell answers.** The answer goes through bridged's socket
  (`BridgeRequest::Answer`), in /run/matte like every service's: sandboxed
  apps don't see it.

How to use it: [docs/debug-bridge.md](../debug-bridge.md).

## Not done

- No file transfer or port forwarding of its own: commands and pipes cover
  copying, `socat` through a shell the rest.
- No discovery (mDNS): the address is on the TV, where the viewer allows
  the computer anyway.
