//! App Store: lists the apps of repositories, and asks the system to
//! install, update and remove them. A system app (decisions 0022, 0028).
//!
//! A repository is a `matte-repo.toml` that lists apps (repo.rs); the
//! system's are in policy/store.toml, the viewer's in the store's data
//! folder (`repositories.json`). Each app's latest release is what its OCI
//! repository's `latest` tag points to, its signature checked by the
//! system. The system installs it (`dev.mattetv.apps.v1`, decision 0060):
//! the store hands over each repository's keys, asks for the release by
//! digest and follows the job, which goes on if the store is closed. An
//! installed app remembers its repository (`installed.json`), so its
//! updates never come from another.
//!
//! Repository files and pictures are kept on disk with their ETag
//! (fetch.rs): the store opens with what it had, then refreshes. What is
//! installed comes from the shell (the system API's `Apps` news); once an
//! app is in place, the shell reads the apps' folders again and Home shows
//! it. Everything that waits on the network runs on a thread.

#[macro_use]
extern crate matte_i18n;

mod accounts;
mod fetch;
mod input;
mod jobs;
mod listing;
mod pictures;
mod releases;
mod repo;
mod repositories;
mod script;
mod search;
mod sync;

slint::include_modules!();

use fetch::Cache;
use jobs::follow_jobs;
use repo::{Index, StoreApp};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use matte_app::{App, AppInfo, SystemRequest};
use matte_policy::{AppsPolicy, StorePolicy};

/// This system's version, for an app's `min_os`.
const OS_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether this system is older than an app's `min_os`. A development
/// build (`0.0.0-dev`, CI sets the real version) is never too old.
fn too_old(min_os: &str) -> bool {
    OS_VERSION != "0.0.0-dev" && repo::older(OS_VERSION, min_os)
}

/// Grid columns (as screen.slint).
const COLS: usize = 4;

/// Pictures are made at the size they're drawn at, in logical pixels (as
/// screen.slint), times the window's scale (`matte_picture`): an app's tile
/// in the grid, focused (a quarter of the row less the gaps, 16:9, grown
/// 6%; it shows less of it unfocused), on its page, and a screenshot.
const GRID_TILE: (f32, f32) = (
    (1920.0 - 2.0 * 96.0 - 3.0 * 40.0) / 4.0 * 1.06,
    (1920.0 - 2.0 * 96.0 - 3.0 * 40.0) / 4.0 * 9.0 / 16.0 * 1.06,
);
const PAGE_TILE: (f32, f32) = (560.0, 315.0);
const SHOT: (f32, f32) = (400.0, 225.0);

/// A picture made for one size: its URL (or an installed app's folder),
/// and the size in physical pixels.
type PictureKey = (String, (u32, u32));

/// A repository the store reads.
#[derive(Debug, Clone)]
struct Repository {
    /// As typed or as policy/store.toml has it: what identifies it.
    location: String,
    url: Result<String, String>,
    /// From policy/store.toml: the viewer can't remove it.
    builtin: bool,
    /// The last copy read (kept on disk, or fresh).
    index: Option<Index>,
    /// Why the last refresh failed.
    error: Option<String>,
    loading: bool,
}

impl Repository {
    fn new(location: &str, builtin: bool) -> Self {
        Repository {
            location: location.into(),
            url: repo::locate(location),
            builtin,
            index: None,
            error: None,
            loading: false,
        }
    }

    fn name(&self) -> String {
        self.index
            .as_ref()
            .map(|i| i.name.clone())
            .unwrap_or_else(|| self.location.clone())
    }
}

/// A card of the grid.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    /// An app, by its repository's location.
    App(String, StoreApp),
    /// Installed from a repository that no longer lists it.
    Unlisted(String),
}

/// The grid's header, above the cards: what has the focus there.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Head {
    Search,
    /// The gear: the store's settings (its repositories and sign-ins).
    Settings,
}

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    Grid,
    /// An app's page: its repository's location, its id.
    App(String, String),
    Unlisted(String),
    /// The store's own settings: its repositories, the sign-ins.
    Settings,
}

/// What the system keyboard is asked for.
#[derive(Debug, Clone, PartialEq)]
enum Ask {
    Repository,
    /// What to look for in every repository.
    Search,
    /// Signing in to a registry or GitHub: its host, then the user name,
    /// then the password or token.
    Host,
    User(String),
    Secret(String, String),
}

