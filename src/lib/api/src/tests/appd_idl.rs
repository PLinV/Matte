//! appd's API against its IDL.

use super::*;

#[test]
fn appd_matches_its_idl() {
    use appd::*;
    let i = idl::parse(idl::APPD);
    let app = App {
        id: "a".into(),
        version: "1.0.0".into(),
        name: "A".into(),
        class: Class::Sandboxed,
        permissions: vec![],
        source: Some("s".into()),
        versions: vec![],
        current: Some("c".into()),
        running: false,
        frozen: false,
    };
    assert_eq!(keys(&app), set(i.type_fields("App").unwrap()));
    let ins = Inspected {
        manifest: "m".into(),
        digest: "d".into(),
        payload_size: 1,
        key_id: "k".into(),
    };
    assert_eq!(keys(&ins), set(i.type_fields("Inspected").unwrap()));
    let r = Reference {
        reference: "r".into(),
    };
    let id = Id { id: "a".into() };
    check_method(&i, INSPECT, &r, &InspectReply { app: ins });
    check_method(
        &i,
        INSTALL,
        &r,
        &InstallReply {
            app: Some(app.clone()),
            downloaded: Some(1),
            total: Some(1),
        },
    );
    check_method(&i, UNINSTALL, &id, &Empty {});
    check_method(&i, CLEAR_DATA, &id, &Empty {});
    check_method(
        &i,
        ROLLBACK,
        &id,
        &VersionReply {
            version: "v".into(),
        },
    );
    check_method(&i, LIST, &Empty {}, &ListReply { apps: vec![] });
    check_method(
        &i,
        LAUNCH,
        &id,
        &LaunchReply {
            pid: 1,
            apis: vec![],
        },
    );
    check_method(&i, READY, &id, &Empty {});
    check_method(&i, STOP, &id, &Empty {});
    check_method(&i, SUSPEND, &id, &Empty {});
    check_method(&i, RESUME, &id, &Empty {});
    check_method(
        &i,
        EXITS,
        &Empty {},
        &ExitReply {
            id: "a".into(),
            code: Some(0),
            signal: Some(9),
            oom: false,
        },
    );
    check_method(
        &i,
        SET_REPOSITORY_KEYS,
        &SetRepositoryKeys {
            repository: "r".into(),
            text: "t".into(),
        },
        &Empty {},
    );
    check_method(&i, CHANGES, &Empty {}, &Id { id: "a".into() });
    let job = Job {
        job: 1,
        installer: "matte.store".into(),
        reference: "r".into(),
        id: Some("a".into()),
        name: Some("A".into()),
        version: Some("1.0.0".into()),
        color: Some("#000000".into()),
        mono: Some("m".into()),
        launcher: Some(true),
        banner: Some("b".into()),
        state: crate::apps::State::Downloading,
        downloaded: 1,
        total: 2,
        error: Some("e".into()),
    };
    assert_eq!(keys(&job), set(i.type_fields("Job").unwrap()));
    check_method(&i, JOBS, &Empty {}, &JobsReply { jobs: vec![job] });
    check_method(
        &i,
        SET_CREDENTIAL,
        &SetCredential {
            host: "ghcr.io".into(),
            username: "u".into(),
            secret: "s".into(),
        },
        &Empty {},
    );
    let host = Host {
        host: "ghcr.io".into(),
    };
    check_method(&i, REMOVE_CREDENTIAL, &host, &Empty {});
    let cred = Credential {
        host: "ghcr.io".into(),
        username: "u".into(),
    };
    assert_eq!(keys(&cred), set(i.type_fields("Credential").unwrap()));
    check_method(
        &i,
        CREDENTIALS,
        &Empty {},
        &CredentialsReply { hosts: vec![cred] },
    );
    check_method(
        &i,
        AUTHORIZATION,
        &Url {
            url: "https://x/".into(),
        },
        &AuthorizationReply {
            header: Some("token t".into()),
        },
    );
    for e in [
        ERROR_NO_SUCH_APP,
        ERROR_NOT_VERIFIED,
        ERROR_NOT_FOR_THIS_BOX,
        ERROR_INSTALL_FAILED,
        ERROR_RUNNING,
        ERROR_NOT_RUNNING,
        ERROR_NOTHING_TO_ROLL_BACK,
        ERROR_UNSUPPORTED,
    ] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 19);
}
