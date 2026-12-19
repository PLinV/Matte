# 0037: The app sandbox: crun, started by appd, no systemd

**Decision.** Every app installed from an OCI artifact (decision 0035) runs
in a container: an OCI runtime spec generated from its manifest by a pure
function (`matte-sandbox`, `src/lib/sandbox`, golden-tested), run with
`crun`. System apps (Files, Settings, the App Store, Discs, IPTV)
are not containerized; they are registered in appd with `class: system`
and keep running as they do (decision 0022).

**Board-specific GPU settings.** For apps with the GPU permission, appd
passes the board name from `/etc/matte/board` as `MATTE_BOARD`. This lets
one ARM64 app adapt rendering and playback to the Pi model. Missing or
invalid names are omitted. The host file stays outside the sandbox.

**No systemd** (decision 0006 stands; the plan asked for transient units).
`matte-appd` is a service of `services.toml`, and it is crun's parent:
it starts `crun run` for an app, waits for it, kills it with `crun kill`,
freezes it with `crun pause`. What systemd would have given is done by
hand, and is small: crun creates the app's cgroup itself
(`linux.cgroupsPath = /matte/apps/<id>`), init mounts cgroup2 on
`/sys/fs/cgroup` and enables the `memory pids cpu` controllers for
`/matte`. Logs go to `app-<id>.log` in init's log directory (`MATTE_LOG_DIR`: `/run/log`, or `/data/log/boot-<n>` on a development build), moved to `.log.1` at launch past 1 MiB.

**The container** (from section 4.3 of the plan, unchanged unless said):

- Namespaces: user, mount, pid, ipc, uts, cgroup; the uts namespace has
  the box's hostname, and `MATTE_DEVICE_NAME` its name (decision 0064).
  **Not network**: apps share the host's (open question O1, decided for
  v1).
- User namespace with two mappings: uid/gid 1000 inside, which the app
  runs as, is the app's own host uid; 0 inside is a second host uid of the
  app's that owns nothing (runtimes need root mapped to set the container
  up; with no capability and `no_new_privs` the app can never become it).
  appd allocates the pair from 200000 up, stores it, never gives it to
  another id. The payload's files are root's inside, readable, never
  writable (read-only erofs).
