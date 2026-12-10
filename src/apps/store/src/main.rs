//! App Store: installs, updates and removes apps from repositories. A
//! system app (decisions 0022, 0028 and 0029).
//!
//! A repository is a `matte-repo.toml` that lists apps (repo.rs); the
//! system's are in policy/store.toml, the viewer's in the store's data
//! folder (`repositories.json`). Each app's latest GitHub release says its
//! version and its package (package.rs), which is downloaded, checked and
//! unpacked into the installed apps' folder (install.rs). An installed app
//! remembers its repository (`installed.json`), so its updates never come
//! from another.
//!
//! Repository files and pictures are kept on disk with their ETag
//! (fetch.rs): the store opens with what it had, then refreshes. What is
//! installed comes from the shell (the system API's `Apps` news); once an
//! app is in place, the shell reads the apps' folders again and Home shows
//! it. Everything that waits on the network runs on a thread.

mod fetch;
mod install;
mod package;
mod repo;

slint::include_modules!();

use fetch::Cache;
use repo::{Index, Source, StoreApp};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use matte_app::{
    Action, App, AppInfo, AppSource, Event, SystemEvent, SystemRequest, TextLayout, TextRequest,
    Tone,
};
use matte_policy::{AppsPolicy, StorePolicy};

/// This system's version, for an app's `min_os`.
const OS_VERSION: &str = env!("CARGO_PKG_VERSION");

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
    Repositories,
}

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    Grid,
    /// An app's page: its repository's location, its id.
    App(String, String),
    Unlisted(String),
    Repositories,
}

/// What the system keyboard is asked for.
#[derive(Debug, Clone, PartialEq)]
enum Ask {
    Repository,
    /// Signing in to a registry or GitHub: its host, then the user name,
    /// then the password or token.
    Host,
    User(String),
    Secret(String, String),
}

/// An app's latest release, being looked up or as it was.
#[derive(Debug, Clone, PartialEq)]
enum Lookup {
    Looking,
    Found(Found),
    Failed(String),
}

/// A release that can be installed.
#[derive(Debug, Clone, PartialEq)]
struct Found {
    version: String,
    /// What is downloaded, in bytes.
    size: u64,
    get: Get,
    /// A sandboxed app's permissions (its manifest's).
    permissions: Vec<String>,
}

/// How a release is installed.
#[derive(Debug, Clone, PartialEq)]
enum Get {
    /// A package from a GitHub release, unpacked here (decision 0029).
    Package(install::Package),
    /// A signed OCI artifact, by digest: appd checks and installs it
    /// (decisions 0035 to 0038).
    Oci(String),
}

impl From<package::Release> for Found {
    fn from(r: package::Release) -> Self {
        Found {
            version: r.version,
            size: r.package.size,
            get: Get::Package(r.package),
            permissions: Vec::new(),
        }
    }
}

