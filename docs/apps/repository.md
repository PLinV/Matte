# The repository: matte-repo.toml

An app repository is one TOML file that lists apps for the
[App Store](../decisions/0028-app-store-repositories.md). It describes a
catalog; versions come from each app's OCI repository, and the system
installs them ([decision 0060](../decisions/0060-installing-apps.md)).

```toml
format = 2
name = "Matte Community"
description = "Apps from the community."
homepage = "https://github.com/example/tvos-apps"

[[apps]]
id = "org.example.hello"
oci = "ghcr.io/example/hello"
keys = [{ id = "2026-12", pem = """
-----BEGIN PUBLIC KEY-----
…
-----END PUBLIC KEY-----
""" }]
name = "Hello"
summary = "Says hello."
description = "Longer text for the detail screen."
color = "#6A4BC4"
mono = "He"
icon = "icons/hello.png"
screenshots = ["shots/hello-1.png"]
categories = ["tools"]
channel = "stable"
min_os = "0.4"
```

Unknown keys are refused. `[[apps]]` can be left out: the repository is
then empty.

## The header

| Key | | |
|---|---|---|
| `format` | required | `2`. Any other is refused with why. |
| `name` | required | Shown in the store and in its settings. |
| `description` | | One or two sentences. |
| `homepage` | | `https` URL. |

## An app

| Key | | |
|---|---|---|
| `id` | required | Unique in this repository; lowercase letters, digits, dots and dashes, reverse domain style. The app's [manifest](oci-publishing.md) must have the same. |
| `oci` | required | The OCI repository it is published to, `ghcr.io/owner/app` (no tag). The store has the system install what its `latest` tag points to, by digest ([Publishing a sandboxed app](oci-publishing.md)). |
| `keys` | required | Its cosign public keys: `[{ id = "2026-12", pem = """…""" }]`, `revoked = true` on one that may no longer sign. appd checks every install and launch with them ([decision 0036](../decisions/0036-app-signatures.md)). |
| `name` | required | On the tile and in the store. |
| `summary` | required | One line, on the tile. |
| `color` | required | The tile's colour, `#RRGGBB`; the same as the manifest's so the store's tile matches Home's. |
| `description` | | The detail screen's text. |
| `mono` | | Two letters on the tile when there's no icon; the name's first two by default. |
| `icon` | | A picture (PNG, JPEG, WebP) filling the tile, 16:9: the app's banner. |
| `screenshots` | | Pictures for the detail screen. |
| `categories` | | From the fixed list: `video`, `music`, `games`, `tools`, `other`. |
| `channel` | | `stable` (default): the latest release. `prerelease`: the latest, prereleases included. |
| `min_os` | | The oldest Matte it works on; older systems show it greyed out. |
| `translations` | | Its `name`, `summary` and `description` in other languages, by BCP 47 tag: `[apps.translations.fr]` then `summary = "Dit bonjour."`. What a language leaves out is shown as written; the viewer's language is used, else its base language. |

`icon` and `screenshots` are a path or an `https` URL. A path is relative
to the repository file's URL, so a repository keeps its pictures next to
its index.

## Adding a repository

| Typed | Means |
|---|---|
| `owner/repo` | `matte-repo.toml` at the root of that repository's default branch |
| `owner/repo@ref` | the same, at a branch or tag |
| `https://…` | that file, on any host |

The system's own list is [`policy/store.toml`](../../policy/store.toml); the
viewer's additions are kept in the store's data folder. The official
repository is [`matte-repo.toml`](../../matte-repo.toml) in this repository.

## What is checked

- The header is wrong or the file can't be read: the whole repository
  fails, listed in the store's settings with why.
- An `[[apps]]` entry is wrong (bad id, missing key, unknown category, an
  `id` a system app has): that entry can't be installed; the rest loads.
  With a valid id of its own it is still listed, its page saying why.
- The same `id` twice in one file: the second is skipped.
- The same `id` in two repositories: both are listed, with their
  repository; an installed app keeps the repository it came from.

## Installing

The store asks appd to inspect `<oci>:latest`: the
signature is checked with this file's keys, and the manifest's id must be
the entry's, before anything is downloaded. An app's page says "Works on
this box" once that is known; one published for other architectures only is
marked "Not for this box", and its page says why instead of offering
Install. Install and update then name
the digest it found, so what was checked is what is installed. The store
hands the file to appd at each refresh; appd keeps the keys, so an app
still launches offline, and after its repository is removed from the
store.

## Fetching

Browsing makes no GitHub API call: the file and its pictures are plain
fetches, kept with their `ETag`. The release is what the `latest` tag of
`oci` points to, read by the system with its signature checked and the
payload not downloaded (`dev.mattetv.apps.v1.Inspect`).
