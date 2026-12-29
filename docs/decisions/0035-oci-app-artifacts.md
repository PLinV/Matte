# 0035: Apps are OCI artifacts; the manifest is the config blob

**Decision.** A sandboxed app is published as an OCI artifact
(`artifactType: application/vnd.matte.app.v1`) in any OCI registry, ghcr.io
for the official repository. It replaces the GitHub release tarball and
`matte-package.toml` of decision 0029 for apps that run in the new sandbox
(decision 0037). This is the first decision of the new app system planned
in `matte-app-system-migration-plan.md`; `docs/legacy-app-system.md` says
what it replaces.

```
manifest  application/vnd.oci.image.manifest.v1+json
  config  application/vnd.matte.app.config.v1+json     the app manifest
  layers  application/vnd.matte.app.payload.v1.tar+zstd  exactly one
          application/vnd.matte.app.icon.v1+png         exactly one
          application/vnd.matte.app.banner.v1+png       one with `launch`
```

**Several architectures: an OCI index.** An app built for x86_64 and
aarch64 publishes one manifest per architecture, each signed by its own
digest, and an OCI index (`application/vnd.oci.image.index.v1+json`) of
them, each entry with its `platform` (`linux`, `amd64` or `arm64`). A
tag (`latest` included) can name the index: the registry client
(`matte-oci`) then takes the index's manifest for the box's architecture,
checks it against the digest the index gives, and hands on that manifest.
Everything after it (signature, arch check, install) sees one manifest,
as before. No entry for the box: the app is for other boxes, which an
app store says before it offers to install (decision 0060), as for one
artifact with another `arch`. An index in an index is refused. A box older than this reads no index: an app that moves
its `latest` to one can't be installed or updated there.

**The manifest is the config blob, not a layer.** It is small (64 KiB at
most) and comes with the OCI manifest in two requests, so `matte-appctl
inspect` and the App Store can show an app's permissions and check its
signature (decision 0036) before a byte of the payload is downloaded. A
layer would have to be found by media type and fetched like any other
blob, for nothing.

**The app manifest** (JSON, `matte-app-manifest`, `src/lib/app-manifest`,
JSON Schema in `docs/apps/oci-manifest.schema.json`):

| Key | | |
|---|---|---|
| `schemaVersion` | required | `2` (decision 0068), or `1`. Another one is refused with why. |
| `id` | required | As `app.toml`'s: lowercase reverse domain, 3 to 128 bytes. |
| `version` | required | `MAJOR.MINOR.PATCH`, numbers only: updates compare them. |
| `name` | required | 1 to 64 characters. |
| `entrypoint` | required | Absolute path inside the payload, then its arguments. At most 64 entries. |
| `env` | | At most 64 variables; names `[A-Z_][A-Z0-9_]*`, never `MATTE_*`, `LD_*` or `PATH`: the system sets those. |
| `arch` | required | `x86_64` or `aarch64` (Rust's names, as 0029). |
| `min_api` | required | The lowest version of each API it needs (`ui`, `lifecycle`, `storage`). An API the box doesn't serve at that version fails the install. |
| `permissions` | | A closed list (below). An unknown one fails the install. |
| `limits` | required | `memory_mib` (16 to 2048), `pids` (8 to 1024). |
| `color`, `mono` | | As `app.toml` (decision 0022): Home's tile's colour and two letters. |
| `intents` | | Version 2 (decision 0068): the intents it accepts, `launch` for a tile. |
| `handles` | | Version 1 only: the links it opens. Such an app always has a tile. |

Unknown keys are refused at every level (`deny_unknown_fields`), as every
format of Matte.

**Permissions v1:** `storage.shared.media:ro`, `storage.shared.media:rw`
(the viewer's drives, through the storage API), `network`. `ui`,
`lifecycle`, the private data and cache folders are every app's and are not
written. The plan's example lists `"ui"`; it is accepted and means nothing,
so a manifest written from it still installs.

**The payload** is one tar, zstd-compressed, whose root is the container's
`/`. Regular files, folders and symlinks (relative or absolute, resolved
inside the image by the kernel). Hard links, devices, FIFOs and sockets
are refused; modes are normalized to `0644`/`0755` (no setuid, nothing
writable), owner root. It must be
self-contained (glibc or static), as 0029 already asked. The system adds
the folders the sandbox mounts over (`/data`, `/cache`, `/tmp`, `/proc`,
`/dev`, `/run`, `/sys`, `/.matte`) at conversion, and refuses a payload that brings any of them (decision 0038), so the app doesn't need to.

**Why not keep app.toml.** The OCI config blob is JSON by the spec's
tooling, and `oras push --config` takes it as is. Only system apps keep `app.toml`: they are not OCI artifacts (decision 0037).

**Publishing:** `docs/apps/oci-publishing.md` (`oras push` + `cosign sign
--key`).

**Addendum (phase 5): the banner is a layer.** Home's tile picture can't
be a path in the payload: the payload is an erofs image mounted only while
the app runs. It is an optional second layer instead
(`application/vnd.matte.app.banner.v1+png`, a 16:9 PNG, 1 MiB at most):
signed with the rest, since the OCI manifest names its digest; fetched
after the signature checks, digest checked, kept next to the manifest
(`banner.png`), and decoded by the shell with the bounded decoder it uses
for every picture. The manifest's `banner` and `icon` keys are gone (no
app was published with them). `matte-appctl pack --banner <png>` adds it;
with oras, a second file `banner.png:application/vnd.matte.app.banner.v1+png`.

**Addendum (decision 0068): the icon is a layer too**
(`application/vnd.matte.app.icon.v1+png`, a square PNG, 1 MiB at most),
kept as `icon.png` beside the banner. From `schemaVersion` 2 the icon is
required, and the banner is with a `launch` intent. The layers may come in
any order.

**Addendum (phase 5): `latest`.** The App Store installs what an app's
`latest` tag points to, resolved to a digest when it is inspected; that
digest is what it installs, so what was checked is what is installed.
