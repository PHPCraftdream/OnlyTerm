use anyhow::{bail, Context, Error};
use lazy_static::lazy_static;
use onlyterm_dynamic::{FromDynamic, FromDynamicOptions, UnknownFieldAction, Value};
use onlyterm_term::UnicodeVersion;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::{CellWidth, Config, FontLocatorSelection};

pub(crate) type ErrorCallback = fn(&str);

lazy_static! {
    static ref CONFIG: Configuration = Configuration::new();
    pub(crate) static ref CONFIG_FILE_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);
    pub(crate) static ref CONFIG_SKIP: AtomicBool = AtomicBool::new(false);
    pub(crate) static ref CONFIG_OVERRIDES: Mutex<Vec<(String, String)>> = Mutex::new(vec![]);
    static ref SHOW_ERROR: Mutex<Option<ErrorCallback>> =
        Mutex::new(Some(|e| log::error!("{}", e)));
}

#[must_use = "Cancels the subscription when dropped"]
pub struct ConfigSubscription(usize);

impl Drop for ConfigSubscription {
    fn drop(&mut self) {
        CONFIG.unsub(self.0);
    }
}

pub fn subscribe_to_config_reload<F>(subscriber: F) -> ConfigSubscription
where
    F: Fn() -> bool + 'static + Send,
{
    ConfigSubscription(CONFIG.subscribe(subscriber))
}

pub(crate) fn default_config_with_overrides_applied() -> anyhow::Result<Config> {
    // Cause the default config to be re-evaluated with the overrides applied.
    // There is no config file in this path (this backs `Config::try_default`,
    // used when no `.ktav` config file was found at all), so we start from
    // an empty object and let `apply_overrides_to_ktav` (see `config.rs`)
    // splice in any `--config key=value` command line overrides, the same
    // way `Config::try_load` does for a real config file.
    let table = Value::Object(Default::default());
    let dyn_config = Config::apply_overrides_to_ktav(table).context("apply_overrides_to_ktav")?;

    let cfg: Config = Config::from_dynamic(
        &dyn_config,
        FromDynamicOptions {
            unknown_fields: UnknownFieldAction::Deny,
            deprecated_fields: UnknownFieldAction::Warn,
        },
    )
    .context("Error converting overrides to Config struct")?;
    // Compute but discard the key bindings here so that we raise any
    // problems earlier than we use them.
    let _ = cfg.key_bindings();

    cfg.check_consistency().context("check_consistency")?;

    Ok(cfg)
}

pub fn common_init(
    config_file: Option<&OsString>,
    overrides: &[(String, String)],
    skip_config: bool,
) -> anyhow::Result<()> {
    if let Some(config_file) = config_file {
        set_config_file_override(Path::new(config_file));
    } else if skip_config {
        CONFIG_SKIP.store(true, Ordering::Relaxed);
    }

    set_config_overrides(overrides).context("common_init: set_config_overrides")?;
    reload();
    Ok(())
}

pub fn assign_error_callback(cb: ErrorCallback) {
    let mut factory = SHOW_ERROR.lock().unwrap();
    factory.replace(cb);
}

pub fn show_error(err: &str) {
    let factory = SHOW_ERROR.lock().unwrap();
    if let Some(cb) = factory.as_ref() {
        cb(err)
    }
}

pub fn set_config_file_override(path: &Path) {
    CONFIG_FILE_OVERRIDE
        .lock()
        .unwrap()
        .replace(path.to_path_buf());
}

pub fn set_config_overrides(items: &[(String, String)]) -> anyhow::Result<()> {
    *CONFIG_OVERRIDES.lock().unwrap() = items.to_vec();

    let _ = default_config_with_overrides_applied()?;
    Ok(())
}

/// Use a config that doesn't depend on the user's
/// environment and is suitable for unit testing
pub fn use_test_configuration() {
    CONFIG.use_test();
}

pub fn use_this_configuration(config: Config) {
    CONFIG.use_this_config(config);
}

/// Returns a handle to the current configuration
pub fn configuration() -> ConfigHandle {
    CONFIG.get()
}

