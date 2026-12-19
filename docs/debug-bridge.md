# The debug bridge

A root shell on a Matte box from your computer, over the network, once
you allow that computer on the TV. Development builds only: release images
have neither a shell nor the bridge. Why it works this way is in
[decision 0065](decisions/0065-debug-bridge.md).

## What you need

- A development image: a `<board>-dev` build (`just image intel-dev`,
  `just image rpi4-dev`, ...) or the QEMU image (`just image`), built
  after the bridge was added. Settings > System > Diagnostics has a **Debug bridge**
  page only where it is there.
- The box and the computer on the same network.
- `matte-bridge` on the computer. From the repository, `just bridge ...`
  builds and runs it. To have it anywhere:

  ```sh
  cd src && cargo build --release -p matte-bridge --bin matte-bridge
  cp target/release/matte-bridge ~/.local/bin/
  ```

  It runs on Linux and macOS.

## Connecting

1. On the TV, open **Settings > System > Diagnostics > Debug bridge** and turn on
   **Debug bridge**.
   Below the switch it shows:
   - the command to type, `matte-bridge connect 192.168.1.20`,
   - **Address**, the box's IP address and port (`192.168.1.20:6574`), and
     the box's key (`8C1D 44E0 A9F2 3B76`).
2. On the computer:

   ```sh
   matte-bridge connect 192.168.1.20
   ```

   The first time, it prints the box's key. Check that it matches the one
   in Settings:

   ```
   192.168.1.20:6574: first connection. The box's key is 8C1D 44E0 A9F2 3B76; ...
   Allow this computer on the TV: it shows its key, 3F2A 91C0 77B1 0E5D. Waiting…
   ```

3. On the TV, **Allow this computer?** appears over whatever is on screen.
   It shows your computer's name, its address and its key. That key should
   be the one your terminal just printed.
   - **Always allow this computer**: tick it (OK on the box) so this
     computer isn't asked about again.
   - **Allow**: the shell opens.
   - **Don't allow** (focused first), Back, or no answer within a minute:
     the computer is refused.

You are root, in `/data/bridge/home`. `exit` (or Ctrl-D) ends the shell.
Each shell that starts shows a notification on the TV.

## Running commands

Everything after `--` runs with `sh -c` on the box. Its output comes back
to you, and its exit status becomes `matte-bridge`'s:

```sh
matte-bridge connect 192.168.1.20 -- dmesg | tail          # the pipe runs here
matte-bridge connect 192.168.1.20 -- 'dmesg | tail'        # the pipe runs on the box
matte-bridge connect 192.168.1.20 -- cat /run/log/netd.log
```

A command gets pipes, not a terminal. For a full-screen program, ask for
one with `-t`:

```sh
matte-bridge connect -t 192.168.1.20 -- top
```

Your standard input goes to the command, which is how files are copied:

```sh
# To the box
matte-bridge connect 192.168.1.20 -- 'cat > /tmp/test.mkv' < test.mkv
# From the box
matte-bridge connect 192.168.1.20 -- cat /data/settings.toml > settings.toml
# A folder
tar c policy | matte-bridge connect 192.168.1.20 -- 'tar x -C /tmp'
```

## Options

| | |
|---|---|
| `HOST:PORT` | a port other than 6574 (`debug_bridge_port` in the box's settings.toml) |
| `-t` | a terminal for a command |
| `-T` | no terminal, even for the interactive shell |
| `--name NAME` | what the TV calls this computer (its hostname by default) |
| `matte-bridge key` | this computer's key, as the TV shows it |
| `matte-bridge forget HOST` | forget the box's key at that address (below) |

## Keys and trust

- The box and the computer each have their own key, made the first time:
  `/data/bridge/key` on the box, `~/.config/matte-bridge/key` on the
  computer (`$XDG_CONFIG_HOME`). The connection is encrypted (TLS 1.3).
- **On the box:** the computers allowed always are listed under
  **Settings > System > Diagnostics > Debug bridge**, under Computers always
  allowed. OK on one forgets
  it and ends its shells, and it is asked about again next time. They are
  kept in `/data/bridge/computers.toml`.
- **On the computer:** each box's key is remembered by address in
  `~/.config/matte-bridge/known_boxes`. If another box answers at that
  address, `matte-bridge` refuses it:

  ```
  matte-bridge: the box at 192.168.1.20:6574 isn't the one seen before: ...
  ```

  This is expected after erasing the box's data partition, or when the
  router gives the address to another box. Compare the key with
  Settings > System > Diagnostics > Debug bridge, then:

  ```sh
  matte-bridge forget 192.168.1.20
  ```

Turning **Debug bridge** off closes the port and ends every shell.

## In the QEMU VM

With its default network (`user`) the VM can't be reached from your
computer. Boot it on the host's network instead:

```sh
just run-qemu --net host
```

Settings > System > Diagnostics > Debug bridge then shows the host's own address, because the VM
shares it. Connect to that address from the host or from another machine
on the LAN.

## On the desktop (`just run-desktop`)

bridged runs too, as your user: the shell it gives is your own, not root's.
Turn it on in Settings > System > Diagnostics > Debug bridge, then:

```sh
just bridge connect 127.0.0.1
```

## When it doesn't work

| What you see | What to do |
|---|---|
| No Debug bridge row in System > Diagnostics | The image has no bridge: a release build, or built before the bridge. On the serial shell, `cat /run/log/bridged.log`; `cannot start bridged` in init's log means the binary isn't in the image. |
| `Connection refused` or a timeout | The switch is off, the address is wrong, or the box isn't on your network (the QEMU VM: `--net host`). |
| `Port 6574 can't be used` under the switch | Something else has the port: set `debug_bridge_port` in settings.toml. |
| `not allowed on the TV a moment ago; try again in N s` | It was refused: wait, then ask again. |
| `the TV is asking about another computer` | Another computer is being asked about: try again in a minute. |
| `nobody answered on the TV` | Nobody answered within a minute. |
| `this TV speaks version N of the bridge` | Use the `matte-bridge` from the same version as the box. |
| `isn't the one seen before` | See *Keys and trust*. |

bridged logs every connection, allowed or refused, to
`/run/log/bridged.log`, which development builds also keep in
`/data/log/boot-<n>/bridged.log`.
