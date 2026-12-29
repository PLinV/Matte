# 0028: The app store and its repositories

**Changed since:** `format = 2` is the only one read; an app is a signed
OCI artifact (`oci` and `keys`, decisions 0035 and 0036) the system
installs and sandboxes (decision 0060), not a GitHub release (`source`).

**Decision.** Matte gets a system app, the App Store (`matte.store`), that
installs apps from *repositories*. A repository is one static TOML file,
`matte-repo.toml`, that lists apps; each app points to a GitHub repository
and is installed from that repository's latest release. This decision is
the repository file. The package inside a release (format, checksums,
architectures, installing, updating, removing) is the next one.

**A repository is one static file.** No server, no API of ours: anyone can
host one over HTTPS, and on GitHub it is a file in a repository. Like
Helm's `index.yaml`, it describes a catalog and nothing else.

**The index describes; the release decides.** The index holds what the
store needs to browse: name, summary, colour, icon, where the app's source
is. It holds no version and no download link. The latest release of the
app's GitHub repository is the source of truth for both, so an index never
goes stale and publishing a release is the only step to ship an update.

**TOML, unknown keys refused, versioned.** Same as `app.toml` and the
policy files: a typo doesn't go unnoticed. `format = 1`; a store that finds
a higher one refuses the repository and says why, the way an app of
another protocol version is refused (decision 0022).

**Adding one is typing little.** On a TV, typing costs. `owner/repo` is
the main path and means `matte-repo.toml` at the root of that repository's
default branch (`owner/repo@ref` for a branch or tag); a full `https` URL
works for any host. Only `github:` app sources exist for now; the
`source` syntax leaves room for other forges.

**GitHub's API limit shapes the fetching.** Unauthenticated, the REST API
allows 60 requests an hour per IP, which a TV on a shared network would
spend quickly. So:

- Browsing makes no API call: the index and its pictures are plain
  `raw.githubusercontent.com` fetches, kept on disk with their `ETag`
  (offline browsing, conditional refreshes). A picture kept shows at
  once; its server is asked whether it changed at most once a day.
- The latest release is found without the API, through GitHub's redirect
  `https://github.com/<owner>/<repo>/releases/latest/download/<asset>`,
  for a fixed-name package manifest asset (`matte-package.toml`, the
  package decision's to settle).
- Only the `prerelease` channel needs the API, because `releases/latest`
  skips prereleases: one call for each app that asks for it.

**Where they are kept.** `policy/store.toml` lists the repositories the
system ships with (read-only root). The ones the viewer adds are stored in
`/data/app-data/matte.store/`, as the store is an app like another and they
change at run time. The official repository is `matte-repo.toml` at the root
of this repository.

**Rules.**

- The same `id` in two repositories: both are listed, with their
  repository. Once installed, an app remembers its repository, so updates
  never move to another.
- An `id` that a system app has is dropped, as `apps.toml` already refuses
  it.
- A bad `[[apps]]` entry can't be installed, not fatal: the rest of the
  repository loads. With an id of its own it is still listed, with what
  of it reads; its page says why instead of offering Install. A file that can't be read or has a bad header
  fails the whole repository, listed in the store's settings with why.
- The `id` in the index must be the `app.toml`'s in the package; the
  installer checks it.
- Latest releases are looked up ahead of the viewer: those of the apps
  installed at once, the focused card's next, then the others one at a
  time. They are kept in `releases.json`, so a page opens on its release
  at once; one older than an hour is looked up again behind it, and kept
  if that fails. Install is offered before the release is known: pressed
  then, it waits for the lookup and asks for what it finds. Once it is
  known, the page says whether the app works on this box, and one made for
  another architecture isn't offered (its card says so too).
- Search runs across every repository at once, over what their indexes
  already hold (no request): an app's name, summary, description,
  categories, id and repository. Every word typed must be found; apps
  whose name starts with it come first.

**Trust.** No signatures yet. Trust is the repository's URL and HTTPS, and
installed apps aren't sandboxed (decision 0022): the install screen says
the viewer trusts the repository and the app's author. Checksums come with
the package manifest. Keys can come with a later `format`.

**Not yet.** The package format and the installer, updates, signatures,
repositories on other forges, ratings.

The file is documented in [docs/apps/repository.md](../apps/repository.md).