/// Returns a version of the config (loaded from the config file)
/// with some field overridden based on the supplied overrides object.
pub fn overridden_config(overrides: &Value) -> Result<ConfigHandle, Error> {
    CONFIG.overridden(overrides)
}

pub fn reload() {
    CONFIG.reload();
}

/// If there was an error loading the preferred configuration,
/// return it, otherwise return the current configuration
pub fn configuration_result() -> Result<ConfigHandle, Error> {
    if let Some(error) = CONFIG.get_error() {
        bail!("{}", error);
    }
    Ok(CONFIG.get())
}

/// Returns the combined set of errors + warnings encountered
/// while loading the preferred configuration
pub fn configuration_warnings_and_errors() -> Vec<String> {
    CONFIG.get_warnings_and_errors()
}

/// Just the hard error from loading the preferred configuration, without
/// the warnings. See `Configuration::get_error`.
pub fn configuration_error() -> Option<String> {
    CONFIG.get_error()
}

struct ConfigInner {
    config: Arc<Config>,
    error: Option<String>,
    warnings: Vec<String>,
    generation: usize,
    watcher: Option<notify::RecommendedWatcher>,
    subscribers: HashMap<usize, Box<dyn Fn() -> bool + Send>>,
    /// The subscribers are called with the lock released, so that one of them
    /// can read the configuration. While that goes on, `notifying` is set;
    /// `renotify` says that another reload came in meanwhile, and
    /// `unsubscribed_meanwhile` what was unsubscribed, so that it is not put
    /// back afterwards.
    notifying: bool,
    renotify: bool,
    unsubscribed_meanwhile: Vec<usize>,
    /// The ticket of the load that was published last.
    published_ticket: u64,
}

/// How long the events of a change must stay quiet before the configuration is
/// reloaded, and the longest that this is waited for in all.
const SETTLE: Duration = Duration::from_millis(200);
const MAX_SETTLE: Duration = Duration::from_secs(2);

fn changed_paths(event: notify::Event) -> Vec<PathBuf> {
    use notify::EventKind;
    match event.kind {
        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_) => event.paths,
        _ => vec![],
    }
}

/// The paths that changed, each once, when the events of one change are over:
/// `quiet` has passed without one, or `max` has passed since the first. A
/// program that rewrites the file again and again must not keep the reload
/// from ever happening, nor make this list grow with each event.
fn settle(
    rx: &Receiver<notify::Result<notify::Event>>,
    first: Vec<PathBuf>,
    quiet: Duration,
    max: Duration,
) -> BTreeSet<PathBuf> {
    let mut paths: BTreeSet<PathBuf> = first.into_iter().collect();
    let deadline = Instant::now() + max;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(quiet.min(left)) {
            Ok(Ok(event)) => paths.extend(changed_paths(event)),
            // A fault of the watcher: the reload that follows covers it.
            Ok(Err(_)) => {}
            // Quiet, or there is no watcher any more.
            Err(_) => break,
        }
    }
    paths
}

impl ConfigInner {
    fn new() -> Self {
        Self {
            config: Arc::new(Config::default_config()),
            error: None,
            warnings: vec![],
            generation: 0,
            watcher: None,
            subscribers: HashMap::new(),
            notifying: false,
            renotify: false,
            unsubscribed_meanwhile: vec![],
            published_ticket: 0,
        }
    }

    fn subscribe<F>(&mut self, subscriber: F) -> usize
    where
        F: Fn() -> bool + 'static + Send,
    {
        static SUB_ID: AtomicUsize = AtomicUsize::new(0);
        let sub_id = SUB_ID.fetch_add(1, Ordering::Relaxed);
        self.subscribers.insert(sub_id, Box::new(subscriber));
        sub_id
    }

    fn unsub(&mut self, sub_id: usize) {
        self.subscribers.remove(&sub_id);
        if self.notifying {
            self.unsubscribed_meanwhile.push(sub_id);
        }
    }

