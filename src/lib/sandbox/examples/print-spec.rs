//! Print the spec of a manifest, for trying it with a runtime by hand
//! (tools/sandbox-smoke.sh):
//!   print-spec <manifest.json> <uid> <rootfs> <data> <cache> <sockets>
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [manifest, uid, rootfs, data, cache, sockets] = a.as_slice() else {
        eprintln!("usage: print-spec <manifest.json> <uid> <rootfs> <data> <cache> <sockets>");
        std::process::exit(2);
    };
    let m = matte_app_manifest::parse(&std::fs::read(manifest).expect("manifest"))
        .expect("valid manifest");
    let spec = matte_sandbox::spec::generate(&matte_sandbox::spec::Input {
        manifest: &m,
        uid: uid.parse().expect("uid"),
        root_uid: uid.parse::<u32>().expect("uid").saturating_sub(1),
        rootfs: rootfs.into(),
        data: data.into(),
        cache: cache.into(),
        sockets: sockets.into(),
        board: None,
        foreground: true,
        device_name: "Television",
        hostname: "television",
        fonts: None,
    });
    println!("{}", serde_json::to_string_pretty(&spec).unwrap());
}