/// The latest release of `oci`, from appd: what its `latest` tag points
/// to, signature checked with its repository's keys, payload not
/// downloaded. It must be app `id`'s, for this box.
fn oci_latest(oci: &str, id: &str) -> Result<Found, String> {
    use matte_api::appd;
    let reference = format!("{oci}:{}", repo::OCI_TAG);
    let r: appd::InspectReply =
        appd::call(appd::INSPECT, &appd::Reference { reference }).map_err(|e| appd::reason(&e))?;
    let m = matte_app_manifest::parse(r.app.manifest.as_bytes()).map_err(|e| e.to_string())?;
    if m.id != id {
        return Err(format!("it is {}, not {id}", m.id));
    }
    Ok(Found {
        version: m.version.clone(),
        size: r.app.payload_size.max(0) as u64,
        get: Get::Oci(format!("{oci}@{}", r.app.digest)),
        permissions: m
            .permissions
            .iter()
            .filter(|p| !p.implicit())
            .map(|p| p.name().to_string())
            .collect(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Do {
    Install,
    Update,
    /// Open the installed app (the shell starts it over the App Store).
    Open,
    /// The ⋯ button: a dialog that asks before removing.
    More,
    Remove,
}

/// An install, update or removal under way.
#[derive(Debug, Clone, PartialEq)]
struct Job {
    id: String,
    what: Do,
    done: u64,
    total: u64,
}

struct Store {
    app: App,
    ui: slint::Weak<StoreWindow>,
    cache: Cache,
    repos: Vec<Repository>,
    /// System apps' ids: a repository can't list them.
    system: HashSet<String>,
    /// Where apps are installed, if the policy has such a folder.
    apps_dir: Option<PathBuf>,
    /// Every app the shell knows (`None` until it said).
    installed: Option<Vec<AppInfo>>,
    /// The repository each installed app came from, by id.
    origin: HashMap<String, String>,
    /// Latest releases, by (repository, id).
    releases: HashMap<(String, String), Lookup>,
    /// Pictures by URL: `None` while fetched or if it failed.
    pictures: HashMap<PictureKey, Option<slint::Image>>,
    /// The window's scale the pictures were made for: another, and they
    /// are made again.
    pictures_scale: f32,
    /// Installed apps' tiles, by folder.
    tiles: RefCell<HashMap<PictureKey, Option<CardData>>>,
    screen: Screen,
    focus: usize,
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
    /// Apps asked for by `store:install/<id>,<id>` (first setup, issue
    /// #92), installed one after the other.
    wanted: std::collections::VecDeque<String>,
    /// "Remove <app>?" is open, with Cancel (0) or Remove (1) focused.
    dialog: Option<usize>,
    job: Option<Job>,
    m_cards: Rc<VecModel<CardData>>,
    m_facts: Rc<VecModel<SharedString>>,
    m_buttons: Rc<VecModel<ButtonData>>,
    m_shots: Rc<VecModel<slint::Image>>,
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

use matte_app::update_model;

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

/// The ids of the system's apps (the first apps folder).
fn system_ids(policy: Option<&AppsPolicy>) -> HashSet<String> {
    let Some(dir) = policy.and_then(|p| p.app_dirs().into_iter().next()) else {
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
    let m_repos = Rc::new(VecModel::default());
    ui.set_cards(ModelRc::from(m_cards.clone()));
    ui.set_facts(ModelRc::from(m_facts.clone()));
    ui.set_buttons(ModelRc::from(m_buttons.clone()));
    ui.set_shots(ModelRc::from(m_shots.clone()));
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
        apps_dir: apps_policy.and_then(|p| p.install_dir()),
        installed: None,
        origin: read_json(&data.join("installed.json")),
        releases: HashMap::new(),
        pictures: HashMap::new(),
        pictures_scale: 1.0,
        tiles: RefCell::new(HashMap::new()),
        screen: Screen::Grid,
        focus: 0,
        button: 0,
        row: 0,
        confirm: false,
        asking: None,
        ask_for: Ask::Repository,
        accounts: Vec::new(),
        wanted: Default::default(),
        dialog: None,
        job: None,
        m_cards,
        m_facts,
        m_buttons,
        m_shots,
        m_repos,
    };
    // What was kept first: the store opens with it, even offline.
    for i in 0..store.repos.len() {
        store.read_kept(i);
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
    }
    ui.show().expect("show");
    if let Err(e) = app.run() {
        log::error!("{e}");
    }
}

/// An installed app, as the shell would describe it (headless runs).
fn info(id: &str, version: &str) -> AppInfo {
    AppInfo {
        id: id.into(),
        name: id.into(),
        version: version.into(),
        source: AppSource::Installed,
        dir: format!("/data/apps/{id}"),
        icon: None,
        handles: vec![],
        default_for: vec![],
        running: false,
        channels: 0,
        live_tv: false,
        live_channels: 0,
        error: None,
    }
}

/// A sandboxed app's permission, as the viewer reads it.
fn permission(p: &str) -> &str {
    match p {
        "network" => "Uses the internet",
        "storage.shared.media:ro" => "Reads your drives",
        "storage.shared.media:rw" => "Reads and changes your drives",
        p => p,
    }
}

/// Hand a repository's file, as just fetched, to appd: the signing keys of
/// its sandboxed apps are in it (decision 0036). appd keeps them, so apps
/// installed from a repository later removed here still launch.
fn hand_keys(location: &str, text: &str) {
    use matte_api::appd;
    let r = appd::call::<_, matte_api::Empty>(
        appd::SET_REPOSITORY_KEYS,
        &appd::SetRepositoryKeys {
            repository: location.into(),
            text: text.into(),
        },
    );
    if let Err(e) = r {
        log::warn!(
            "store: {location}: appd didn't take its keys: {}",
            appd::reason(&e)
        );
    }
}

/// Install `reference` with appd, which checks its signature and runs it
/// in its sandbox; `progress` hears the bytes downloaded.
fn appd_install(
    reference: &str,
    progress: impl Fn(u64, u64),
) -> Result<install::Installed, install::Error> {
    use matte_api::{appd, rpc, Connection};
    let fail = |e: matte_api::CallError| install::Error::Package(appd::reason(&e));
    let mut c =
        Connection::connect(Path::new(matte_api::APPD_SOCKET)).map_err(|e| fail(e.into()))?;
    rpc::send_call(
        &mut c,
        appd::INSTALL,
        &appd::Reference {
            reference: reference.into(),
        },
        true,
        &[],
    )
    .map_err(fail)?;
    let mut shown = 0;
    loop {
        let r: rpc::Reply<appd::InstallReply> = rpc::recv_reply(&mut c).map_err(fail)?;
        if let (Some(done), Some(total)) = (r.parameters.downloaded, r.parameters.total) {
            let (done, total) = (done.max(0) as u64, total.max(1) as u64);
            // A step a percent at most.
            if done * 100 / total != shown * 100 / total {
                shown = done;
                progress(done, total);
            }
        }
        if !r.continues {
            let a = r
                .parameters
                .app
                .ok_or_else(|| install::Error::Package("appd said nothing of it".into()))?;
            return Ok(install::Installed {
                dir: PathBuf::from(matte_api::appd::APPS_DIR).join(&a.id),
                id: a.id,
                name: a.name,
                version: a.version,
            });
        }
    }
}

fn appd_remove(id: &str) -> Result<(), install::Error> {
    use matte_api::appd;
    appd::call::<_, matte_api::Empty>(appd::UNINSTALL, &appd::Id { id: id.into() })
        .map(|_| ())
        .map_err(|e| install::Error::Package(appd::reason(&e)))
}

/// "5.2 MB".
fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

fn rgb(hex: &str) -> slint::Color {
    let c = |i: usize| {
        hex.get(i..i + 2)
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .unwrap_or(0)
    };
    slint::Color::from_rgb_u8(c(1), c(3), c(5))
}

impl Store {
    fn data(&self) -> PathBuf {
        self.app.data_dir().to_path_buf()
    }

    fn save_repos(&self) {
        let mine: Vec<&String> = self
            .repos
            .iter()
            .filter(|r| !r.builtin)
            .map(|r| &r.location)
            .collect();
        write_json(&self.data().join("repositories.json"), &mine);
    }

    fn save_origin(&self) {
        write_json(&self.data().join("installed.json"), &self.origin);
    }

    /// Read repository `i`'s copy kept on disk.
    fn read_kept(&mut self, i: usize) {
        let Ok(url) = self.repos[i].url.clone() else {
            return;
        };
        if let Some(bytes) = self.cache.kept(&url) {
            if let Ok(index) = repo::parse(&url, &String::from_utf8_lossy(&bytes), &self.system) {
                self.repos[i].index = Some(index);
            }
        }
    }

    /// Fetch repository `i` again, then its apps' tiles and the releases
    /// of the apps installed from it.
    fn refresh(&mut self, i: usize) {
        let r = &mut self.repos[i];
        let url = match &r.url {
            Ok(u) => u.clone(),
            Err(e) => {
                r.error = Some(e.clone());
                return;
            }
        };
        r.loading = true;
        let location = r.location.clone();
        let (cache, system) = (self.cache.clone(), self.system.clone());
        log::info!("store: refreshing {location}");
        spawn("refresh", move || {
            let r = cache.fetch(&url, 2 << 20).and_then(|b| {
                let text = String::from_utf8_lossy(&b);
                let index = repo::parse(&url, &text, &system)?;
                if index
                    .apps
                    .iter()
                    .any(|a| matches!(a.source, Source::Oci(_)))
                {
                    hand_keys(&location, &text);
                }
                Ok(index)
            });
            if let Err(e) = &r {
                log::warn!("store: {location}: {e}");
            }
            later(move |s| {
                let Some(repo) = s.repos.iter_mut().find(|x| x.location == location) else {
                    return;
                };
                repo.loading = false;
                match r {
                    Ok(index) => {
                        for skipped in &index.skipped {
                            log::warn!("store: {location}: skipped {skipped}");
                        }
                        repo.index = Some(index);
                        repo.error = None;
                    }
                    Err(e) => repo.error = Some(e),
                }
                s.after_refresh(&location);
                s.next_wanted();
            });
        });
    }

    /// A repository was read: its tiles, and its installed apps' updates.
    fn after_refresh(&mut self, location: &str) {
        let Some(index) = self
            .repos
            .iter()
            .find(|r| r.location == location)
            .and_then(|r| r.index.clone())
        else {
            return;
        };
        for a in &index.apps {
            if let Some(icon) = &a.icon {
                self.want_picture(icon, GRID_TILE);
            }
            if self.installed(&a.id).is_some() && self.from(&a.id, location) {
                self.look_up(location, a);
            }
        }
    }

    /// The window's scale: pictures are made at their size times it, so
    /// that the renderer copies them pixel for pixel.
    fn scale(&self) -> f32 {
        self.ui
            .upgrade()
            .map_or(1.0, |ui| ui.window().scale_factor())
    }

    /// The scale changed (the shell's display mode): every picture is made
    /// again, from the files kept on disk.
    fn rescale_pictures(&mut self) {
        self.pictures_scale = self.scale();
        self.pictures.clear();
        self.tiles.borrow_mut().clear();
        let mut want: Vec<(String, (f32, f32))> = self
            .repos
            .iter()
            .filter_map(|r| r.index.as_ref())
            .flat_map(|i| i.apps.iter())
            .filter_map(|a| a.icon.clone())
            .map(|icon| (icon, GRID_TILE))
            .collect();
        if let Screen::App(loc, id) = &self.screen {
            if let Some(a) = self.store_app(loc, id) {
                want.extend(a.icon.iter().map(|i| (i.clone(), PAGE_TILE)));
                want.extend(a.screenshots.iter().take(2).map(|s| (s.clone(), SHOT)));
            }
        }
        for (url, size) in want {
            self.want_picture(&url, size);
        }
    }

    /// Fetch a picture for `size` (logical pixels), once.
    fn want_picture(&mut self, url: &str, size: (f32, f32)) {
        let px = matte_picture::px(size, self.scale());
        let key = (url.to_string(), px);
        if self.pictures.contains_key(&key) || matte_app::headless() {
            return;
        }
        self.pictures.insert(key.clone(), None);
        let cache = self.cache.clone();
        spawn("picture", move || {
            let r = cache
                .fetch(&key.0, 8 << 20)
                .and_then(|b| fetch::picture(&b, px));
            if let Err(e) = &r {
                log::warn!("store: picture {}: {e}", key.0);
            }
            if let Ok(buf) = r {
                later(move |s| {
                    s.pictures.insert(key, Some(matte_picture::rgba_image(buf)));
                });
            }
        });
    }

    /// The picture at `url` made for `size` (logical pixels), once there.
    fn picture(&self, url: Option<&str>, size: (f32, f32)) -> Option<slint::Image> {
        let key = (url?.to_string(), matte_picture::px(size, self.scale()));
        self.pictures.get(&key).cloned().flatten()
    }

    /// Look for app `a`'s latest release.
    fn look_up(&mut self, location: &str, a: &StoreApp) {
        let key = (location.to_string(), a.id.clone());
        if matches!(self.releases.get(&key), Some(Lookup::Looking)) {
            return;
        }
        self.releases.insert(key.clone(), Lookup::Looking);
        log::info!("store: looking up {} from {}", a.id, a.source.place());
        if matte_app::headless() {
            return; // never the network without a shell
        }
        let a = a.clone();
        spawn("lookup", move || {
            let r = match &a.source {
                Source::Github(o, r) => {
                    package::latest(&(o.clone(), r.clone()), &a.id, a.prerelease).map(Found::from)
                }
                Source::Oci(oci) => oci_latest(oci, &a.id),
            };
            match &r {
                Ok(r) => log::info!("store: {}: latest release {}", a.id, r.version),
                Err(e) => log::warn!("store: {}: {e}", a.id),
            }
            later(move |s| {
                s.releases
                    .insert(key, r.map_or_else(Lookup::Failed, Lookup::Found));
                s.next_wanted();
            });
        });
    }

    /// The next app asked for by `store:install/`: its page, and Install
    /// once its release is known. Called again when a release is found, a
    /// repository is read, or a job ends.
    fn next_wanted(&mut self) {
        if self.job.is_some() || self.installed.is_none() {
            return;
        }
        while let Some(id) = self.wanted.front().cloned() {
            if self.installed(&id).is_some() {
                self.wanted.pop_front();
                continue;
            }
            let Some((loc, a)) = self.repos.iter().find_map(|r| {
                let a = r.index.as_ref()?.apps.iter().find(|a| a.id == id)?;
                Some((r.location.clone(), a.clone()))
            }) else {
                if self.repos.iter().any(|r| r.loading) {
                    return; // listed once read, perhaps
                }
                log::warn!("store: no repository lists {id}");
                self.wanted.pop_front();
                continue;
            };
            match self.release(&loc, &id).cloned() {
                Some(Lookup::Found(_)) => {
                    self.wanted.pop_front();
                    self.screen = Screen::App(loc, id);
                    self.button = 0;
                    self.press(Do::Install);
                    return;
                }
                Some(Lookup::Failed(e)) => {
                    self.wanted.pop_front();
                    self.app
                        .notify(format!("Couldn't install {}: {e}", a.name), Tone::Warning);
                }
                Some(Lookup::Looking) => return,
                None => {
                    self.look_up(&loc, &a);
                    return;
                }
            }
        }
    }

    /// An app as the system has it, if it does.
    fn installed(&self, id: &str) -> Option<&AppInfo> {
        self.installed
            .as_ref()?
            .iter()
            .find(|a| a.id == id && a.error.is_none())
    }

    /// The installed app `id` is the one of repository `location`: it came
    /// from there, or it doesn't say (copied by hand, or installed before
    /// the store kept it) and that repository adopts it.
    fn from(&self, id: &str, location: &str) -> bool {
        self.origin.get(id).is_none_or(|o| o == location)
    }

    fn repo(&self, location: &str) -> Option<&Repository> {
        self.repos.iter().find(|r| r.location == location)
    }

    fn store_app(&self, location: &str, id: &str) -> Option<StoreApp> {
        self.repo(location)?
            .index
            .as_ref()?
            .apps
            .iter()
            .find(|a| a.id == id)
            .cloned()
    }

    /// The cards, in order.
    fn items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        for r in &self.repos {
            for a in r.index.iter().flat_map(|i| &i.apps) {
                items.push(Item::App(r.location.clone(), a.clone()));
            }
        }
        // Installed from a repository that doesn't list it (any more).
        let mut unlisted: Vec<&String> = self
            .origin
            .iter()
            .filter(|(id, loc)| {
                self.installed(id).is_some()
                    && self.store_app(loc, id).is_none()
                    && self.repo(loc).is_none_or(|r| r.index.is_some())
            })
            .map(|(id, _)| id)
            .collect();
        unlisted.sort();
        items.extend(unlisted.into_iter().cloned().map(Item::Unlisted));
        items.push(Item::Repositories);
        items
    }

    fn release(&self, location: &str, id: &str) -> Option<&Lookup> {
        self.releases.get(&(location.to_string(), id.to_string()))
    }

    fn found(&self, location: &str, id: &str) -> Option<&Found> {
        match self.release(location, id) {
            Some(Lookup::Found(r)) => Some(r),
            _ => None,
        }
    }

    /// What a page's buttons do, in order.
    fn actions(&self) -> Vec<Do> {
        if self.installed.is_none() || self.job.is_some() {
            return vec![];
        }
        // Packages need a folder for apps; sandboxed apps go to appd.
        let can = |id: &str, loc: Option<&str>| {
            self.apps_dir.is_some()
                || self
                    .installed(id)
                    .is_some_and(|i| i.source == AppSource::Sandboxed)
                || loc
                    .and_then(|l| self.store_app(l, id))
                    .is_some_and(|a| matches!(a.source, Source::Oci(_)))
        };
        let ok = match &self.screen {
            Screen::App(loc, id) => can(id, Some(loc)),
            Screen::Unlisted(id) => can(id, None),
            _ => true,
        };
        if !ok {
            return vec![];
        }
        match &self.screen {
            Screen::App(loc, id) => {
                let Some(a) = self.store_app(loc, id) else {
                    return vec![];
                };
                let release = self.found(loc, id);
                match self.installed(id) {
                    Some(i) if i.source == AppSource::System => vec![Do::Open],
                    Some(_) if !self.from(id, loc) => vec![Do::Open],
                    Some(i) if release.is_some_and(|r| repo::older(&i.version, &r.version)) => {
                        vec![Do::Open, Do::Update, Do::More]
                    }
                    Some(_) => vec![Do::Open, Do::More],
                    None if a
                        .min_os
                        .as_deref()
                        .is_some_and(|m| repo::older(OS_VERSION, m)) =>
                    {
                        vec![]
                    }
                    None if release.is_some() => vec![Do::Install],
                    None => vec![],
                }
            }
            Screen::Unlisted(id) if self.installed(id).is_some() => vec![Do::Open, Do::More],
            _ => vec![],
        }
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Action { action, .. } => self.on_action(action),
            Event::System(SystemEvent::Apps { apps }) => {
                let first = self.installed.is_none();
                self.installed = Some(apps);
                self.tiles.borrow_mut().clear();
                self.next_wanted();
                if first {
                    // Now it is known what is installed: look for updates.
                    for loc in self
                        .repos
                        .iter()
                        .map(|r| r.location.clone())
                        .collect::<Vec<_>>()
                    {
                        self.after_refresh(&loc);
                    }
                }
            }
            Event::TextEntered { id, text } if Some(id) == self.asking => {
                self.asking = None;
                let what = std::mem::replace(&mut self.ask_for, Ask::Repository);
                if let Some(t) = text {
                    self.signing_in(what, t);
                }
            }
            Event::Preferences(p) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_reduce_motion(p.reduce_motion);
                }
            }
            Event::Open(Some(uri)) => {
                if let Some(ids) = uri.strip_prefix("store:install/") {
                    let ids: Vec<String> = ids
                        .split(',')
                        .map(str::trim)
                        .filter(|i| !i.is_empty())
                        .map(String::from)
                        .collect();
                    log::info!("store: asked to install {ids:?}");
                    for id in ids {
                        if !self.wanted.contains(&id) {
                            self.wanted.push_back(id);
                        }
                    }
                    self.next_wanted();
                }
            }
            _ => {}
        }
    }

    /// Steps of its own for headless runs (screenshots and tests, without a
    /// shell or the network): `index:<file>` (the first repository's file),
    /// `installed:<id>@<version>`, `release:<id>@<version>` (its latest
    /// release, from the first repository), `oci-release:<id>@<version>`
    /// (the same, a signed OCI artifact), `busy:<id>@<percent>`,
    /// `typed:<text>` (a repository typed in).
    fn script_step(&mut self, step: &str) -> bool {
        let (kind, arg) = step.split_once(':').unwrap_or((step, ""));
        let at = |arg: &str| -> (String, String) {
            let (a, b) = arg.split_once('@').unwrap_or((arg, "1"));
            (a.into(), b.into())
        };
        match kind {
            "index" => {
                let Ok(text) = std::fs::read_to_string(arg) else {
                    return false;
                };
                let Some(r) = self.repos.first_mut() else {
                    return false;
                };
                let url = r.url.clone().unwrap_or_default();
                match repo::parse(&url, &text, &self.system) {
                    Ok(i) => r.index = Some(i),
                    Err(e) => r.error = Some(e),
                }
            }
            "installed" => {
                let (id, version) = at(arg);
                let mut apps = self.installed.clone().unwrap_or_default();
                apps.push(info(&id, &version));
                self.installed = Some(apps);
            }
            "release" => {
                let (id, version) = at(arg);
                let Some(loc) = self.repos.first().map(|r| r.location.clone()) else {
                    return false;
                };
                let release = package::Release {
                    package: install::Package {
                        id: Some(id.clone()),
                        version: Some(version.clone()),
                        url: format!("https://github.com/o/r/releases/latest/download/{id}.tar.gz"),
                        sha256: "0".repeat(64),
                        size: 6_356_095,
                    },
                    version,
                };
                self.releases
                    .insert((loc, id), Lookup::Found(release.into()));
            }
            "oci-release" => {
                let (id, version) = at(arg);
                let Some(loc) = self.repos.first().map(|r| r.location.clone()) else {
                    return false;
                };
                let found = Found {
                    version,
                    size: 1_840_000,
                    get: Get::Oci(format!("ghcr.io/o/{id}@sha256:{}", "0".repeat(64))),
                    permissions: vec!["network".into()],
                };
                self.releases.insert((loc, id), Lookup::Found(found));
            }
            "busy" => {
                let (id, pct) = at(arg);
                self.job = Some(Job {
                    id,
                    what: Do::Install,
                    done: pct.parse().unwrap_or(0),
                    total: 100,
                });
            }
            "typed" => self.add_repo(arg),
            _ => return false,
        }
        true
    }

    fn on_action(&mut self, action: Action) {
        if !matches!(action, Action::Ok) {
            self.confirm = false;
        }
        match self.screen.clone() {
            Screen::Grid => {
                let n = self.items().len();
                let f = self.focus;
                match action {
                    Action::Left if f % COLS > 0 => self.focus -= 1,
                    Action::Right if f % COLS < COLS - 1 && f + 1 < n => self.focus += 1,
                    Action::Up if f >= COLS => self.focus -= COLS,
                    Action::Down if (f / COLS + 1) * COLS < n => self.focus = (f + COLS).min(n - 1),
                    Action::Ok => self.open(),
                    Action::Back => self.app.close(),
                    _ => {}
                }
            }
            Screen::Repositories => {
                // The repositories, the sign-ins, then Add a repository and
                // Sign in.
                let (r, a) = (self.repos.len(), self.accounts.len());
                let n = r + a + 2;
                match action {
                    Action::Up if self.row > 0 => self.row -= 1,
                    Action::Down if self.row + 1 < n => self.row += 1,
                    Action::Ok if self.row == r + a => self.ask(),
                    Action::Ok if self.row == r + a + 1 => self.ask_sign_in(Ask::Host),
                    Action::Ok if self.row >= r => self.sign_out(self.row - r),
                    Action::Ok => self.remove_repo(self.row),
                    Action::Back => self.screen = Screen::Grid,
                    _ => {}
                }
            }
            Screen::App(..) | Screen::Unlisted(_) => {
                let n = self.actions().len();
                if let Some(f) = self.dialog {
                    // "Remove <app>?": Cancel or Remove; Back is Cancel.
                    match action {
                        Action::Left | Action::Right => self.dialog = Some(1 - f),
                        Action::Ok => {
                            self.dialog = None;
                            if f == 1 {
                                self.press(Do::Remove);
                            }
                        }
                        Action::Back => self.dialog = None,
                        _ => {}
                    }
                    return;
                }
                match action {
                    Action::Left if self.button > 0 => self.button -= 1,
                    Action::Right if self.button + 1 < n => self.button += 1,
                    Action::Ok => {
                        if let Some(what) = self.actions().get(self.button).copied() {
                            self.press(what);
                        }
                    }
                    Action::Back => self.screen = Screen::Grid,
                    _ => {}
                }
            }
        }
    }

    /// OK on a card.
    fn open(&mut self) {
        let Some(item) = self.items().get(self.focus).cloned() else {
            return;
        };
        self.button = 0;
        match item {
            Item::App(loc, a) => {
                // Its latest release, again if the last lookup failed.
                if !matches!(self.release(&loc, &a.id), Some(Lookup::Found(_))) {
                    self.look_up(&loc, &a);
                }
                if let Some(icon) = &a.icon {
                    self.want_picture(icon, PAGE_TILE);
                }
                for shot in a.screenshots.iter().take(2) {
                    self.want_picture(shot, SHOT);
                }
                self.screen = Screen::App(loc, a.id);
            }
            Item::Unlisted(id) => self.screen = Screen::Unlisted(id),
            Item::Repositories => {
                self.row = 0;
                self.screen = Screen::Repositories;
                self.read_accounts();
            }
        }
    }

    /// The sign-ins appd keeps, read again (on a thread: appd may be slow).
    fn read_accounts(&mut self) {
        if matte_app::headless() {
            return;
        }
        spawn("accounts", || {
            use matte_api::appd;
            let r = appd::call::<_, appd::CredentialsReply>(appd::CREDENTIALS, &matte_api::Empty {});
            later(move |s| match r {
                Ok(r) => {
                    s.accounts = r.hosts.into_iter().map(|c| (c.host, c.username)).collect();
                }
                Err(e) => log::warn!("store: sign-ins: {}", appd::reason(&e)),
            });
        });
    }

    /// The system keyboard, for the next part of a sign-in.
    fn ask_sign_in(&mut self, what: Ask) {
        let (title, subtitle, secret, min_len, layout, done) = match &what {
            Ask::Host => (
                "Sign in".to_string(),
                "Where: github.com for private GitHub repositories and their packages, or a registry such as registry.example.org".to_string(),
                false,
                3,
                TextLayout::Address,
                "Next",
            ),
            Ask::User(host) => (
                "User name".into(),
                format!("For {host}. Empty with a GitHub token."),
                false,
                0,
                TextLayout::Address,
                "Next",
            ),
            Ask::Secret(host, _) => (
                "Password or token".into(),
                format!("For {host}. A GitHub token needs read access to the repository and its packages."),
                true,
                1,
                TextLayout::Text,
                "Sign in",
            ),
            Ask::Repository => return self.ask(),
        };
        self.ask_for = what;
        self.asking = Some(self.app.text_input(TextRequest {
            title,
            subtitle,
            secret,
            min_len,
            max_len: 4096,
            done_label: done.into(),
            layout,
            ..Default::default()
        }));
    }

    /// The keyboard gave the next part of a sign-in (None: it was left).
    fn signing_in(&mut self, what: Ask, text: String) {
        match what {
            Ask::Host => self.ask_sign_in(Ask::User(text.trim().to_string())),
            Ask::User(host) => self.ask_sign_in(Ask::Secret(host, text.trim().to_string())),
            Ask::Secret(host, user) => {
                let name = host.clone();
                spawn("sign in", move || {
                    use matte_api::appd;
                    let r = appd::call::<_, matte_api::Empty>(
                        appd::SET_CREDENTIAL,
                        &appd::SetCredential {
                            host,
                            username: user,
                            secret: text,
                        },
                    );
                    later(move |s| {
                        match r {
                            Ok(_) => s.app.flash(format!("Signed in to {name}"), Tone::Success),
                            Err(e) => s.app.flash(appd::reason(&e), Tone::Warning),
                        }
                        s.read_accounts();
                        // Repositories that couldn't be read may be private.
                        for i in 0..s.repos.len() {
                            if s.repos[i].error.is_some() {
                                s.refresh(i);
                            }
                        }
                    });
                });
            }
            Ask::Repository => self.add_repo(&text),
        }
    }

    /// OK on a sign-in: OK again forgets it.
    fn sign_out(&mut self, i: usize) {
        let Some((host, _)) = self.accounts.get(i).cloned() else {
            return;
        };
        if !self.confirm {
            self.confirm = true;
            return;
        }
        self.confirm = false;
        spawn("sign out", move || {
            use matte_api::appd;
            let r = appd::call::<_, matte_api::Empty>(
                appd::REMOVE_CREDENTIAL,
                &appd::Host { host: host.clone() },
            );
            later(move |s| {
                match r {
                    Ok(_) => s.app.flash(format!("Signed out of {host}"), Tone::Success),
                    Err(e) => s.app.flash(appd::reason(&e), Tone::Warning),
                }
                s.read_accounts();
            });
        });
    }

    /// Open the system keyboard for a repository.
    fn ask(&mut self) {
        self.ask_for = Ask::Repository;
        self.asking = Some(self.app.text_input(TextRequest {
            title: "Add a repository".into(),
            subtitle:
                "owner/repository on GitHub, owner/repository@branch, or an https link".into(),
            min_len: 3,
            max_len: 300,
            done_label: "Add".into(),
            layout: TextLayout::Address,
            ..Default::default()
        }));
    }

    fn add_repo(&mut self, text: &str) {
        let location = text.trim().to_string();
        let url = match repo::locate(&location) {
            Ok(u) => u,
            Err(e) => {
                log::info!("store: {location:?}: {e}");
                self.app.flash(e, Tone::Warning);
                return;
            }
        };
        if self.repos.iter().any(|r| r.url.as_ref() == Ok(&url)) {
            self.app
                .flash(format!("{location} is already there"), Tone::Info);
            return;
        }
        log::info!("store: adding repository {location}");
        self.repos.push(Repository::new(&location, false));
        self.save_repos();
        self.screen = Screen::Repositories;
        self.row = self.repos.len() - 1;
        let i = self.repos.len() - 1;
        if !matte_app::headless() {
            self.refresh(i);
        }
    }

    fn remove_repo(&mut self, i: usize) {
        let Some(r) = self.repos.get(i) else { return };
        if r.builtin {
            self.app.flash("This one comes with Matte", Tone::Info);
            return;
        }
        if !self.confirm {
            self.confirm = true;
            return;
        }
        self.confirm = false;
        let r = self.repos.remove(i);
        log::info!("store: removing repository {}", r.location);
        self.save_repos();
        self.app.flash(
            format!("{} was removed: its installed apps stay", r.name()),
            Tone::Success,
        );
    }

    fn clamp(&mut self) {
        self.focus = self.focus.min(self.items().len().saturating_sub(1));
        self.button = self.button.min(self.actions().len().saturating_sub(1));
        self.row = self.row.min(self.repos.len() + self.accounts.len() + 1);
    }

    /// A page's button.
    fn press(&mut self, what: Do) {
        let apps_dir = self.apps_dir.clone();
        let (id, location, package) = match &self.screen {
            Screen::App(loc, id) => {
                let package = self.found(loc, id).cloned();
                (id.clone(), Some(loc.clone()), package)
            }
            Screen::Unlisted(id) => (id.clone(), None, None),
            _ => return,
        };
        let Some(installed_or_name) = self.installed(&id).map(|i| i.name.clone()).or_else(|| {
            location
                .as_ref()
                .and_then(|l| self.store_app(l, &id))
                .map(|a| a.name)
        }) else {
            return;
        };
        let name = installed_or_name;
        match what {
            Do::Open => {
                log::info!("store: Open {id}");
                self.app.system(SystemRequest::OpenApp { id });
                return;
            }
            Do::More => {
                self.dialog = Some(0);
                return;
            }
            _ => {}
        }
        let installed = self.installed(&id).cloned();
        if installed.as_ref().is_some_and(|i| i.running) {
            self.app.flash(format!("Close {name} first"), Tone::Info);
            return;
        }
        let package = match (what, package) {
            (Do::Remove, _) => None,
            (_, Some(p)) => Some(p),
            (_, None) => return,
        };
        self.job = Some(Job {
            id: id.clone(),
            what,
            done: 0,
            total: package.as_ref().map_or(0, |p| p.size),
        });
        log::info!("store: {what:?} {id}");
        if matte_app::headless() {
            return; // never a download without a shell
        }
        let sandboxed = installed
            .as_ref()
            .is_some_and(|i| i.source == AppSource::Sandboxed);
        let current = installed.map(|i| PathBuf::from(i.dir));
        spawn("install", move || {
            let no_dir = || install::Error::Disk("this system has no folder for apps".into());
            let r = match package.map(|f| f.get) {
                None if sandboxed => appd_remove(&id).map(|()| None),
                None => match (&current, &apps_dir) {
                    (Some(dir), Some(apps_dir)) => {
                        install::remove(&id, dir, apps_dir, &matte_settings::data_dir())
                            .map(|()| None)
                    }
                    (Some(_), None) => Err(no_dir()),
                    (None, _) => Ok(None),
                },
                Some(Get::Oci(reference)) => appd_install(&reference, |done, total| {
                    later(move |s| {
                        if let Some(j) = s.job.as_mut() {
                            j.done = done;
                            j.total = total.max(1);
                        }
                    })
                })
                .map(Some),
                Some(Get::Package(_)) if apps_dir.is_none() => Err(no_dir()),
                Some(Get::Package(p)) => {
                    let apps_dir = apps_dir.unwrap_or_default();
                    let total = p.size.max(1);
                    let mut shown = 0;
                    install::download(&p, |n| {
                        // A step a percent at most.
                        if n * 100 / total != shown * 100 / total {
                            shown = n;
                            later(move |s| {
                                if let Some(j) = s.job.as_mut() {
                                    j.done = n;
                                }
                            })
                        }
                    })
                    .and_then(|bytes| {
                        install::install(&p, &bytes, &apps_dir, current.as_deref(), |_| Ok(()))
                    })
                    .map(Some)
                }
            };
            later(move |s| s.done(id, name, location, what, r));
        });
    }

    fn done(
        &mut self,
        id: String,
        name: String,
        location: Option<String>,
        what: Do,
        r: Result<Option<install::Installed>, install::Error>,
    ) {
        self.job = None;
        // Then the next app asked for, if any.
        later(|s| s.next_wanted());
        let installed = match r {
            Ok(i) => i,
            Err(e) => {
                log::warn!("store: {what:?} {id}: {e}");
                let verb = match what {
                    Do::Update => "update",
                    Do::Remove => "remove",
                    _ => "install",
                };
                self.app
                    .notify(format!("Couldn't {verb} {name}: {e}"), Tone::Warning);
                return;
            }
        };
        log::info!("store: {what:?} {id}: done");
        self.app.system(SystemRequest::ReloadApps);
        match (&installed, &location) {
            (Some(_), Some(loc)) => {
                self.origin.insert(id.clone(), loc.clone());
            }
            _ => {
                self.origin.remove(&id);
            }
        }
        self.save_origin();
        if what == Do::Remove && matches!(self.screen, Screen::Unlisted(_)) {
            self.screen = Screen::Grid;
        }
        let name = installed.map(|i| i.name).unwrap_or(name);
        self.app.flash(
            match what {
                Do::Update => format!("{name} is up to date"),
                Do::Remove => format!("{name} was removed"),
                _ => format!("{name} is installed: it's on Home"),
            },
            Tone::Success,
        );
    }

    /// The tile an installed app draws on Home: its manifest's, its
    /// banner made for `size` (logical pixels).
    fn installed_tile(&self, a: &AppInfo, size: (f32, f32)) -> Option<CardData> {
        let px = matte_picture::px(size, self.scale());
        self.tiles
            .borrow_mut()
            .entry((a.dir.clone(), px))
            .or_insert_with(|| {
                let m = matte_app::manifest::load(Path::new(&a.dir)).ok()?;
                // Its banner.
                let picture = std::fs::read(&m.banner)
                    .ok()
                    .and_then(|b| fetch::picture(&b, px).ok())
                    .map(matte_picture::rgba_image);
                Some(CardData {
                    color: slint::Color::from_argb_encoded(0xFF00_0000 | m.color),
                    // Its banner, else its colour and two letters.
                    icon: SharedString::default(),
                    mono: m.mono.into(),
                    has_picture: picture.is_some(),
                    picture: picture.unwrap_or_default(),
                    ..Default::default()
                })
            })
            .clone()
    }

    /// An app's tile: the repository's picture, or the installed app's
    /// banner, or its colour and two letters. Pictures made for `size`.
    fn tile(&self, a: &StoreApp, size: (f32, f32)) -> CardData {
        if let Some(p) = self.picture(a.icon.as_deref(), size) {
            return CardData {
                color: rgb(&a.color),
                picture: p,
                has_picture: true,
                ..Default::default()
            };
        }
        if let Some(t) = self
            .installed(&a.id)
            .and_then(|i| self.installed_tile(i, size))
        {
            return t;
        }
        CardData {
            color: rgb(&a.color),
            mono: a.mono.as_str().into(),
            ..Default::default()
        }
    }

    /// How an app is, in a word, and its tone (0 neutral, 1 success,
    /// 2 warning, 3 accent).
    fn badge(&self, loc: &str, a: &StoreApp) -> (String, i32) {
        if let Some(j) = self.job.as_ref().filter(|j| j.id == a.id) {
            let pct = j.done * 100 / j.total.max(1);
            return match j.what {
                Do::Remove => ("Removing…".into(), 3),
                Do::Update => (format!("Updating · {pct}%"), 3),
                _ => (format!("Installing · {pct}%"), 3),
            };
        }
        if self.installed.is_none() {
            return (String::new(), 0);
        }
        let release = self.found(loc, &a.id);
        match self.installed(&a.id) {
            Some(i) if i.source == AppSource::System => ("Part of the system".into(), 1),
            Some(_) if !self.from(&a.id, loc) => {
                let other = self
                    .origin
                    .get(&a.id)
                    .and_then(|o| self.repo(o))
                    .map(|r| r.name())
                    .unwrap_or_default();
                (format!("Installed from {other}"), 0)
            }
            Some(i) if release.is_some_and(|r| repo::older(&i.version, &r.version)) => {
                ("Update available".into(), 2)
            }
            Some(_) => ("Installed".into(), 1),
            None => match &a.min_os {
                Some(m) if repo::older(OS_VERSION, m) => (format!("Needs Matte {m}"), 2),
                _ => (
                    release
                        .map(|r| format!("Get · {}", size(r.size)))
                        .unwrap_or("Get".into()),
                    3,
                ),
            },
        }
    }

    fn progress(&self, id: &str) -> f32 {
        match self.job.as_ref().filter(|j| j.id == id) {
            Some(j) if j.what != Do::Remove => j.done as f32 / j.total.max(1) as f32,
            _ => -1.0,
        }
    }

    /// Push the state to the window.
    fn sync(&mut self) {
        if self.scale() != self.pictures_scale {
            self.rescale_pictures();
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let icons = ui.global::<Icons>();
        let items = self.items();
        // The same app in two repositories: say which is which.
        let twice = |id: &str| {
            items
                .iter()
                .filter(|i| matches!(i, Item::App(_, a) if a.id == id))
                .count()
                > 1
        };
        let cards: Vec<CardData> = items
            .iter()
            .map(|item| match item {
                Item::App(loc, a) => {
                    let (badge, badge_tone) = self.badge(loc, a);
                    let repo_name = self.repo(loc).map(|r| r.name()).unwrap_or_default();
                    CardData {
                        name: a.name.as_str().into(),
                        summary: if twice(&a.id) {
                            format!("{} · {repo_name}", a.summary)
                        } else {
                            a.summary.clone()
                        }
                        .into(),
                        badge: badge.into(),
                        badge_tone,
                        progress: self.progress(&a.id),
                        ..self.tile(a, GRID_TILE)
                    }
                }
                Item::Unlisted(id) => {
                    let i = self.installed(id);
                    CardData {
                        name: i.map(|i| i.name.clone()).unwrap_or(id.clone()).into(),
                        summary: "Its repository doesn't list it any more".into(),
                        badge: "Installed".into(),
                        badge_tone: 1,
                        progress: -1.0,
                        ..i.and_then(|i| self.installed_tile(i, GRID_TILE))
                            .unwrap_or_default()
                    }
                }
                Item::Repositories => CardData {
                    name: "Repositories".into(),
                    summary: match self.repos.len() {
                        1 => "1 repository · add another".to_string(),
                        n => format!("{n} repositories · add another"),
                    }
                    .into(),
                    color: rgb("#181715"),
                    icon: icons.get_link(),
                    special: true,
                    progress: -1.0,
                    ..Default::default()
                },
            })
            .collect();
        update_model(&self.m_cards, cards.clone());
        ui.set_focused(self.focus as i32);
        let n_apps = items.iter().filter(|i| matches!(i, Item::App(..))).count();
        let n_installed = self
            .installed
            .iter()
            .flatten()
            .filter(|a| a.source != AppSource::System)
            .count();
        // Nothing read yet: no count rather than "0 apps".
        let loading = n_apps == 0 && self.repos.iter().any(|r| r.loading);
        ui.set_subtitle(
            if loading {
                String::new()
            } else {
                format!(
                    "{}  ·  {n_installed} installed",
                    match n_apps {
                        1 => "1 app".to_string(),
                        n => format!("{n} apps"),
                    }
                )
            }
            .into(),
        );
        ui.set_loading(loading);
        ui.set_empty_text(
            if n_apps > 0 {
                String::new()
            } else if self.repos.iter().any(|r| r.loading) {
                "Reading the repositories…".into()
            } else if let Some(r) = self.repos.iter().find(|r| r.error.is_some()) {
                format!(
                    "{} can't be read: {}",
                    r.name(),
                    r.error.clone().unwrap_or_default()
                )
            } else {
                "No repository lists an app yet. Add one in Repositories.".into()
            }
            .into(),
        );

        let rows: Vec<RepoRow> = self
            .repos
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let (detail, tone) = match (&r.index, &r.error) {
                    _ if r.loading && r.index.is_none() => ("Reading…".to_string(), 0),
                    (None, Some(e)) => (format!("Can't be read: {e}"), 2),
                    (Some(_), Some(e)) => {
                        (format!("Couldn't refresh ({e}): showing the copy kept"), 2)
                    }
                    (Some(ix), None) => {
                        let n = match ix.apps.len() {
                            1 => "1 app".to_string(),
                            n => format!("{n} apps"),
                        };
                        match ix.skipped.first() {
                            Some(s) => (format!("{n} · {} skipped ({s})", ix.skipped.len()), 2),
                            None => (n, 0),
                        }
                    }
                    (None, None) => (String::new(), 0),
                };
                let who = if r.builtin {
                    "comes with Matte"
                } else {
                    "added by you"
                };
                let title = if self.confirm && self.row == i && !r.builtin {
                    format!("Remove {}? OK again", r.name())
                } else {
                    format!("{}  ·  {}  ·  {who}", r.name(), r.location)
                };
                RepoRow {
                    title: title.into(),
                    detail: detail.into(),
                    tone,
                    add: false,
                    busy: r.loading,
                }
            })
            .chain(self.accounts.iter().enumerate().map(|(i, (host, user))| {
                let row = self.repos.len() + i;
                RepoRow {
                    title: if self.confirm && self.row == row {
                        format!("Sign out of {host}? OK again")
                    } else {
                        format!("{host}  ·  signed in")
                    }
                    .into(),
                    detail: if user.is_empty() {
                        "With a token".to_string()
                    } else {
                        format!("As {user}")
                    }
                    .into(),
                    tone: 0,
                    add: false,
                    busy: false,
                }
            }))
            .chain(std::iter::once(RepoRow {
                title: "Add a repository".into(),
                detail: "owner/repository on GitHub, or an https link to a matte-repo.toml".into(),
                tone: 0,
                add: true,
                busy: false,
            }))
            .chain(std::iter::once(RepoRow {
                title: "Sign in".into(),
                detail: "For private repositories and registries".into(),
                tone: 0,
                add: true,
                busy: false,
            }))
            .collect();
        update_model(&self.m_repos, rows);
        ui.set_repo_row(self.row as i32);

        ui.set_screen(match self.screen {
            Screen::Grid => 0,
            Screen::App(..) | Screen::Unlisted(_) => 1,
            Screen::Repositories => 2,
        });
        ui.set_button(self.button as i32);

        let mut facts: Vec<String> = Vec::new();
        let (mut status, mut tone) = (String::new(), 0);
        let mut warning = String::new();
        let mut shots = Vec::new();
        let (name, summary, description, source, tile, id, offered) = match self.screen.clone() {
            Screen::App(loc, id) => {
                let Some(a) = self.store_app(&loc, &id) else {
                    self.screen = Screen::Grid;
                    return self.sync();
                };
                let repo_name = self.repo(&loc).map(|r| r.name()).unwrap_or_default();
                let release = self.release(&loc, &id).cloned();
                let i = self.installed(&id).cloned();
                if let Some(Lookup::Found(r)) = &release {
                    facts.push(format!("Version {}", r.version));
                    facts.push(size(r.size));
                    if matches!(a.source, Source::Oci(_)) {
                        facts.push(match r.permissions.len() {
                            0 => "No permissions".to_string(),
                            _ => r
                                .permissions
                                .iter()
                                .map(|p| permission(p))
                                .collect::<Vec<_>>()
                                .join(" · "),
                        });
                    }
                }
                facts.extend(a.categories.iter().map(|c| {
                    let mut c = c.chars();
                    c.next()
                        .map(|f| f.to_uppercase().chain(c).collect())
                        .unwrap_or_default()
                }));
                facts.push(format!("From {repo_name}"));
                (status, tone) = match (&i, &release) {
                    (Some(i), _) if i.source == AppSource::System => {
                        ("Part of the system".into(), 1)
                    }
                    (Some(_), _) if !self.from(&id, &loc) => (
                        format!("Installed from another repository: its updates come from there"),
                        0,
                    ),
                    (Some(i), Some(Lookup::Found(r))) if repo::older(&i.version, &r.version) => (
                        format!(
                            "Version {} is out  ·  {} is installed",
                            r.version, i.version
                        ),
                        2,
                    ),
                    (Some(i), Some(Lookup::Failed(e))) => (
                        format!(
                            "Version {} is installed  ·  couldn't look for updates: {e}",
                            i.version
                        ),
                        2,
                    ),
                    (Some(i), Some(Lookup::Looking)) => (
                        format!(
                            "Version {} is installed  ·  looking for updates…",
                            i.version
                        ),
                        0,
                    ),
                    (Some(i), _) => (
                        format!("Version {} is installed and up to date", i.version),
                        1,
                    ),
                    (None, _)
                        if a.min_os
                            .as_deref()
                            .is_some_and(|m| repo::older(OS_VERSION, m)) =>
                    {
                        (
                            format!(
                                "Needs Matte {} or later: this is {OS_VERSION}",
                                a.min_os.clone().unwrap_or_default()
                            ),
                            2,
                        )
                    }
                    (None, Some(Lookup::Looking) | None) => {
                        ("Looking for its latest release…".into(), 0)
                    }
                    (None, Some(Lookup::Failed(e))) => (format!("Can't install it: {e}"), 2),
                    (None, Some(Lookup::Found(_))) => (String::new(), 0),
                };
                if i.is_none() {
                    warning = match &a.source {
                        Source::Github(..) => format!(
                            "Matte doesn't review the apps of repositories, and doesn't keep them apart from the rest of the box. \
                             Install it only if you trust {repo_name} and {}, who makes it.",
                            a.source.maker()
                        ),
                        Source::Oci(_) => format!(
                            "Matte doesn't review the apps of repositories. This one is signed by {}, as {repo_name} says, \
                             and runs in its own sandbox: it reaches only what its permissions above allow.",
                            a.source.maker()
                        ),
                    };
                }
                shots = a
                    .screenshots
                    .iter()
                    .take(2)
                    .filter_map(|u| self.picture(Some(u), SHOT))
                    .collect();
                let offered = self.found(&loc, &id).map_or(0, |r| r.size);
                (
                    a.name.clone(),
                    a.summary.clone(),
                    a.description.clone(),
                    a.source.place(),
                    self.tile(&a, PAGE_TILE),
                    id,
                    offered,
                )
            }
            Screen::Unlisted(id) => {
                let i = self.installed(&id).cloned();
                let loc = self.origin.get(&id).cloned().unwrap_or_default();
                if let Some(i) = &i {
                    facts.push(format!("Version {}", i.version));
                    status =
                        "Installed  ·  no updates: its repository doesn't list it any more".into();
                }
                let tile = i
                    .as_ref()
                    .and_then(|i| self.installed_tile(i, PAGE_TILE))
                    .unwrap_or_default();
                (
                    i.map(|i| i.name).unwrap_or(id.clone()),
                    format!("Installed from {loc}"),
                    String::new(),
                    String::new(),
                    tile,
                    id,
                    0,
                )
            }
            Screen::Grid | Screen::Repositories => return,
        };
        let mut progress = -1.0;
        // Under way with nothing to measure: the bar sweeps.
        let mut busy = false;
        if let Some(j) = self.job.clone() {
            if j.id == id {
                busy = j.what == Do::Remove || j.done >= j.total;
                status = match j.what {
                    Do::Remove => "Removing…".into(),
                    _ if j.done >= j.total => "Installing…".into(),
                    _ => format!("Downloading  ·  {} of {}", size(j.done), size(j.total)),
                };
                tone = 0;
                progress = if j.what == Do::Remove {
                    -1.0
                } else {
                    self.progress(&id)
                };
            } else {
                status = "Wait until the App Store is done with the other app".into();
                tone = 0;
            }
        }
        ui.set_name(name.into());
        ui.set_summary(summary.into());
        update_model(
            &self.m_facts,
            facts.into_iter().map(SharedString::from).collect(),
        );
        ui.set_description(description.into());
        ui.set_source(source.into());
        ui.set_warning(warning.into());
        ui.set_tile(tile);
        ui.set_status(status.into());
        ui.set_status_tone(tone);
        ui.set_progress(progress);
        ui.set_busy(busy);
        update_model(&self.m_shots, shots);
        let buttons: Vec<ButtonData> = self
            .actions()
            .iter()
            .map(|d| match d {
                Do::Install => ButtonData {
                    label: "Install".into(),
                    value: size(offered).into(),
                    icon: icons.get_download(),
                    danger: false,
                },
                Do::Update => ButtonData {
                    label: "Update".into(),
                    value: size(offered).into(),
                    icon: icons.get_restart(),
                    danger: false,
                },
                Do::Open => ButtonData {
                    label: "Open".into(),
                    icon: icons.get_play(),
                    ..Default::default()
                },
                // An icon alone: what is in it is less used.
                Do::More => ButtonData {
                    icon: icons.get_more(),
                    ..Default::default()
                },
                Do::Remove => ButtonData::default(),
            })
            .collect();
        update_model(&self.m_buttons, buttons);
        ui.set_dialog(self.dialog.is_some());
        ui.set_dialog_focus(self.dialog.unwrap_or(0) as i32);
        ui.set_dialog_title(format!("Remove {}?", ui.get_name()).into());
    }
}
