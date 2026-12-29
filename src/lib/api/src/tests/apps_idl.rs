//! The apps API against its IDL.

use super::*;

#[test]
fn apps_matches_its_idl() {
    use apps::*;
    let i = idl::parse(idl::APPS);
    let app = App {
        id: "a".into(),
        name: "A".into(),
        version: "1.0.0".into(),
        mine: true,
    };
    assert_eq!(keys(&app), set(i.type_fields("App").unwrap()));
    let job = Job {
        job: 1,
        reference: "r".into(),
        id: Some("a".into()),
        name: Some("A".into()),
        version: Some("1.0.0".into()),
        state: State::Failed,
        downloaded: 1,
        total: 2,
        error: Some("e".into()),
    };
    assert_eq!(keys(&job), set(i.type_fields("Job").unwrap()));
    let r = Reference {
        reference: "r".into(),
    };
    let id = Id { id: "a".into() };
    check_method(
        &i,
        INSPECT,
        &r,
        &InspectReply {
            manifest: "m".into(),
            digest: "d".into(),
            payload_size: 1,
        },
    );
    check_method(&i, INSTALL, &r, &InstallReply { job: 1 });
    check_method(&i, UNINSTALL, &id, &Empty {});
    check_method(&i, LIST, &Empty {}, &ListReply { apps: vec![app] });
    check_method(&i, JOBS, &Empty {}, &JobsReply { jobs: vec![job] });
    check_method(
        &i,
        SET_REPOSITORY_KEYS,
        &SetRepositoryKeys {
            repository: "r".into(),
            text: "t".into(),
        },
        &Empty {},
    );
    for e in [
        ERROR_NO_SUCH_APP,
        ERROR_NOT_YOURS,
        ERROR_NOT_PINNED,
        ERROR_NOT_VERIFIED,
        ERROR_NOT_FOR_THIS_BOX,
        ERROR_FAILED,
    ] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 6);
}