/// How long a picture kept is shown without asking its server whether
/// it changed.
const PICTURES_FRESH: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// An app's latest release, being looked up or as it was.
#[derive(Debug, Clone, PartialEq)]
enum Lookup {
    Looking,
    Found(Found),
    /// Published for other boxes only (another architecture).
    OtherBox,
    Failed(String),
}

impl Lookup {
    /// An answer: it holds while it is asked for again.
    fn known(&self) -> bool {
        matches!(self, Lookup::Found(_) | Lookup::OtherBox)
    }
}

/// How long a latest release looked up is taken as it is without asking
/// again: a page opens on it at once, and it is checked again behind it
/// once older.
const RELEASES_FRESH: std::time::Duration = std::time::Duration::from_secs(3600);

/// A release that can be installed.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Found {
    version: String,
    /// What is downloaded, in bytes.
    size: u64,
    /// The signed OCI artifact, by digest: what the system installs.
    reference: String,
    /// A sandboxed app's permissions (its manifest's).
    permissions: Vec<String>,
}

/// A latest release kept in `releases.json`, so that the store opens
/// with the releases it already looked up.
#[derive(serde::Serialize, serde::Deserialize)]
struct KeptRelease {
    location: String,
    id: String,
    /// When it was looked up, in seconds since the epoch.
    checked: u64,
    found: Found,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Do {
    Install,
    Update,
    /// Open the installed app (the shell starts it over the App Store).
    Open,
    /// The bin button: a dialog that asks before uninstalling.
    Uninstall,
    Remove,
}

/// An install, update or removal under way.
#[derive(Debug, Clone, PartialEq)]
struct Job {
    id: String,
    what: Do,
    done: u64,
    total: u64,
    /// The system's job (an install or update), once it said its number.
    number: Option<i64>,
    /// Converting: the download is done, the end not known.
    converting: bool,
    /// Install pressed before its latest release was known: it is being
    /// looked up, and asked for once found.
    waiting: bool,
    /// The repository it comes from (for `installed.json`) and its name.
    location: Option<String>,
    name: String,
}

struct Store {
    app: App,
    ui: slint::Weak<StoreWindow>,
    cache: Cache,
    repos: Vec<Repository>,
    /// System apps' ids: a repository can't list them.
    system: HashSet<String>,
    /// Every app the shell knows (`None` until it said).
    installed: Option<Vec<AppInfo>>,
    /// The repository each installed app came from, by id.
    origin: HashMap<String, String>,
    /// Latest releases, by (repository, id).
    releases: HashMap<(String, String), Lookup>,
    /// When each release found was looked up (seconds since the epoch).
    checked: HashMap<(String, String), u64>,
    /// The lookups under way. A release found before stays shown meanwhile.
    looking: HashSet<(String, String)>,
    /// The releases still to look up ahead of the viewer (issue #85), one
    /// at a time, and the one under way.
    prefetch: VecDeque<(String, StoreApp)>,
    prefetching: Option<(String, String)>,
    /// Pictures by URL: `None` while fetched or if it failed.
    pictures: HashMap<PictureKey, Option<slint::Image>>,
    /// The window's scale the pictures were made for: another, and they
    /// are made again.
    pictures_scale: f32,
    /// Installed apps' tiles, by folder.
    tiles: RefCell<HashMap<PictureKey, Option<CardData>>>,
    screen: Screen,
    focus: usize,
    /// The search bar or the gear, above the grid, has the focus.
    head: Option<Head>,
    /// What the grid is narrowed to (empty: every app).
    query: String,
    button: usize,
    row: usize,
    /// Remove was pressed once: OK again does it.
    confirm: bool,
    /// The system keyboard's request, while it is open, and what for.
    asking: Option<u32>,
    ask_for: Ask,
    /// Sign-ins appd keeps (issue #103): host and user name, never the
    /// secret. Read when Repositories opens.
    accounts: Vec<(String, String)>,
    /// "Uninstall <app>?" is open, with Cancel (0) or Uninstall (1) focused.
    dialog: Option<usize>,
    job: Option<Job>,
    m_cards: Rc<VecModel<CardData>>,
    m_facts: Rc<VecModel<SharedString>>,
    m_buttons: Rc<VecModel<ButtonData>>,
    m_shots: Rc<VecModel<slint::Image>>,
    m_perms: Rc<VecModel<PermissionRow>>,
    m_repos: Rc<VecModel<RepoRow>>,
}

thread_local! {
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut Store)) {
    STORE.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
            s.clamp();
            s.sync();
        }
    });
}