    fn watch_path(&mut self, path: PathBuf) {
        if self.watcher.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let watcher = notify::recommended_watcher(tx).unwrap();
            std::thread::spawn(move || {
                while let Ok(event) = rx.recv() {
                    log::debug!("event:{:?}", event);
                    match event {
                        Ok(event) => {
                            let first = changed_paths(event);
                            if !first.is_empty() {
                                let paths = settle(&rx, first, SETTLE, MAX_SETTLE);
                                log::debug!("paths {:?} changed, reload config", paths);
                                reload();
                            }
                        }
                        Err(_) => {
                            reload();
                        }
                    }
                }
            });
            self.watcher.replace(watcher);
        }
        if let Some(watcher) = self.watcher.as_mut() {
            use notify::Watcher;
            watcher
                .watch(&path, notify::RecursiveMode::NonRecursive)
                .ok();
        }
    }

    /// Attempt to load the user's configuration.
    /// On success, clear any error and replace the current
    /// configuration.
    /// On failure, retain the existing configuration but
    /// replace any captured error message.
    ///
    /// `loaded` must have been produced by a call to `Config::load()` made
    /// *before* the `Configuration`'s mutex was locked (see
    /// `Configuration::reload`): `Config::load()` runs config parsing and
    /// validation (`Config::try_default`/`try_load`) which is arbitrary,
    /// non-trivial code, and nothing about it is guaranteed to never call
    /// back into `config::subscribe_to_config_reload`/`subscribe`, which
    /// locks this same `Configuration`'s mutex. Calling `Config::load()`
    /// while already holding that mutex would self-deadlock if such a call
    /// path is ever added (`std::sync::Mutex` is not reentrant) -- see BUG8.
    /// Accepting the already-loaded result here keeps that computation
    /// entirely outside of the lock, regardless of what it does internally.
    fn reload(&mut self, loaded: LoadedConfig) {
        let LoadedConfig {
            config,
            file_name,
            warnings,
        } = loaded;

        self.warnings = warnings;

        // Before we process the success/failure, extract and update
        // any paths that we should be watching
        let mut watch_paths = vec![];
        if let Some(path) = file_name {
            // Let's also watch the parent directory for folks that do
            // things with symlinks:
            if let Some(parent) = path.parent() {
                // But avoid watching the home dir itself, so that we
                // don't keep reloading every time something in the
                // home dir changes!
                // <https://github.com/wezterm/wezterm/issues/1895>
                if parent != *crate::HOME_DIR {
                    watch_paths.push(parent.to_path_buf());
                }
            }
            watch_paths.push(path);
        }

        match config {
            Ok(config) => {
                self.config = Arc::new(config);
                self.error.take();
                self.generation += 1;

                log::debug!("Reloaded configuration! generation={}", self.generation);
            }
            Err(err) => {
                let err = format!("{:#}", err);
                if self.generation > 0 {
                    // Only generate the message for an actual reload
                    show_error(&err);
                }
                self.error.replace(err);
            }
        }

        // The subscribers are told by the caller, once the lock is released.
        if self.config.automatically_reload_config {
            for path in watch_paths {
                self.watch_path(path);
            }
        }
    }

    /// Discard the current configuration and any recorded
    /// error message; replace them with the default
    /// configuration
    fn use_defaults(&mut self) {
        self.config = Arc::new(Config::default_config());
        self.error.take();
        self.generation += 1;
    }

    fn use_this_config(&mut self, cfg: Config) {
        self.config = Arc::new(cfg);
        self.error.take();
        self.generation += 1;
    }

    fn overridden(&mut self, overrides: &Value) -> Result<ConfigHandle, Error> {
        let config = Config::load_with_overrides(overrides);
        Ok(ConfigHandle {
            config: Arc::new(config.config?),
            generation: self.generation,
        })
    }

    fn use_test(&mut self) {
        let mut config = Config::default_config();
        config.font_locator = FontLocatorSelection::ConfigDirsOnly;
        let exe_name = std::env::current_exe().unwrap();
        let exe_dir = exe_name.parent().unwrap();
        config.font_dirs.push(exe_dir.join("../../../assets/fonts"));
        // Specify the same DPI used on non-mac systems so
        // that we have consistent values regardless of the
        // operating system that we're running tests on
        config.dpi.replace(96.0);
        self.config = Arc::new(config);
        self.error.take();
        self.generation += 1;
    }
}

