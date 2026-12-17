# 0047: The system is called Matte

**Decision.** The system is called **Matte**, with its own identity: the
cascade glyph, the drawn wordmark, the Graphite, Chalk and Sky palette
and a voice ([docs/brand.md](../brand.md)). Everything a person reads says
Matte: the screens, the messages, the docs, the name other devices see
(Bluetooth, HDMI-CEC, the hostname), and so do the names only code reads.

**Why.** "TV OS" described a category, not a product: it can't be told
apart from the others, can't be searched for and ties the system to one
kind of screen. Matte is one short word, said the same in English and
French, and its idea (a finish that doesn't shine back at you) is the
system's own: quiet, plain, there when asked.

## What changed

- Every "TV OS" in text: UI strings, errors, Settings' version row, the
  official repository's name (`matte-repo.toml`), docs, comments.
- The name the box gives itself: hostname `matte`, Bluetooth `Matte`, the
  CEC OSD name `Matte` (five bytes, as "TV OS" was). The hostname and the
  Bluetooth name are now the defaults: the viewer can give the box a name
  of its own (decision 0064).
- The boot splash and Home's top bar draw the glyph and the wordmark
  (`Glyph`, `Wordmark`, `Lockup`, generated into `brand.slint` by `tools/brand.py`).
- The design tokens (`theme.slint`, design system 0.2): warm Graphite and
  Chalk neutrals in place of the blue-greys. The blue accent stays, named
  Sky, and is the colour of the glyph's back panel. Focus stays pure white.

- The names only code reads, while the project is in beta and a break
  costs little: crates and binaries (`matte-*`), the `@matte` Slint
  library, the `org.matte.*` varlink interfaces, the `vnd.matte.*` media
  types, the `MATTE_*` environment variables, the `/etc/matte`,
  `/run/matte` and `/usr/share/matte` paths, first-party app ids
  (`matte.files`...), the Buildroot package and defconfigs
  (`matte_<board>_defconfig`), the repository file (`matte-repo.toml`),
  the app package file (`matte-package.toml`) and the release files
  (`matte-<tag>-<board>.img.xz`).
- netd's VPN files now say `# Matte name:`.

This breaks what was built against the old names. A third-party app
depends on `matte-sdk` or `matte-app` instead of `tvos-*`, publishes
`matte-package.toml` or the `vnd.matte.*` OCI types, and its repository
publishes `matte-repo.toml`: until it does, the Store doesn't find it. A
box keeps its data under the old paths, so it is reflashed rather than
updated.

## What didn't, on purpose

- The GitHub repository, and other people's apps and repositories
  (`tvos-encore`): their names are theirs. Jellyfin chose to follow: it
  is now `DimMarr/matte-jellyfin`, image `ghcr.io/dimmarr/matte-jellyfin`
  from its 0.4.3, which the official repository points at.