- `noNewPrivileges`, no capability in any set, `oomScoreAdj` set by appd.
- Mounts and only these: `/` the payload's erofs, read-only; `/data` and
  `/cache` bound from the app's folders (decision 0038); `/run` a small
  tmpfs holding `/run/matte/<api>.sock` for each granted API (bound from
  appd's per-app socket folder); `/proc`; `/dev` a tmpfs with `null`,
  `zero`, `urandom` (and `random`, its alias) only; `/tmp` a 64 MiB tmpfs.
- Masked: the OCI defaults (`/proc/kcore`, `/proc/keys`, ...) plus
  `/proc/net`, `/proc/sys/net`, `/sys/class/net`. `/sys` itself is not
  mounted at all, except read-only with `gpu` (below). **Known hole, v1:** `/proc/net` is a link to
  `/proc/self/net`, so the mask only hides it for the container's first
  process; any process can still read the host's sockets and interfaces in
  its own `/proc/<pid>/net`. No procfs option hides a per-process entry
  (`subset=pid` keeps them, and drops `/proc/meminfo` and `/proc/cpuinfo`
  which libraries read). Only a network namespace closes it, which is O1's
  later step. `tests/apps/escape.sh` reports it as *known*, not as a pass.
- Seccomp: an allowlist derived from crun/podman's default, without the
  syscalls that need capabilities we never grant, and without `ptrace`,
  `process_vm_*`, `personality` except the default persona, `userfaultfd`,
  `bpf`, `perf_event_open`, keyring calls, `mount` family, `unshare`/
  `setns`/`clone` with namespace flags. `socket()` is allowed for
  `AF_UNIX` only; with `network`, also `AF_INET`/`AF_INET6` with
  `SOCK_STREAM`/`SOCK_DGRAM` (flags masked), and `AF_NETLINK` with
  `SOCK_RAW`/`SOCK_DGRAM` and protocol `NETLINK_ROUTE` only (see
  *Addendum: rtnetlink*). Other netlink protocols, `AF_NETLINK` without
  `network`, `AF_PACKET`, `AF_VSOCK`, `AF_BLUETOOTH`, raw sockets: always
  refused (`EPERM`, the default action). Default action
  `ERRNO(EPERM)`, so a library probing a syscall gets an error, not a kill.
- cgroup v2: `memory.max` = `limits.memory_mib`, `memory.swap.max` = 0,
  `pids.max` = `limits.pids`, `cpu.weight` 100 on screen, 20 frozen.
- Suspend is `crun pause` (cgroup freezer); a frozen app gets the highest
  `oom_score_adj` so the kernel kills it before the app on screen.

**Abstract Unix sockets and signals.** With the host network namespace
an app can connect to any `@name` socket. Matte's own services use paths
in `/run/matte` only; `tools/audit-sockets.sh` lists listening sockets in a
booted image and fails on an abstract or a TCP/UDP listener not in its
list. On kernels with Landlock ABI 6 (6.12+), appd puts crun in a Landlock
domain scoped for abstract Unix sockets and signals
(`LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET | LANDLOCK_SCOPE_SIGNAL`) right
before it starts it. A Landlock domain is inherited by every child, so the
app's processes can't connect to an abstract socket or signal a process
created outside it. crun itself has no Landlock support, and a program of
ours inside the image would have to be static (payloads bring their own
libraries, none of ours): scoping crun from outside needs neither.

**Kernel.** The images had none of it. `external/board/common/linux.fragment`
now turns on: `NAMESPACES` (`USER_NS`, `PID_NS`, `IPC_NS`, `UTS_NS`,
`CGROUPS` + `MEMCG`, `CGROUP_PIDS`, `CGROUP_FREEZER` (v2 freezer is in
core), `CGROUP_SCHED`), `SECCOMP` + `SECCOMP_FILTER`, `EROFS_FS`,
`BLK_DEV_LOOP`, `FS_VERITY`, `QUOTA` + `QFMT_V2`, `SECURITY_LANDLOCK`
with `LSM="landlock"`, `BPF_SYSCALL` and `CGROUP_BPF` (later network
hardening). `tools/check-kernel.sh <.config>` fails on any required one
missing, prints the optional ones.

| Feature | Without it |
|---|---|
| user namespaces, seccomp, cgroup v2, erofs, loop | No sandboxed app runs: appd refuses to launch, says why |
| fs-verity | Refused too: the payload can't be trusted at rest |
| Landlock ABI 6 | Runs; abstract sockets are not scoped (audit still applies). Logged once |
| project quotas | Runs without a disk limit; logged once (decision 0038) |
| cgroup BPF | Nothing yet (later hardening) |

**Why crun.** C, small (one binary, ~400 KB), in Buildroot, cgroup v2
and seccomp through libseccomp, `pause`/`resume`. youki would be Rust but
isn't in Buildroot and brings more weight.

**Addendum (phase 5): DNS.** An app with `network` needs the box's DNS
servers. netd writes them to `/run/dns/resolv.conf`, a folder holding
nothing else (the host's `/etc/resolv.conf` links there); the sandbox
mounts `/run/dns` read-only at the same path with the `network`
permission, and every payload gets `/etc/resolv.conf` as a link to it at
conversion (a payload can't bring its own). A file bind mount wouldn't do:
netd replaces the file by renaming, which a bind mount of the old one
would never see. Which servers the file lists (the network's, IPv6's,
typed in Settings, a VPN's) is decision 0051. Certificates are the app's own (no `/etc/ssl` from the
host): bundle the roots (`webpki-roots`) or a `cert.pem` in the payload.

## Addendum: the box's fonts

Inter and Space Grotesk have no Japanese, Korean or Chinese; the image's
Noto Sans CJK has (decision 0061), but it is 16 MB, so it isn't in each
payload. Every app gets the image's fonts folder (`/usr/share/matte/fonts`)
read-only at `/run/matte/fonts`, named by `MATTE_FONT_DIR`, which
`matte_app::fonts` reads: under `/run` because the payload's erofs is
read-only, so no folder can be made in it to mount on. Without it, apps
showed nothing of a name in those scripts. Fonts only: nothing of the
box's to read beyond what the image ships to everyone.

## Addendum: rtnetlink with `network`

`getifaddrs()` and `if_nameindex()` ask rtnetlink for the interfaces and
their addresses, and nothing else gives them: glibc has no fallback, and
`/sys/class/net` is masked. Without them, mDNS and every other local
discovery fails (Spotify Connect's Soloist, for one, calls `getifaddrs`
for its zeroconf). So an app with the `network` permission may open
`socket(AF_NETLINK, SOCK_RAW or SOCK_DGRAM, NETLINK_ROUTE)`; the protocol
is pinned, so uevents, `sock_diag` and generic netlink stay refused.

It reads only. The app shares the host's network namespace, which the
initial user namespace owns, and has no capability there: the kernel
refuses every `RTM_NEW*`/`RTM_DEL*`/`RTM_SET*` with `EPERM`, whatever
seccomp says (`tests/apps/escape.sh` checks an address and a link). What
it reads (links, addresses, routes, neighbours) every process can read
already in its own `/proc/<pid>/net` (the known hole above), so it opens
nothing new; a network namespace (O1) would close both.

## Addendum: the `gpu` permission

Some apps can't draw in software at
the screen's rate: a web engine (Cobalt) draws its UI with OpenGL ES. With
`gpu` in its manifest, an app also gets:

- `/dev/dri/renderD128`, the render node, and a device rule for it alone
  (`c 226:128`). Never a primary node (`card*`): it can't set modes or read
  the screen.
- The box's GPU userspace: the system's `/usr/lib` mounted read-only
  (`nosuid`, `nodev`) at `/run/matte/gpu/lib`, with `LD_LIBRARY_PATH`,
  `GBM_BACKENDS_PATH`, `LIBGL_DRIVERS_PATH` and `LIBVA_DRIVERS_PATH`
  pointing there. Mesa and the VA-API drivers then match the box's kernel
  and GPU, and a payload carries none (they would go stale with updates).
  Whole `/usr/lib`, because Mesa brings its own dependencies (libdrm,
  LLVM, expat, zlib); it is the image's, public, read-only.
- `/sys` read-only: libdrm and Mesa find the GPU's PCI ids through it. The
  network masks above still apply.

The app draws into GBM buffers and gives them to the shell as DMA-BUFs
(`org.matte.ui.v1` `AttachDmabuf`, 1 to 4 planes, at most 3 buffers). The
shell imports each as an EGLImage and composes it without copying; it
never maps them for the CPU. `GetRenderNode` returns the node only when
the app has `gpu` and the shell draws with the GPU; otherwise null, and the
app draws into memfds as every other app does.

The cost, which is why it is a permission and not the default: the render
node is the kernel GPU driver's ioctl surface, the largest one an app can
reach; GPU memory isn't always charged to `memory.max` (it depends on
the driver); and `/sys` shows the
box's hardware. An app asks for it in its manifest, where the Store and
reviewers see it.