pub struct Configuration {
    inner: Mutex<ConfigInner>,
    /// Numbers the loads in the order that they start.
    next_ticket: AtomicU64,
}

/// The subscribers while they are being called without the lock: whatever
/// happens, they go back to where they were, minus those that were
/// unsubscribed in the meantime.
struct Notifying<'a> {
    configuration: &'a Configuration,
    subscribers: HashMap<usize, Box<dyn Fn() -> bool + Send>>,
}

impl Drop for Notifying<'_> {
    fn drop(&mut self) {
        let mut inner = self
            .configuration
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let gone = std::mem::take(&mut inner.unsubscribed_meanwhile);
        for (id, subscriber) in self.subscribers.drain() {
            if !gone.contains(&id) {
                inner.subscribers.insert(id, subscriber);
            }
        }
        inner.notifying = false;
        inner.renotify = false;
    }
}

impl Configuration {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ConfigInner::new()),
            next_ticket: AtomicU64::new(0),
        }
    }

    /// Returns the effective configuration.
    pub fn get(&self) -> ConfigHandle {
        let inner = self.inner.lock().unwrap();
        ConfigHandle {
            config: Arc::clone(&inner.config),
            generation: inner.generation,
        }
    }

    /// Subscribe to config reload events
    fn subscribe<F>(&self, subscriber: F) -> usize
    where
        F: Fn() -> bool + 'static + Send,
    {
        let mut inner = self.inner.lock().unwrap();
        inner.subscribe(subscriber)
    }

    fn unsub(&self, sub_id: usize) {
        let mut inner = self.inner.lock().unwrap();
        inner.unsub(sub_id);
    }

    /// Reset the configuration to defaults
    pub fn use_defaults(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.use_defaults();
    }

    fn use_this_config(&self, cfg: Config) {
        let mut inner = self.inner.lock().unwrap();
        inner.use_this_config(cfg);
    }

    fn overridden(&self, overrides: &Value) -> Result<ConfigHandle, Error> {
        let mut inner = self.inner.lock().unwrap();
        inner.overridden(overrides)
    }

    /// Use a config that doesn't depend on the user's
    /// environment and is suitable for unit testing
    pub fn use_test(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.use_test();
    }

    /// Reload the configuration
    pub fn reload(&self) {
        // Deliberately computed *before* taking the lock below: `Config::load()`
        // runs config parsing/validation, and nothing guarantees that code
        // path will never call back into this `Configuration` (e.g. via
        // `subscribe_to_config_reload` -> `subscribe`, below) to lock the same
        // mutex. Since `std::sync::Mutex` is not reentrant, doing the load
        // while holding the lock would deadlock the very first time any
        // process loads its config. See BUG8 and the doc comment on
        // `ConfigInner::reload`.
        let ticket = self.next_ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let loaded = Config::load();
        self.publish(ticket, loaded);
    }

    /// Makes `loaded` the configuration, unless a load that started after this
    /// one (`ticket`) has been published already: a slow, old load must not
    /// replace a newer one. The subscribers are called afterwards, with the
    /// lock released.
    fn publish(&self, ticket: u64, loaded: LoadedConfig) {
        {
            let mut inner = self.inner.lock().unwrap();
            if ticket < inner.published_ticket {
                log::debug!("dropping a configuration that a newer load has replaced");
                return;
            }
            inner.published_ticket = ticket;
            inner.reload(loaded);
        }
        self.notify_subscribers();
    }

    /// Calls every subscriber, with the lock released: a subscriber may read
    /// the configuration (`configuration()` takes that lock), or subscribe and
    /// unsubscribe. A reload that comes in while this is going on is not lost:
    /// the subscribers are called once more.
    fn notify_subscribers(&self) {
        let subscribers = {
            let mut inner = self.inner.lock().unwrap();
            if inner.notifying {
                inner.renotify = true;
                return;
            }
            inner.notifying = true;
            std::mem::take(&mut inner.subscribers)
        };
        let mut running = Notifying {
            configuration: self,
            subscribers,
        };
        loop {
            running.subscribers.retain(|_, notify| notify());

            let mut inner = self.inner.lock().unwrap();
            if !inner.renotify {
                break;
            }
            inner.renotify = false;
            // Take in what was subscribed meanwhile, leave out what was not.
            let gone = std::mem::take(&mut inner.unsubscribed_meanwhile);
            for id in gone {
                running.subscribers.remove(&id);
            }
            running
                .subscribers
                .extend(std::mem::take(&mut inner.subscribers));
        }
    }

    /// For tests: publishes as a load that has just been made.
    #[cfg(test)]
    fn publish_now(&self, loaded: LoadedConfig) {
        let ticket = self.next_ticket.fetch_add(1, Ordering::SeqCst) + 1;
        self.publish(ticket, loaded);
    }

    /// Returns a copy of any captured error message.
    /// The error message is not cleared.
    pub fn get_error(&self) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner.error.as_ref().cloned()
    }

    pub fn get_warnings_and_errors(&self) -> Vec<String> {
        let mut result = vec![];
        let inner = self.inner.lock().unwrap();
        if let Some(error) = &inner.error {
            result.push(error.clone());
        }
        for warning in &inner.warnings {
            result.push(warning.clone());
        }
        result
    }
}

