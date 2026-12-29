# 0060: The system installs apps; app stores only ask

**Decision.** Installing, updating and uninstalling sandboxed apps belongs
to the system, not to the App Store. An app store (the App Store today,
others later) asks appd to install an app from a signed OCI artifact,
pinned by digest. appd queues the job and runs it to the end, whether the
store is still open or not: it checks the signature, downloads, converts
and installs (decisions 0036, 0038). Home shows the app as soon as its
manifest arrives, its tile ringed with a circular progress, and a
notification says when it is installed, or why not. The app that asked is
the app's **installer**: only it updates or uninstalls the app, and only
with keys it registered itself. Settings and Home uninstall any sandboxed
app. The App Store's own installer of `.tar.gz` packages (decision 0029)
goes.

## The interface

`dev.mattetv.apps.v1` (`api/dev.mattetv.apps.v1.varlink`, reference in
`docs/apps/api/README.md`), served by appd itself:

| Method | |
|---|---|
| `Install(reference)` → `job` | Queue an install of `registry/repository@sha256:…`. An app this caller installed already is updated, its data kept: there is no separate update. |
| `Uninstall(id)` | An app this caller installed, with its data; stopped first if it runs. |
| `Inspect(reference)` | The manifest and digest of an artifact (a tag too), its signature checked with the caller's keys, payload not downloaded: what a store shows before installing. `NotForThisBox` when the app is for other architectures only, so a store says so before the viewer presses Install. |
| `List()` | The sandboxed apps installed, `mine` when the caller installed them. |
| `Jobs()` | The caller's jobs, with `more` each change. |
| `SetRepositoryKeys(repository, text)` | A repository's file: the keys of its apps (decision 0036), for this caller's installs. |

**Who may call.** A sandboxed app with the `apps.install` permission gets
the socket in its container (`/run/matte/apps.sock`, decision 0039: no
permission, no socket). There is no dialog per install: the permission,
shown when the store itself is installed, is the consent. Each system app
gets one too, at `/run/appd/system/<id>/apps.sock` (root only): system
apps run as the shell's uid, outside a container, so the path is what
names them; the `matte-api` client picks it from `MATTE_APP_ID`.

**Pinned, from a registry.** `Install` takes a digest only: what was
inspected is what gets installed, even if the tag moves meanwhile. `oci:`
paths on the box are refused here (a sandboxed store could name any file);
`matte-appctl` keeps them, on appd's own interface.

## Jobs

- **One queue, one at a time.** Installs share the disk, the network and
  the unpack worker; one after the other is the simplest, and keeps the
  store's lock (decision 0038) the only lock.
- **Persisted, restarted from scratch.** Jobs not ended are in
  `/data/appd/jobs.json`. After a reboot or a crash they run again from
  the beginning: a partial download isn't kept (resuming would need range
  requests and a half-written blob checked twice, for downloads of a few
  tens of MB).
- **States:** `queued`, `downloading` (the manifest is fetched: id, name,
  version known), `installing` (converting), `done`, `failed` with a
  reason in words. Progress is sent at most four times a second.
- **Ended jobs stay listed an hour**, so a store opened again learns how
  its installs went. Not after a restart.
- The same request of the same installer, not ended, is the same job.

## Installers

- appd's database records `installed_by` per app. Apps installed before
  this decision have none and are the App Store's (`matte.store`), the
  only store there was.
- An install request for an app another installer installed fails ("another
  app store installed it"). Otherwise one store could replace another's app
  with one signed by keys it chose.
- **Keys are per installer** (`/data/appd/keys.json`: installer →
  repository → keys). An app is checked, at install and at every launch,
  with its installer's keys only. Keys handed over before this decision
  are the App Store's.
- appd's own interface (`dev.mattetv.appd.v1`, root) acts for the installer
  `system`: `matte-appctl install` and `--repo` use it. Its `Install` is
  queued like the others and followed to its end on the call, as before.

## Home

The shell follows every job (`dev.mattetv.appd.v1.Jobs`). From
`downloading` on, the app has a tile on Home, at the start of the row: its
banner (appd fetches the signed banner layer first, into
`/run/appd/jobs/`) or its colour and letter, under a ring that fills with
the download, then spins while it installs. An update rings the tile the
app has already. The tile opens nothing until the app is installed. At the
end a notification (kept in Quick settings): "Name is installed", or
"Name couldn't be installed: reason"; the tile goes, or becomes the app's.

There is no cancel. An install is a few seconds to a minute, and a store
that wants one can uninstall after.

An app that doesn't accept `launch` (decision 0068) has no tile, before
or after: only the notification.

## Uninstalling

- **Settings › Apps**, on a sandboxed app: Uninstall, after a
  confirmation. System apps have none.
- **Home**, holding OK on a sandboxed app's tile: Uninstall in its options.
- Both use appd's interface (`Uninstall`), which removes any sandboxed app;
  a store uses its own and removes only its apps.
- The app's data and cache go with it (decision 0038), and a running app
  is stopped first.

## Rejected

- **The store installs, appd only verifies** (as before): the install
  dies with the store's connection, and nobody else can show it.
- **A confirmation dialog per install** for third-party stores: the
  permission already says what the store does, and a dialog per app on a
  TV is a chore that teaches pressing OK.
- **Updates decided by the system.** A store knows its catalogue and its
  release channel; the system would have to read every store's. A store
  that wants automatic updates asks for them.
- **Dropping the legacy packages later.** Keeping two installers means
  two trust models. An app comes back by being published as an OCI
  artifact (`oci = …`). The apps installed from packages went with the
  rest of the unsandboxed app system (decision 0022).
