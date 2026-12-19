use crate::seccomp;
use crate::spec::{self, Input};
use std::path::PathBuf;
use matte_app_manifest as am;

fn manifest(perms: &str, arch: &str) -> am::Manifest {
    am::parse(
        format!(
            r#"{{"schemaVersion":1,"id":"com.example.player","version":"1.4.2","name":"Example Player",
            "entrypoint":["/app/bin/player","--tv"],"env":{{"RUST_LOG":"info"}},"arch":"{arch}",
            "min_api":{{"ui":1}},"permissions":[{perms}],"limits":{{"memory_mib":256,"pids":64}}}}"#
        )
        .as_bytes(),
    )
    .unwrap()
}

fn input(m: &am::Manifest) -> Input<'_> {
    let base = PathBuf::from("/data/appd/apps/com.example.player");
    Input {
        manifest: m,
        uid: 200_007,
        root_uid: 200_006,
        rootfs: "/run/appd/com.example.player/rootfs".into(),
        data: base.join("data"),
        cache: base.join("cache"),
        sockets: "/run/appd/com.example.player/sockets".into(),
        board: None,
        foreground: true,
        device_name: "Living room TV",
        hostname: "living-room-tv",
        fonts: Some("/usr/share/matte/fonts".into()),
    }
}

/// Golden files: tests/golden/<name>.json. `UPDATE_GOLDEN=1` writes them.
fn golden(name: &str, value: &serde_json::Value) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.json"));
    let text = serde_json::to_string_pretty(value).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{}: missing (UPDATE_GOLDEN=1 cargo test)", path.display()));
    assert_eq!(text, want, "{name} changed: review, then UPDATE_GOLDEN=1");
}