impl Default for Configuration {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct ConfigHandle {
    config: Arc<Config>,
    generation: usize,
}

impl ConfigHandle {
    /// Returns the generation number for the configuration,
    /// allowing consuming code to know whether the config
    /// has been reloading since they last derived some
    /// information from the configuration
    pub fn generation(&self) -> usize {
        self.generation
    }

    pub fn default_config() -> Self {
        Self {
            config: Arc::new(Config::default_config()),
            generation: 0,
        }
    }

    /// Wrap an already-constructed `Config` in a handle *without* touching
    /// the process-wide configuration (unlike `use_this_configuration` +
    /// `configuration()`, which mutate global state shared with every other
    /// test in the same binary). Intended for tests that need to feed a
    /// synthetic config into something that takes a `ConfigHandle`, e.g.
    /// `InputMap::new`.
    pub fn from_config(config: Config) -> Self {
        Self {
            config: Arc::new(config),
            generation: 0,
        }
    }

    pub fn unicode_version(&self) -> UnicodeVersion {
        UnicodeVersion {
            version: self.config.unicode_version,
            ambiguous_are_wide: self.config.treat_east_asian_ambiguous_width_as_wide,
            cell_widths: CellWidth::compile_to_map(self.config.cell_widths.clone()),
        }
    }
}

impl std::ops::Deref for ConfigHandle {
    type Target = Config;
    fn deref(&self) -> &Config {
        &self.config
    }
}

pub struct LoadedConfig {
    pub config: anyhow::Result<Config>,
    pub file_name: Option<PathBuf>,
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod reload_notify_test {
    use super::*;
    use std::sync::atomic::AtomicUsize as StdAtomicUsize;

    /// Build a minimal `LoadedConfig` carrying the default `Config`, as if
    /// `Config::load()` had succeeded, without touching the filesystem or the
    /// process-wide `CONFIG`/`CONFIG_OVERRIDES` singletons that other tests in
    /// this crate serialize on (see `CONFIG_OVERRIDES_TEST_LOCK` in
    /// `config.rs`). This lets the notification-fanout behavior below be
    /// exercised against a private `Configuration` instance in complete
    /// isolation.
    fn loaded_default() -> LoadedConfig {
        LoadedConfig {
            config: Ok(Config::default_config()),
            file_name: None,
            warnings: vec![],
        }
    }

    /// UP-46 investigation: every live TermWindow subscribes to config
    /// reloads via `subscribe_to_config_reload` (see
    /// `onlyterm-gui/src/termwindow/mod.rs`'s `TermWindow::new_window`), and
    /// *every* reload trigger -- the config-file watcher, the OS
    /// `AppearanceChanged` notification handler, and manual
    /// Ctrl+Shift+R -- funnels through this same
    /// `Configuration::reload`/`ConfigInner::reload` -> `ConfigInner::notify`
    /// path (`config::reload()` at the top of this module just calls
    /// `CONFIG.reload()`, which is this method).
    ///
    /// The reported symptom for UP-46 (upstream #3328/#5451/#6607/#2446/#4437)
    /// is that a live theme/appearance change doesn't reach every open
    /// window. This test locks in that the shared fanout mechanism itself is
    /// not the culprit: a single `reload()` call synchronously invokes every
    /// subscriber registered so far -- there is no "notify only the window
    /// that triggered the reload" shortcut, no skip based on subscription
    /// order, and no silently dropped subscriber. If this ever regresses (for
    /// example, someone reintroduces an early-return once `find` on the
    /// map hits one match, or a `HashMap` iteration accidentally gets bounded)
    /// this test fails immediately, without needing multiple live OS windows.
    ///
    /// What this test deliberately does NOT and CANNOT establish (see the
    /// UP-46 session notes): whether every OS-level window HWND actually
    /// receives its own `WM_SETTINGCHANGE`/`AppearanceChanged` notification in
    /// the same tick, and whether each window's own
    /// `on("window-config-reloaded", ...)` handler (which
    /// independently calls `window.get_appearance()` and
    /// `window.set_config_overrides()`, per
    /// `docs/config/reference/window/get_appearance.md`) observes a consistent
    /// appearance value across windows. That requires multiple live native
    /// windows and a real OS theme toggle, which is outside what a unit test
    /// in this crate can exercise.
    #[test]
    fn reload_notifies_every_subscriber_not_just_one() {
        let configuration = Configuration::new();

        const N: usize = 5;
        let counters: Vec<Arc<StdAtomicUsize>> =
            (0..N).map(|_| Arc::new(StdAtomicUsize::new(0))).collect();

        let _subs: Vec<ConfigSubscription> = counters
            .iter()
            .map(|counter| {
                let counter = Arc::clone(counter);
                ConfigSubscription(configuration.subscribe(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    true
                }))
            })
            .collect();

        configuration.publish_now(loaded_default());

        for (idx, counter) in counters.iter().enumerate() {
            assert_eq!(
                counter.load(Ordering::SeqCst),
                1,
                "subscriber {idx} of {N} was not notified by a single reload() call \
                 (per-window updates should all fire together, not a subset)"
            );
        }

        // A second reload should notify all of them again -- confirms no
        // subscriber gets silently dropped after the first cycle (which
        // would manifest as "the first appearance change works, later ones
        // don't reach every window").
        configuration.publish_now(loaded_default());

        for (idx, counter) in counters.iter().enumerate() {
            assert_eq!(
                counter.load(Ordering::SeqCst),
                2,
                "subscriber {idx} of {N} stopped receiving notifications after the first reload"
            );
        }
    }
}

#[cfg(test)]
mod publish_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize as StdAtomicUsize;

