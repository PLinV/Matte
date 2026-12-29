//! `dev.mattetv.apps.v1` end to end, unprivileged (decision 0060): a system
//! app's socket, installs queued and run by appd from a registry, each
//! store with its own keys, only the installer uninstalling.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;
use matte_api::apps::*;
use matte_api::rpc::{self, CallError, Reply};
use matte_api::{Connection, Empty};
use matte_app_trust::sign::KeyPair;
use matte_appstore::pack::{self, Signature};
use matte_oci::testing::TestRegistry;

const ID: &str = "com.example.player";
const STORE: &str = "matte.store";
const OTHER: &str = "matte.files";

fn mkfs() -> Option<PathBuf> {
    let p = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../output/qemu/host/bin/mkfs.erofs"
    ));
    p.exists().then_some(p)
}

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn call<R: serde::de::DeserializeOwned>(
    sock: &Path,
    method: &str,
    p: impl serde::Serialize,
) -> Result<R, CallError> {
    let mut c = Connection::connect(sock).unwrap();
    rpc::call::<_, R>(&mut c, method, &p, &[]).map(|r| r.parameters)
}

fn remote(e: CallError) -> String {
    match e {
        CallError::Remote(f) => f.error,
        e => panic!("{e}"),
    }
}

fn system_app(dir: &Path, id: &str) {
    let d = dir.join("sys").join(id);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("app.toml"),
        format!("id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\n"),
    )
    .unwrap();
}

/// appd with everything under `dir`, once it serves its system apps, and
/// its runtime folder.
fn daemon(dir: &Path, mkfs: &Path, registry: &str) -> (Daemon, PathBuf) {
    let run = dir.join("run");
    let admin = dir.join("appd.varlink");
    let d = Daemon(
        Command::new(env!("CARGO_BIN_EXE_matte-appd"))
            .args(["--unprivileged", "--root"])
            .arg(dir.join("root"))
            .arg("--run")
            .arg(&run)
            .arg("--socket")
            .arg(&admin)
            .arg("--service-dir")
            .arg(dir.join("services"))
            .arg("--system-apps")
            .arg(dir.join("sys"))
            .arg("--mkfs")
            .arg(mkfs)
            .args(["--insecure", registry])
            .spawn()
            .unwrap(),
    );
    let ready = |id: &str| run.join("system").join(id).join("apps.sock").exists();
    for _ in 0..100 {
        if admin.exists() && ready(STORE) && ready(OTHER) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    (d, run)
}

#[test]
fn a_store_installs_and_uninstalls_through_the_system() {
    let Some(mkfs) = mkfs() else {
        eprintln!("no mkfs.erofs (make host-erofs-utils): skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("matte-appd-apps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    system_app(&dir, STORE);
    system_app(&dir, OTHER);

    let key = KeyPair::generate();
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("app/bin")).unwrap();
    std::fs::write(src.join("app/bin/player"), "v1").unwrap();
    let layout = dir.join("oci");
    let manifest = format!(
        r##"{{"schemaVersion":1,"id":"{ID}","version":"1.0.0","name":"Player","entrypoint":["/app/bin/player"],
        "arch":"x86_64","min_api":{{"ui":1}},"limits":{{"memory_mib":64,"pids":16}},"color":"#204060"}}"##
    );
    pack::artifact(
        &layout,
        "1.0.0",
        manifest.as_bytes(),
        &pack::zstd(&pack::tar_dir(&src).unwrap()),
        "r",
        Signature::Referrer(&key),
    )
    .unwrap();
    let reg = TestRegistry::start(&layout, true);
    let repository = format!("{}/example/player", reg.host);

    let (_d, run) = daemon(&dir, &mkfs, &reg.host);
    let admin = dir.join("appd.varlink");
    let store = run.join("system").join(STORE).join("apps.sock");
    let other = run.join("system").join(OTHER).join("apps.sock");

    // Home's view of every job.
    let mut home = Connection::connect(&admin).unwrap();
    rpc::send_call(&mut home, matte_api::appd::JOBS, &Empty {}, true, &[]).unwrap();
    let first: Reply<matte_api::appd::JobsReply> = rpc::recv_reply(&mut home).unwrap();
    assert!(first.parameters.jobs.is_empty());

    // A tag isn't an install; a path on the box isn't either.
    let tag = Reference {
        reference: format!("{repository}:1.0.0"),
    };
    let e = call::<InstallReply>(&store, INSTALL, tag.clone()).unwrap_err();
    assert_eq!(remote(e), ERROR_NOT_PINNED);
    let e = call::<InspectReply>(
        &store,
        INSPECT,
        Reference {
            reference: format!("oci:{}:1.0.0", layout.display()),
        },
    )
    .unwrap_err();
    assert_eq!(remote(e), ERROR_FAILED);

    // Keys are the store's own.
    let e = call::<InspectReply>(&store, INSPECT, tag.clone()).unwrap_err();
    assert_eq!(remote(e), ERROR_NOT_VERIFIED);
    let text = format!(
        "format = 2\nname = \"t\"\n[[apps]]\nid = \"{ID}\"\noci = \"{repository}\"\nkeys = [{{ id = \"k\", pem = \"\"\"\n{}\"\"\" }}]\n",
        key.public_pem()
    );
    call::<Empty>(
        &store,
        SET_REPOSITORY_KEYS,
        SetRepositoryKeys {
            repository: "official".into(),
            text,
        },
    )
    .unwrap();
    let e = call::<InspectReply>(&other, INSPECT, tag.clone()).unwrap_err();
    assert_eq!(remote(e), ERROR_NOT_VERIFIED, "another store's keys");
    let i: InspectReply = call(&store, INSPECT, tag).unwrap();

    // The install is queued; the store follows it, then goes away: appd
    // goes on.
    let pinned = Reference {
        reference: format!("{repository}@{}", i.digest),
    };
    let mut watch = Connection::connect(&store).unwrap();
    rpc::send_call(&mut watch, JOBS, &Empty {}, true, &[]).unwrap();
    let _: Reply<JobsReply> = rpc::recv_reply(&mut watch).unwrap();
    let job = call::<InstallReply>(&store, INSTALL, pinned.clone()).unwrap().job;
    let r: Reply<JobsReply> = rpc::recv_reply(&mut watch).unwrap();
    assert_eq!(r.parameters.jobs[0].job, job);
    drop(watch);

    // Home sees it to its end, with the app's name and colour.
    let mut states = Vec::new();
    let end = loop {
        let r: Reply<matte_api::appd::JobsReply> = rpc::recv_reply(&mut home).unwrap();
        let j = r.parameters.jobs[0].clone();
        assert_eq!(j.installer, STORE);
        states.push(j.state);
        if j.state.ended() {
            break j;
        }
    };
    assert_eq!(end.state, State::Done, "{:?}", end.error);
    assert_eq!(end.name.as_deref(), Some("Player"));
    assert_eq!(end.color.as_deref(), Some("#204060"));
    assert!(states.contains(&State::Downloading));

    // Its result is there for the store when it comes back.
    let jobs: JobsReply = call(&store, JOBS, Empty {}).unwrap();
    assert_eq!(jobs.jobs.len(), 1);
    assert_eq!(jobs.jobs[0].state, State::Done);
    assert_eq!(jobs.jobs[0].id.as_deref(), Some(ID));
    let jobs: JobsReply = call(&other, JOBS, Empty {}).unwrap();
    assert!(jobs.jobs.is_empty(), "another store's");

    let mine = |sock: &Path| {
        let l: ListReply = call(sock, LIST, Empty {}).unwrap();
        l.apps.iter().map(|a| (a.id.clone(), a.mine)).collect::<Vec<_>>()
    };
    assert_eq!(mine(&store), vec![(ID.to_string(), true)]);
    assert_eq!(mine(&other), vec![(ID.to_string(), false)]);

    // Only its installer uninstalls it.
    let id = Id { id: ID.into() };
    let e = call::<Empty>(&other, UNINSTALL, id.clone()).unwrap_err();
    assert_eq!(remote(e), ERROR_NOT_YOURS);
    call::<Empty>(&store, UNINSTALL, id.clone()).unwrap();
    assert!(mine(&store).is_empty());
    let e = call::<Empty>(&store, UNINSTALL, id).unwrap_err();
    assert_eq!(remote(e), ERROR_NO_SUCH_APP);
}

