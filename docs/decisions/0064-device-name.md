# 0064: The box's name, chosen in Settings

**Problem.** Every box was called the same: hostname `matte`, Bluetooth
`Matte` (decision 0047). With two boxes in a home, the router's device
list, Tailscale and a phone's Bluetooth list show two "Matte" that can't
be told apart, and nothing says which room each one is in.

## Decision

- **One name, typed in Settings > System > Name**, the first row of About
  (`device_name` in the settings file). Up to 63 characters, any letters,
  spaces and punctuation, no control characters, trimmed. Empty, or
  "Matte" typed again, is the default: the key is then left out of the
  file. A name in the file that couldn't have been typed (edited by hand)
  counts as the default.
- **The hostname is made from it** (`matte_settings::hostname_of`), as
  RFC 1123 wants one: lowercase ASCII letters, digits and hyphens, 63 at
  most, no hyphen first or last. Letters lose their accents (Unicode
  NFKD, then the combining marks dropped; `ß`, `æ`, `œ`, `ø`, `ł`, `đ`,
  `þ` spelled out), apostrophes go, and anything else between two words
  becomes one hyphen: "Télé de Léa" is `tele-de-lea`, "Paul's TV" is
  `pauls-tv`. A name with nothing left (only symbols, or a script with no
  Latin letters) gives `matte`. The Name row shows the hostname under the
  name, so the viewer knows what the router lists.
- **netd sets the hostname.** init still sets the one in services.toml
  (`matte`) at boot; netd, which runs as root, sets the chosen one before
  it manages any link, so the first DHCP request already carries it
  (option 12). It then follows the settings file: when the name changes,
  it sets the new hostname and every link holding a lease renews it at
  once (a REQUEST to its server, as RFC 2131 lets a client do at any
  time), so the router shows the new name within a second instead of at
  the next renewal. A server that doesn't answer that early renewal gets
  the name with the next one; one that refuses it (NAK) takes the address
  back, and netd asks for a new lease, as for any renewal. A link still
  getting its lease renews it as soon as it has it: the exchange may have
  started with the old name.
- **Tailscale** gets the hostname when netd starts tailscaled. A name
  changed while it runs is sent the next time it starts (a reboot, or the
  VPN switched off and on).
- **btd names the Bluetooth adapter** (its `Alias` in BlueZ) after the
  box, when it finds the adapter and whenever the name changes: phones and
  speakers list the box by its name, and Settings > Remotes & devices'
  "This box" row shows it. A name BlueZ refuses is asked once per name,
  not at every wake. `main.conf`'s `Name = Matte` stays the name before
  btd runs.

## Not yet

- **The HDMI-CEC name** (the TV's input list) stays `Matte`. It is at
  most 14 ASCII bytes and set when cecd claims its logical address, so a
  new one needs the address claimed again; and nothing here can test it
  without a TV.
- **Sandboxed apps** still see the hostname `app` in their container
  (decision 0037) and have no API for the name. An app that announces the
  box (Spotify Connect, a media server client) would read it through an
  API of its own, not the container's hostname: the name is the viewer's,
  so which apps may read it is a permission question for that API.