    fn loaded_with(scrollback: usize) -> LoadedConfig {
        let mut config = Config::default_config();
        config.scrollback_lines = scrollback;
        LoadedConfig {
            config: Ok(config),
            file_name: None,
            warnings: vec![],
        }
    }

    fn scrollback_of(configuration: &Configuration) -> usize {
        configuration.get().scrollback_lines
    }

    /// A subscriber that reads the configuration used to wait for the lock
    /// that the reload that called it was holding, for ever.
    #[test]
    fn a_subscriber_can_read_the_configuration_it_is_told_about() {
        let configuration = Arc::new(Configuration::new());
        let seen = Arc::new(StdAtomicUsize::new(0));
        let _id = {
            let reader = Arc::clone(&configuration);
            let seen = Arc::clone(&seen);
            configuration.subscribe(move || {
                seen.store(scrollback_of(&reader), Ordering::SeqCst);
                true
            })
        };

        let publisher = {
            let configuration = Arc::clone(&configuration);
            std::thread::spawn(move || configuration.publish_now(loaded_with(777)))
        };
        // Bounded: the old behaviour never comes back.
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            publisher.join().unwrap();
            done.send(()).ok();
        });
        finished
            .recv_timeout(Duration::from_secs(30))
            .expect("the reload waited for a subscriber that waited for it");

        assert_eq!(seen.load(Ordering::SeqCst), 777);
    }

    #[test]
    fn a_subscriber_can_subscribe_while_it_is_called_and_an_unsubscribed_one_is_not_called() {
        let configuration = Arc::new(Configuration::new());
        let calls = Arc::new(StdAtomicUsize::new(0));
        let late_calls = Arc::new(StdAtomicUsize::new(0));
        let late: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));

        let _first = {
            let inner_configuration = Arc::clone(&configuration);
            let calls = Arc::clone(&calls);
            let late_calls = Arc::clone(&late_calls);
            let late = Arc::clone(&late);
            configuration.subscribe(move || {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    let late_calls = Arc::clone(&late_calls);
                    let id = inner_configuration.subscribe(move || {
                        late_calls.fetch_add(1, Ordering::SeqCst);
                        true
                    });
                    *late.lock().unwrap() = Some(id);
                }
                true
            })
        };

        configuration.publish_now(loaded_with(1));
        assert_eq!(late_calls.load(Ordering::SeqCst), 0, "not told of this one");
        configuration.publish_now(loaded_with(2));
        assert_eq!(late_calls.load(Ordering::SeqCst), 1, "told of the next");

        // Unsubscribed, it is not called again.
        let id = late.lock().unwrap().take().expect("it was subscribed");
        configuration.unsub(id);
        configuration.publish_now(loaded_with(3));
        assert_eq!(late_calls.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_subscriber_that_unsubscribes_another_while_called_is_obeyed() {
        let configuration = Arc::new(Configuration::new());
        let victim_calls = Arc::new(StdAtomicUsize::new(0));
        let victim = Arc::new(Mutex::new(None::<usize>));

        // The killer is subscribed first, so that it is called first.
        let _killer = {
            let inner_configuration = Arc::clone(&configuration);
            let victim = Arc::clone(&victim);
            configuration.subscribe(move || {
                if let Some(id) = victim.lock().unwrap().take() {
                    inner_configuration.unsub(id);
                }
                true
            })
        };
        let id = {
            let victim_calls = Arc::clone(&victim_calls);
            configuration.subscribe(move || {
                victim_calls.fetch_add(1, Ordering::SeqCst);
                true
            })
        };
        *victim.lock().unwrap() = Some(id);

        configuration.publish_now(loaded_with(1));
        configuration.publish_now(loaded_with(2));

        // Gone for good: not put back after the callbacks, and not called again.
        assert!(victim_calls.load(Ordering::SeqCst) <= 1);
        let after_first = victim_calls.load(Ordering::SeqCst);
        configuration.publish_now(loaded_with(3));
        assert_eq!(victim_calls.load(Ordering::SeqCst), after_first);
    }

    #[test]
    fn a_reload_that_comes_in_while_the_subscribers_are_called_is_not_lost() {
        let configuration = Arc::new(Configuration::new());
        let calls = Arc::new(StdAtomicUsize::new(0));
        let _id = {
            let inner_configuration = Arc::clone(&configuration);
            let calls = Arc::clone(&calls);
            configuration.subscribe(move || {
                // The first call is itself the cause of another reload.
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    inner_configuration.publish_now(loaded_with(2));
                }
                true
            })
        };

        configuration.publish_now(loaded_with(1));

        assert_eq!(scrollback_of(&configuration), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "told of both reloads");
    }

    #[test]
    fn a_subscriber_that_panics_does_not_lose_the_others() {
        let configuration = Arc::new(Configuration::new());
        let survivor_calls = Arc::new(StdAtomicUsize::new(0));
        let _survivor = {
            let survivor_calls = Arc::clone(&survivor_calls);
            configuration.subscribe(move || {
                survivor_calls.fetch_add(1, Ordering::SeqCst);
                true
            })
        };
        let explode = Arc::new(AtomicBool::new(true));
        let _bomb = {
            let explode = Arc::clone(&explode);
            configuration.subscribe(move || {
                if explode.load(Ordering::SeqCst) {
                    panic!("a subscriber that fails");
                }
                true
            })
        };

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            configuration.publish_now(loaded_with(1));
        }));
        assert!(result.is_err());

        // The configuration is still usable, and nobody was lost.
        explode.store(false, Ordering::SeqCst);
        let before = survivor_calls.load(Ordering::SeqCst);
        configuration.publish_now(loaded_with(2));
        assert_eq!(scrollback_of(&configuration), 2);
        assert_eq!(survivor_calls.load(Ordering::SeqCst), before + 1);
    }

    /// Two reloads, the older of which is slow: it must not replace the newer.
    #[test]
    fn a_slow_old_load_does_not_replace_a_newer_one() {
        let configuration = Configuration::new();
        let old_ticket = configuration.next_ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let new_ticket = configuration.next_ticket.fetch_add(1, Ordering::SeqCst) + 1;

        // The newer finishes first...
        configuration.publish(new_ticket, loaded_with(200));
        // ...and the older after it.
        configuration.publish(old_ticket, loaded_with(100));

        assert_eq!(scrollback_of(&configuration), 200);
    }

    #[test]
    fn a_dropped_load_does_not_tell_the_subscribers() {
        let configuration = Configuration::new();
        let calls = Arc::new(StdAtomicUsize::new(0));
        let _id = {
            let calls = Arc::clone(&calls);
            configuration.subscribe(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                true
            })
        };
        let old = configuration.next_ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let new = configuration.next_ticket.fetch_add(1, Ordering::SeqCst) + 1;
        configuration.publish(new, loaded_with(2));
        configuration.publish(old, loaded_with(1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod settle_tests {
    use super::*;
    use notify::event::ModifyKind;
    use notify::EventKind;
    use std::sync::mpsc;

    fn modified(path: &str) -> notify::Result<notify::Event> {
        Ok(notify::Event::new(EventKind::Modify(ModifyKind::Any)).add_path(PathBuf::from(path)))
    }

    #[test]
    fn repeated_events_for_one_path_are_one_path() {
        let (tx, rx) = mpsc::channel();
        for _ in 0..1000 {
            tx.send(modified("config.ktav")).unwrap();
        }
        tx.send(modified("other.ktav")).unwrap();

        let paths = settle(
            &rx,
            vec![PathBuf::from("config.ktav")],
            Duration::from_millis(30),
            Duration::from_secs(5),
        );

        assert_eq!(
            paths.into_iter().collect::<Vec<_>>(),
            [PathBuf::from("config.ktav"), PathBuf::from("other.ktav")]
        );
    }

    #[test]
    fn a_quiet_period_ends_the_wait() {
        let (_tx, rx) = mpsc::channel();
        let started = Instant::now();
        let paths = settle(
            &rx,
            vec![PathBuf::from("a")],
            Duration::from_millis(30),
            Duration::from_secs(30),
        );
        assert_eq!(paths.len(), 1);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A program that touches the file all the time does not keep the reload
    /// away for ever: the wait ends at the limit.
    #[test]
    fn events_that_never_stop_do_not_hold_the_wait_for_ever() {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let producer = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(Ordering::SeqCst) {
                    // A new path each time too: the list stays what the paths
                    // are, not what the events are.
                    if tx.send(modified(&format!("file-{}", n % 3))).is_err() {
                        break;
                    }
                    n += 1;
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };

        let started = Instant::now();
        let paths = settle(
            &rx,
            vec![PathBuf::from("file-0")],
            Duration::from_millis(100),
            Duration::from_millis(400),
        );
        let waited = started.elapsed();
        stop.store(true, Ordering::SeqCst);
        producer.join().unwrap();

        assert!(waited >= Duration::from_millis(350), "{waited:?}");
        assert!(waited < Duration::from_secs(10), "{waited:?}");
        assert_eq!(paths.len(), 3);
    }

    #[test]
    fn events_that_are_not_changes_are_not_paths() {
        let access = notify::Event::new(EventKind::Access(notify::event::AccessKind::Any))
            .add_path(PathBuf::from("a"));
        assert!(changed_paths(access).is_empty());
    }
}