/// An app published for other architectures only, as one artifact or as an
/// index without this box's: a store learns it before it offers to install.
#[test]
fn an_app_for_other_boxes_is_said_so_before_installing() {
    let dir = std::env::temp_dir().join(format!("matte-appd-arch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    system_app(&dir, STORE);
    system_app(&dir, OTHER);
    let (arch, platform) = match std::env::consts::ARCH {
        "x86_64" => ("aarch64", "arm64"),
        _ => ("x86_64", "amd64"),
    };
    let key = KeyPair::generate();
    let layout = dir.join("oci");
    let manifest = format!(
        r##"{{"schemaVersion":1,"id":"{ID}","version":"1.0.0","name":"Player","entrypoint":["/app/bin/player"],
        "arch":"{arch}","min_api":{{"ui":1}},"limits":{{"memory_mib":64,"pids":16}},"color":"#204060"}}"##
    );
    let digest = pack::artifact(
        &layout,
        "1.0.0",
        manifest.as_bytes(),
        b"payload",
        "r",
        Signature::Referrer(&key),
    )
    .unwrap();
    let index = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": matte_oci::OCI_INDEX,
        "manifests": [{
            "mediaType": matte_oci::OCI_MANIFEST,
            "digest": digest,
            "size": 1,
            "platform": {"architecture": platform, "os": "linux"},
        }],
    }))
    .unwrap();
    matte_oci::Layout::create(&layout, "2.0.0")
        .unwrap()
        .put_manifest(&index, Some("2.0.0"))
        .unwrap();
    let reg = TestRegistry::start(&layout, true);
    let repository = format!("{}/example/player", reg.host);
    let (_d, run) = daemon(&dir, Path::new("mkfs.erofs"), &reg.host);
    let store = run.join("system").join(STORE).join("apps.sock");
    call::<Empty>(
        &store,
        SET_REPOSITORY_KEYS,
        SetRepositoryKeys {
            repository: "official".into(),
            text: format!(
                "format = 2\nname = \"t\"\n[[apps]]\nid = \"{ID}\"\noci = \"{repository}\"\nkeys = [{{ id = \"k\", pem = \"\"\"\n{}\"\"\" }}]\n",
                key.public_pem()
            ),
        },
    )
    .unwrap();
    for tag in ["1.0.0", "2.0.0"] {
        let reference = format!("{repository}:{tag}");
        let e = call::<InspectReply>(&store, INSPECT, Reference { reference }).unwrap_err();
        assert_eq!(remote(e), ERROR_NOT_FOR_THIS_BOX, "{tag}");
    }
}