#[test]
fn golden_specs() {
    let m = manifest(r#""storage.shared.media:ro""#, "x86_64");
    golden("media-x86_64", &spec::generate(&input(&m)));
    let m = manifest(r#""network""#, "x86_64");
    golden("network-x86_64", &spec::generate(&input(&m)));
    let m = manifest("", "aarch64");
    let mut i = input(&m);
    i.foreground = false;
    i.fonts = None;
    golden("plain-aarch64-background", &spec::generate(&i));
}

fn rules(p: &serde_json::Value) -> Vec<serde_json::Value> {
    p["syscalls"].as_array().unwrap().clone()
}

fn allowed_unconditionally(p: &serde_json::Value) -> Vec<String> {
    rules(p)
        .iter()
        .filter(|r| r["action"] == "SCMP_ACT_ALLOW" && r.get("args").is_none())
        .flat_map(|r| {
            r["names"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn dangerous_syscalls_are_never_allowed() {
    for net in [false, true] {
        for arch in [am::Arch::X86_64, am::Arch::Aarch64] {
            let p = seccomp::profile(arch, net);
            let all: Vec<String> = rules(&p)
                .iter()
                .filter(|r| r["action"] == "SCMP_ACT_ALLOW")
                .flat_map(|r| {
                    r["names"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|n| n.as_str().unwrap().to_string())
                        .collect::<Vec<_>>()
                })
                .collect();
            for n in seccomp::NEVER {
                assert!(!all.iter().any(|a| a == n), "{n} is allowed");
            }
            // socket and clone only with conditions.
            let unconditional = allowed_unconditionally(&p);
            for n in ["socket", "socketpair", "clone", "clone3", "ioctl"] {
                assert!(!unconditional.iter().any(|a| a == n), "{n} unconditional");
            }
            assert_eq!(p["defaultAction"], "SCMP_ACT_ERRNO");
        }
    }
}

#[test]
fn network_families_follow_the_permission() {
    let families = |net| -> Vec<u64> {
        rules(&seccomp::profile(am::Arch::X86_64, net))
            .iter()
            .filter(|r| {
                r["names"].as_array().unwrap().iter().any(|n| n == "socket")
                    && r["action"] == "SCMP_ACT_ALLOW"
            })
            .map(|r| r["args"][0]["value"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(families(false), vec![1]); // AF_UNIX only
    let mut with = families(true);
    with.sort();
    with.dedup();
    assert_eq!(with, vec![1, 2, 10, 16]); // + AF_INET, AF_INET6, AF_NETLINK
                                      // Never raw: every INET rule pins the type to STREAM or DGRAM.
    for r in rules(&seccomp::profile(am::Arch::X86_64, true)) {
        if r["args"][0]["value"] == 2 || r["args"][0]["value"] == 10 {
            let t = r["args"][1]["valueTwo"].as_u64().unwrap();
            assert!(t == 1 || t == 2, "{r}");
            assert_eq!(r["args"][1]["value"], 0xf);
        }
    }
}

#[test]
fn netlink_is_rtnetlink_only_and_only_with_network() {
    let netlink = |net| -> Vec<serde_json::Value> {
        rules(&seccomp::profile(am::Arch::X86_64, net))
            .into_iter()
            .filter(|r| r["args"][0]["value"] == 16)
            .collect()
    };
    assert!(netlink(false).is_empty(), "no netlink without network");
    let with = netlink(true);
    assert_eq!(with.len(), 2, "raw and dgram, as glibc and others open it");
    for r in with {
        assert_eq!(r["names"], serde_json::json!(["socket"]), "{r}");
        assert_eq!(r["action"], "SCMP_ACT_ALLOW");
        // The protocol pinned to NETLINK_ROUTE: no uevents (15), sock_diag
        // (4), generic netlink (16).
        assert_eq!(r["args"][2]["index"], 2);
        assert_eq!(r["args"][2]["op"], "SCMP_CMP_EQ");
        assert_eq!(r["args"][2]["value"], 0);
        let t = r["args"][1]["valueTwo"].as_u64().unwrap();
        assert!(t == 2 || t == 3, "{r}");
        assert_eq!(r["args"][1]["value"], 0xf);
    }
}

#[test]
fn spec_invariants() {
    let m = manifest(r#""network""#, "x86_64");
    let s = spec::generate(&input(&m));
    assert_eq!(s["process"]["noNewPrivileges"], true);
    for set in [
        "bounding",
        "effective",
        "inheritable",
        "permitted",
        "ambient",
    ] {
        assert_eq!(
            s["process"]["capabilities"][set],
            serde_json::json!([]),
            "{set}"
        );
    }
    assert_eq!(s["root"]["readonly"], true);
    let ns: Vec<&str> = s["linux"]["namespaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["type"].as_str().unwrap())
        .collect();
    assert!(!ns.contains(&"network"), "no network namespace in v1 (O1)");
    for want in ["user", "mount", "pid", "ipc", "uts", "cgroup"] {
        assert!(ns.contains(&want));
    }
    let masked: Vec<&str> = s["linux"]["maskedPaths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    for p in ["/proc/net", "/proc/sys/net", "/sys/class/net"] {
        assert!(masked.contains(&p), "{p}");
    }
    let dests: Vec<&str> = s["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["destination"].as_str().unwrap())
        .collect();
    assert_eq!(
        dests,
        vec![
            "/proc",
            "/dev",
            "/tmp",
            "/run",
            "/data",
            "/cache",
            "/run/dns",
            "/run/matte/fonts",
            "/run/matte/ui.sock",
            "/run/matte/lifecycle.sock"
        ]
    );
    for dir in ["/run/dns", "/run/matte/fonts"] {
        let mount = s["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["destination"] == dir)
            .unwrap();
        assert!(
            mount["options"].as_array().unwrap().contains(&"ro".into()),
            "{dir} read-only"
        );
    }
    // No storage socket without the permission; one with it.
    let m2 = manifest(r#""storage.shared.media:rw""#, "x86_64");
    let s2 = spec::generate(&input(&m2));
    assert!(s2["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["destination"] == "/run/matte/storage.sock"));
    // The DNS servers only with the network permission.
    assert!(!s2["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["destination"] == "/run/dns"));
    // Bind mounts never allow exec or devices.
    for mnt in s["mounts"].as_array().unwrap() {
        if mnt["type"] == "bind" {
            let o: Vec<&str> = mnt["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap())
                .collect();
            assert!(
                o.contains(&"noexec") && o.contains(&"nodev") && o.contains(&"nosuid"),
                "{mnt}"
            );
        }
    }
    let devs: Vec<&str> = s["linux"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        devs,
        vec!["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"]
    );
    // One uid, the app's.
    assert_eq!(
        s["linux"]["uidMappings"],
        serde_json::json!([{"containerID": 0, "hostID": 200_006, "size": 1}, {"containerID": 1000, "hostID": 200_007, "size": 1}])
    );
    // The manifest's env can't come before or replace the system's.
    let env: Vec<&str> = s["process"]["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap())
        .collect();
    assert!(env.contains(&"MATTE_APP_ID=com.example.player"));
    assert_eq!(env.last(), Some(&"RUST_LOG=info"));
}

#[test]
fn gpu_permission_exposes_render_node_and_runtime_only() {
    let m = manifest(r#""gpu""#, "x86_64");
    let s = spec::generate(&input(&m));

    let devs: Vec<&str> = s["linux"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect();
    assert!(devs.contains(&spec::RENDER_NODE), "missing render node: {devs:?}");
    assert!(!devs.iter().any(|d| d.contains("card")), "must never expose DRM card*: {devs:?}");

    let mounts = s["mounts"].as_array().unwrap();
    let gpu_lib = mounts.iter().find(|m| m["destination"] == spec::GPU_LIB_DIR).unwrap();
    let gpu_opts: Vec<&str> = gpu_lib["options"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(gpu_opts.contains(&"ro") && gpu_opts.contains(&"nosuid") && gpu_opts.contains(&"nodev"));

    let sys = mounts.iter().find(|m| m["destination"] == "/sys").unwrap();
    let sys_opts: Vec<&str> = sys["options"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(sys_opts.contains(&"ro") && sys_opts.contains(&"noexec"));

    let env: Vec<&str> = s["process"]["env"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(env.contains(&format!("LD_LIBRARY_PATH={}", spec::GPU_LIB_DIR).as_str()));
    assert!(env.contains(&format!("GBM_BACKENDS_PATH={}/gbm", spec::GPU_LIB_DIR).as_str()));
    assert!(env.contains(&format!("LIBGL_DRIVERS_PATH={}/dri", spec::GPU_LIB_DIR).as_str()));
}

#[test]
fn gpu_apps_receive_the_board_name_only() {
    for (permissions, board, expected) in [
        (r#""gpu""#, "rpi3\n", true),
        (r#""gpu""#, "bad=name", false),
        ("", "rpi3", false),
    ] {
        let m = manifest(permissions, "aarch64");
        let mut i = input(&m);
        i.board = Some(board);
        let spec = spec::generate(&i);
        let env = spec["process"]["env"].as_array().unwrap();
        assert_eq!(env.iter().any(|e| e == "MATTE_BOARD=rpi3"), expected);
    }
}