/// Run `f` on the app's state from any thread (on the UI thread, later).
fn later(f: impl FnOnce(&mut Store) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with(f));
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .expect("spawn");
}

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            log::warn!("store: {}: {e}", path.display());
            T::default()
        }),
        Err(_) => T::default(),
    }
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) {
    let tmp = path.with_extension("new");
    let r = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(&tmp, serde_json::to_vec_pretty(value).unwrap_or_default()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = r {
        log::warn!("store: can't save {}: {e}", path.display());
    }
}

/// The ids of the system's apps.
fn system_ids(policy: Option<&AppsPolicy>) -> HashSet<String> {
    let Some(dir) = policy.map(AppsPolicy::app_dir) else {
        return HashSet::new();
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| matte_app::manifest::load(&e.path()).ok())
        .map(|m| m.id)
        .collect()
}

impl Store {
    fn data(&self) -> PathBuf {
        self.app.data_dir().to_path_buf()
    }
}

fn main() {
    let app = match matte_app::start() {
        Ok(a) => a,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(2);
        }
    };
    let ui = StoreWindow::new().expect("window");
    ui.set_reduce_motion(app.preferences().reduce_motion);
    let m_cards = Rc::new(VecModel::default());
    let m_facts = Rc::new(VecModel::default());
    let m_buttons = Rc::new(VecModel::default());
    let m_shots = Rc::new(VecModel::default());
    let m_perms = Rc::new(VecModel::default());
    let m_repos = Rc::new(VecModel::default());
    ui.set_cards(ModelRc::from(m_cards.clone()));
    ui.set_facts(ModelRc::from(m_facts.clone()));
    ui.set_buttons(ModelRc::from(m_buttons.clone()));
    ui.set_shots(ModelRc::from(m_shots.clone()));
    ui.set_permissions(ModelRc::from(m_perms.clone()));
    ui.set_repos(ModelRc::from(m_repos.clone()));

    let data = app.data_dir().to_path_buf();
    let builtin = StorePolicy::load()
        .map(|p| p.repositories)
        .unwrap_or_else(|e| {
            log::error!("{e}");
            Vec::new()
        });
    let mut repos: Vec<Repository> = builtin.iter().map(|l| Repository::new(l, true)).collect();
    for l in read_json::<Vec<String>>(&data.join("repositories.json")) {
        if !repos.iter().any(|r| r.location == l) {
            repos.push(Repository::new(&l, false));
        }
    }
    let apps_policy = AppsPolicy::load().ok();
    let mut store = Store {
        app: app.clone(),
        ui: ui.as_weak(),
        cache: Cache::new(&data.join("cache")),
        repos,
        system: system_ids(apps_policy.as_ref()),
        installed: None,
        origin: read_json(&data.join("installed.json")),
        releases: HashMap::new(),
        checked: HashMap::new(),
        looking: HashSet::new(),
        prefetch: VecDeque::new(),
        prefetching: None,
        pictures: HashMap::new(),
        pictures_scale: 1.0,
        tiles: RefCell::new(HashMap::new()),
        screen: Screen::Grid,
        focus: 0,
        head: None,
        query: String::new(),
        button: 0,
        row: 0,
        confirm: false,
        asking: None,
        ask_for: Ask::Repository,
        accounts: Vec::new(),
        dialog: None,
        job: None,
        m_cards,
        m_facts,
        m_buttons,
        m_shots,
        m_perms,
        m_repos,
    };
    // What was kept first: the store opens with it, even offline.
    for i in 0..store.repos.len() {
        store.read_kept(i);
    }
    for k in read_json::<Vec<KeptRelease>>(&data.join("releases.json")) {
        let key = (k.location, k.id);
        store.checked.insert(key.clone(), k.checked);
        store.releases.insert(key, Lookup::Found(k.found));
    }
    STORE.with(|s| *s.borrow_mut() = Some(store));
    app.on_event(|e| with(|s| s.event(e)));
    if matte_app::headless() {
        app.on_script_step(|step| {
            let mut known = true;
            with(|s| known = s.script_step(step));
            known
        });
        with(|s| s.installed = Some(Vec::new()));
    } else {
        app.system(SystemRequest::Subscribe);
        with(|s| {
            for i in 0..s.repos.len() {
                s.refresh(i);
            }
        });
        follow_jobs();
    }
    ui.show().expect("show");
    if let Err(e) = app.run() {
        log::error!("{e}");
    }
}
