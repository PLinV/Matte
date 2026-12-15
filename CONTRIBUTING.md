# Contributing to Matte

[Issues](https://github.com/RichardDorian/tvos/issues) and pull requests are
welcome.

## Reporting a problem

Reports from real hardware are especially useful. Say which board image, PC,
GPU and TV or receiver you use, and what Settings > Diagnostics shows. The
development images (see [Images](#images)) keep logs on the stick: attach
them if you can.

## Getting the code

Clone with the pinned Buildroot submodule and install
[just](https://github.com/casey/just):

```sh
git clone --recurse-submodules https://github.com/RichardDorian/tvos.git
cd tvos
just            # list every task
```

## Working on your PC

Needs a stable Rust no older than `rust-version` in
[`src/Cargo.toml`](src/Cargo.toml), a C compiler, and the development headers
of FFmpeg, libass, alsa-lib, libbluray and libdvdread (libva is optional).

```sh
just test                   # unit tests, the whole workspace
just test -p matte-playback # one crate; arguments go to cargo test
just run-desktop            # every service on this PC, the shell in a window
just screenshots            # render the UI into shots/
```

## Images

Needs [Buildroot's host packages](https://buildroot.org/downloads/manual/manual.html#requirement)
and 15 to 20 GB of disk per board. The first build is long.

```sh
just image              # QEMU image
just run-qemu           # boot it in a window (--gpu virgl: with a 3D GPU)
just smoke              # boot it headless, drive it with keys, check it,
                        # without 3D and with virgl
just libvirt            # install it as a VM in virt-manager

just image intel        # or any board in external/board/
just efi-test intel     # boot it under UEFI in QEMU (no GPU there)
just flash intel /dev/sdX
```

`just image <board>-dev` (`intel-dev`, `rpi5-dev`...) builds a development
variant, with logs on screen and kept on the stick. Development variants and
the QEMU image have a root shell on the serial port; release images have no
shell at all.

Every script and recipe takes options, not environment variables, and
`--help` says which: `just run-qemu --cpus 4 --mem 4G`, `--net bridge`,
`--audio pa`, `--data other.ext4`... While the VM runs, `tools/vm-top.py` in
another terminal shows its CPU, memory and disks live. On the box itself,
Settings > Diagnostics > Show system stats puts CPU, memory, load and
temperature in a corner of the screen:

![Settings, Diagnostics: Show system stats on, its figures in the top left corner](docs/diagnostics.png)

![Home with Show UI frame rate and Show system stats on, both in the top left corner](docs/system-stats.png)

Pushing a tag builds every board's image and attaches it to a
[release](.github/workflows/release.yml). The tag is the version, semver
(`0.3.0`, `0.3.0-beta.4`, `0.3.0-rc.1`): CI writes it into `src/Cargo.toml`
with `tools/version.sh` before building, the one place the whole project
reads it from. Nothing to bump by hand.

## Finding your way

- `src/`: the Rust workspace. `bin/` holds the services and the shell,
  `lib/` the shared crates, `apps/` the system's apps, `ui/` the shell's
  Slint screens. Each crate's `Cargo.toml` `description` says what it does.
- `external/`: the Buildroot external tree (boards, defconfigs, packages).
  `buildroot/` is pinned and never edited.
- `policy/`: what the box supports, as data.
- `api/`: the varlink interfaces of the system APIs.
- `docs/architecture.md`: the overview. `docs/apps/`: writing apps.
- `docs/decisions/`: the decision records.
- `tools/`: configure, flash, test and development scripts.
- `tests/`, `examples/`: test plans and sample apps.

## Decisions

Every behaviour of the box is a decision written down in
[`docs/decisions/`](docs/decisions/), with its reasons. A change to a
documented behaviour updates its decision record in the same pull request; a
new behaviour worth arguing about gets a new one.

## Commits and pull requests

History stays linear and pull requests are not squashed: every commit lands
on `main` as it is, so each one must be reviewable on its own.

- One coherent change per commit, that builds and passes its tests.
- Messages follow [Conventional Commits](https://www.conventionalcommits.org/)
  with a scope: `feat(cec): ...`, `fix(audio): ...`, `docs(readme): ...`.
- Rebase on `main`, never merge it into your branch.
- A fix to an earlier commit of your branch goes into that commit
  (`git commit --fixup <sha>`, then `git rebase -i --autosquash main`), not
  into a new one.

Before opening a pull request, run `just test`, and `just smoke` if it
changes what the box does (boot, services).

[PR-Agent](.github/workflows/pr-agent.yml) posts an AI review when a pull
request opens or leaves draft. The owner and collaborators can ask for more in
a comment: `/review` after new commits, `/ask <question>`, `/help`.

## License

Contributions are under the project's license,
[GPL-3.0-or-later](LICENSE).
