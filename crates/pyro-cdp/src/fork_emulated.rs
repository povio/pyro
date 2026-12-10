//! Thread-mode emulation of `serve --fork` for platforms without POSIX
//! `fork()` (Windows).
//!
//! Each connection runs on its own browser thread (`serve_browser`), while a
//! process-local registry implements [`ForkProfiles`] (`setup`, `base` derived
//! snapshots, shared named profiles, leases, and side-by-side profile booting).
//! Warm-up threads pre-boot each profile (and `--prepare` root pages) so the
//! first connection for a profile receives an already-booted and settled
//! `Browser`; subsequent connections boot on demand on their own thread.

#![cfg_attr(unix, allow(dead_code))]

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::engine::{BrowserProfile, EngineHost};
use crate::outbox::{Outbound, OutboundRx, Outbox, DEFAULT_OUTBOUND_BUDGET};
use crate::serve::{AfterServe, ServeOptions};
use crate::server::ServerConfig;
use crate::target::{
    Browser, ForkProfiles, Host, NamedProfile, PreparedProfile, ProfileRelease, ProfileStatus,
};
use crate::ws::OutFrame;

/// A loaded page with no request or navigation in flight counts as quiet
/// after this long, matching `fork::QUIET_WAIT`.
const QUIET_WAIT: Duration = Duration::from_secs(2);

/// A page that has not loaded by then is settled as it is.
const LOAD_WAIT: Duration = Duration::from_secs(30);

/// A profile's setup steps must finish within this.
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);

/// A derived profile's connection waits at most this long for its profile
/// (and its base) to finish booting.
const DERIVE_WAIT: Duration = Duration::from_secs(90);

/// Whether this build supports `serve --fork` (always true via thread-mode
/// emulation on non-Unix platforms).
pub fn supported() -> bool {
    true
}

/// Internal Unix template entry point; unused on non-Unix platforms.
pub fn template_main(_options: &ServeOptions, _socket: &Path) -> ExitCode {
    eprintln!("pyro serve: --template is only used on Unix");
    ExitCode::from(2)
}

pub fn cleanup_for_exit() {}

pub fn remove_stale_sockets() {}

/// Connection handed off from the server accept loop to a warm-up or
/// connection thread.
struct EmulatedAssignment {
    socket: std::net::TcpStream,
    buffered: Vec<u8>,
    finished: tokio::sync::oneshot::Sender<()>,
}

/// Handle to the thread-mode emulated fork registry for a `serve --fork`
/// server.
pub struct Template {
    options: ServeOptions,
    init: std::sync::OnceLock<Result<Arc<EmulatedRegistry>, String>>,
}

impl Template {
    /// Stores `options` and defers initializing the registry until
    /// [`Self::wait_ready`] (mirroring Unix where option validation runs first).
    ///
    /// # Safety
    /// Matches [`crate::fork::Template::spawn`]; no invariants are required on
    /// non-Unix platforms.
    pub unsafe fn spawn(options: &ServeOptions) -> std::io::Result<Self> {
        Ok(Self { options: options.clone(), init: std::sync::OnceLock::new() })
    }

    fn registry(&self) -> std::io::Result<&Arc<EmulatedRegistry>> {
        let res = self.init.get_or_init(|| EmulatedRegistry::new(&self.options));
        res.as_ref().map_err(|e| std::io::Error::other(e.clone()))
    }

    /// Ensures the emulated registry and initial profile state are ready.
    pub fn wait_ready(&self) -> std::io::Result<()> {
        self.registry().map(|_| ())
    }

    /// Dispatches an upgraded CDP connection to the appropriate profile (or
    /// root `--prepare` snapshot), returning a receiver that resolves once the
    /// connection's browser thread finishes.
    pub fn connect(
        &self,
        socket: std::net::TcpStream,
        buffered: Vec<u8>,
        profile: Option<usize>,
    ) -> std::io::Result<tokio::sync::oneshot::Receiver<()>> {
        let registry = Arc::clone(self.registry()?);
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let assignment = EmulatedAssignment { socket, buffered, finished: finished_tx };
        dispatch_connection(registry, assignment, profile)?;
        Ok(finished_rx)
    }
}

impl Drop for Template {
    fn drop(&mut self) {
        if let Some(Ok(registry)) = self.init.get() {
            registry.shutdown();
        }
    }
}

struct ProfileEntry {
    definition: PreparedProfile,
    active: bool,
    status: ProfileStatus,
    pinned: bool,
    warm: Option<std::sync::mpsc::SyncSender<EmulatedAssignment>>,
}

struct Named {
    id: usize,
    holders: HashSet<u64>,
}

struct RegistryState {
    profiles: Vec<ProfileEntry>,
    names: HashMap<String, Named>,
    next_lease: u64,
    root_warm: Option<std::sync::mpsc::SyncSender<EmulatedAssignment>>,
    root_ready: bool,
    root_error: Option<String>,
    shutdown: bool,
}

struct EmulatedRegistry {
    state: Mutex<RegistryState>,
    changed: Condvar,
    browser_profile: Arc<BrowserProfile>,
    config: ServerConfig,
    prepare_count: usize,
}

impl EmulatedRegistry {
    fn new(options: &ServeOptions) -> Result<Arc<Self>, String> {
        let profile = crate::serve::browser_profile(options)?;
        profile.net.static_files.join_preload().map_err(|_| "preloading static files panicked".to_string())?;
        let prepare_count = profile.prepared.len();
        let initial_profiles: Vec<ProfileEntry> = profile
            .prepared
            .iter()
            .map(|p| ProfileEntry {
                definition: one_page(p),
                active: true,
                status: if prepare_count > 0 { ProfileStatus::Booting } else { ProfileStatus::Ready },
                pinned: true,
                warm: None,
            })
            .collect();
        let registry = Arc::new(Self {
            state: Mutex::new(RegistryState {
                profiles: initial_profiles,
                names: HashMap::new(),
                next_lease: 1,
                root_warm: None,
                root_ready: prepare_count == 0,
                root_error: None,
                shutdown: false,
            }),
            changed: Condvar::new(),
            browser_profile: Arc::new(profile),
            config: options.server.clone(),
            prepare_count,
        });
        if prepare_count > 0 {
            let reg = Arc::clone(&registry);
            std::thread::Builder::new()
                .name("pyro-emulated-root".into())
                .spawn(move || run_root_warm(reg))
                .map_err(|e| format!("cannot start root warm thread: {e}"))?;
        }
        Ok(registry)
    }

    fn shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.shutdown = true;
        state.root_warm = None;
        for entry in &mut state.profiles {
            entry.warm = None;
        }
        self.changed.notify_all();
    }

    fn open_lease(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let lease = state.next_lease;
        state.next_lease += 1;
        lease
    }

    fn release_lease(&self, lease: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let held: Vec<String> =
            state.names.iter().filter(|(_, n)| n.holders.contains(&lease)).map(|(name, _)| name.clone()).collect();
        for name in held {
            Self::release_locked(&mut state, &name, lease);
        }
        self.changed.notify_all();
    }

    fn register(
        self: &Arc<Self>,
        profile: &PreparedProfile,
        name: Option<&str>,
        lease: Option<u64>,
    ) -> Result<(usize, ProfileStatus), String> {
        let (id, status, needs_spawn) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let profile = inherit_from_base(&state, one_page(profile))?;
            if let Some(name) = name {
                if let Some((named_id, failed, same, status, has_holders)) = state.names.get(name).map(|named| {
                    let entry = &state.profiles[named.id];
                    (
                        named.id,
                        matches!(entry.status, ProfileStatus::Failed { .. }),
                        entry.definition == profile,
                        entry.status.clone(),
                        !named.holders.is_empty(),
                    )
                }) {
                    if same && !failed {
                        if let Some(lease) = lease {
                            state.names.get_mut(name).expect("just checked").holders.insert(lease);
                        }
                        return Ok((named_id, status));
                    }
                    if !same && has_holders {
                        return Err(format!(
                            "profile {name} is registered with a different definition (release it first)"
                        ));
                    }
                }
                let (id, status, needs_spawn) = Self::boot_locked(&mut state, profile)?;
                let mut holders = HashSet::new();
                if let Some(lease) = lease {
                    holders.insert(lease);
                }
                if let Some(old) = state.names.remove(name) {
                    holders.extend(old.holders);
                    if old.id != id {
                        Self::retire_unused_locked(&mut state, old.id);
                    }
                }
                state.names.insert(name.to_owned(), Named { id, holders });
                (id, status, needs_spawn)
            } else {
                let (id, status, needs_spawn) = Self::boot_locked(&mut state, profile)?;
                state.profiles[id].pinned = true;
                (id, status, needs_spawn)
            }
        };
        if needs_spawn {
            let reg = Arc::clone(self);
            std::thread::Builder::new()
                .name(format!("pyro-emulated-profile-{id}"))
                .spawn(move || run_profile_warm(reg, id))
                .map_err(|e| format!("cannot start profile warm thread: {e}"))?;
        }
        Ok((id, status))
    }

    fn adopt(&self, name: &str, lease: u64) -> Result<(usize, PreparedProfile, ProfileStatus), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = state.names.get(name).ok_or_else(|| format!("no profile {name}"))?.id;
        let status = state.profiles[id].status.clone();
        let def = state.profiles[id].definition.clone();
        if !matches!(status, ProfileStatus::Failed { .. }) {
            if let Some(named) = state.names.get_mut(name) {
                named.holders.insert(lease);
            }
        }
        Ok((id, def, status))
    }

    fn release(&self, name: &str, lease: u64) -> Result<ProfileRelease, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let release = Self::release_locked(&mut state, name, lease);
        self.changed.notify_all();
        Ok(release)
    }

    fn release_locked(state: &mut RegistryState, name: &str, lease: u64) -> ProfileRelease {
        let Some(named) = state.names.get_mut(name) else {
            return ProfileRelease::default();
        };
        if !named.holders.remove(&lease) {
            return ProfileRelease::default();
        }
        let id = named.id;
        ProfileRelease { released: true, retired: Self::retire_unused_locked(state, id) }
    }

    fn unregister(&self, id: usize) -> Result<bool, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if id >= state.profiles.len() {
            return Err("Unknown prepared profile".into());
        }
        if !state.profiles[id].active {
            return Ok(false);
        }
        if state.profiles.iter().any(|p| p.active && p.definition.base == Some(id)) {
            return Err("Prepared profile still has dependent profiles".into());
        }
        Self::retire_entry_locked(&mut state, id);
        self.changed.notify_all();
        Ok(true)
    }

    fn list(&self) -> Result<Vec<NamedProfile>, String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<NamedProfile> = state
            .names
            .iter()
            .map(|(name, n)| {
                let entry = &state.profiles[n.id];
                NamedProfile {
                    name: name.clone(),
                    profile_id: n.id,
                    holders: n.holders.len(),
                    url: entry.definition.url.clone(),
                    base: entry.definition.base,
                    status: entry.status.clone(),
                }
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    fn status(&self, id: usize) -> Result<ProfileStatus, String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if id >= state.profiles.len() || !state.profiles[id].active {
            return Err("Unknown prepared profile".into());
        }
        Ok(state.profiles[id].status.clone())
    }

    fn boot_locked(state: &mut RegistryState, profile: PreparedProfile) -> Result<(usize, ProfileStatus, bool), String> {
        if let Some(id) = state.profiles.iter().enumerate().find_map(|(id, entry)| {
            let usable = entry.active && !matches!(entry.status, ProfileStatus::Failed { .. });
            (usable && entry.definition == profile).then_some(id)
        }) {
            return Ok((id, state.profiles[id].status.clone(), false));
        }
        if let Some(base) = profile.base {
            if base >= state.profiles.len() || !state.profiles[base].active {
                return Err(format!("no profile {base} to start from"));
            }
        }
        let active = state.profiles.iter().filter(|p| p.active).map(|p| &p.definition);
        if let Some(conflict) = profile.timezone_conflict(active) {
            return Err(conflict);
        }
        let id = state.profiles.len();
        let base = profile.base;
        state.profiles.push(ProfileEntry {
            definition: profile,
            active: true,
            status: ProfileStatus::Booting,
            pinned: false,
            warm: None,
        });
        if let Some(base) = base {
            if let ProfileStatus::Failed { error } = &state.profiles[base].status {
                let error = format!("base profile {} failed: {error}", label_locked(state, base));
                Self::record_failure_locked(state, id, error);
                return Ok((id, state.profiles[id].status.clone(), false));
            }
        }
        Ok((id, ProfileStatus::Booting, true))
    }

    fn record_failure_locked(state: &mut RegistryState, id: usize, error: String) {
        if id >= state.profiles.len() || !state.profiles[id].active {
            return;
        }
        if matches!(state.profiles[id].status, ProfileStatus::Failed { .. }) {
            return;
        }
        state.profiles[id].status = ProfileStatus::Failed { error: error.clone() };
        state.profiles[id].warm = None;
        let derived: Vec<usize> = state
            .profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| p.active && p.definition.base == Some(id))
            .filter(|(_, p)| !matches!(p.status, ProfileStatus::Failed { .. }))
            .map(|(c, _)| c)
            .collect();
        let label = label_locked(state, id);
        for child in derived {
            let child_error = format!("base profile {label} failed: {error}");
            eprintln!("pyro: template: profile {child}: {child_error}");
            Self::record_failure_locked(state, child, child_error);
        }
    }

    fn retire_unused_locked(state: &mut RegistryState, id: usize) -> bool {
        if id >= state.profiles.len() || !state.profiles[id].active || state.profiles[id].pinned {
            return false;
        }
        if state.names.values().any(|n| n.id == id && !n.holders.is_empty()) {
            return false;
        }
        if state.profiles.iter().any(|p| p.active && p.definition.base == Some(id)) {
            return false;
        }
        let base = state.profiles[id].definition.base;
        Self::retire_entry_locked(state, id);
        if let Some(base) = base {
            Self::retire_unused_locked(state, base);
        }
        true
    }

    fn retire_entry_locked(state: &mut RegistryState, id: usize) {
        let entry = &mut state.profiles[id];
        entry.active = false;
        entry.warm = None;
        entry.definition.url.clear();
        entry.definition.init_scripts.clear();
        entry.definition.cookies.clear();
        entry.definition.setup.clear();
        entry.definition.viewport = None;
        entry.definition.base = None;
        entry.definition.user_agent = None;
        entry.definition.proxy_server = None;
        entry.definition.proxy_bypass_list = None;
        entry.definition.locale = None;
        entry.definition.timezone_id = None;
        state.names.retain(|_, n| n.id != id);
    }
}

fn label_locked(state: &RegistryState, id: usize) -> String {
    let mut names: Vec<&String> = state.names.iter().filter(|(_, n)| n.id == id).map(|(name, _)| name).collect();
    names.sort();
    names.first().map_or_else(|| id.to_string(), |name| (*name).clone())
}

fn inherit_from_base(state: &RegistryState, mut profile: PreparedProfile) -> Result<PreparedProfile, String> {
    let Some(base) = profile.base.filter(|&b| b < state.profiles.len() && state.profiles[b].active) else {
        return Ok(profile);
    };
    let of_base = &state.profiles[base].definition;
    let differs = |own: &Option<String>, base: &Option<String>| own.is_some() && own != base;
    if differs(&profile.user_agent, &of_base.user_agent)
        || differs(&profile.proxy_server, &of_base.proxy_server)
        || differs(&profile.proxy_bypass_list, &of_base.proxy_bypass_list)
        || differs(&profile.locale, &of_base.locale)
        || differs(&profile.timezone_id, &of_base.timezone_id)
    {
        return Err(format!(
            "a profile with a base has its base's userAgent, proxyServer, proxyBypassList, locale and \
             timezoneId (profile {}): leave them out",
            label_locked(state, base)
        ));
    }
    profile.user_agent.clone_from(&of_base.user_agent);
    profile.proxy_server.clone_from(&of_base.proxy_server);
    profile.proxy_bypass_list.clone_from(&of_base.proxy_bypass_list);
    profile.locale.clone_from(&of_base.locale);
    profile.timezone_id.clone_from(&of_base.timezone_id);
    Ok(profile)
}

/// Per-connection handle to the emulated registry; releases this connection's
/// named-profile holds when dropped.
struct ConnectionRegistry {
    registry: Arc<EmulatedRegistry>,
    lease: Cell<Option<u64>>,
}

impl ConnectionRegistry {
    fn new(registry: Arc<EmulatedRegistry>) -> Self {
        Self { registry, lease: Cell::new(None) }
    }

    fn ensure_lease(&self) -> u64 {
        if let Some(lease) = self.lease.get() {
            return lease;
        }
        let lease = self.registry.open_lease();
        self.lease.set(Some(lease));
        lease
    }
}

impl Drop for ConnectionRegistry {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.get() {
            self.registry.release_lease(lease);
        }
    }
}

impl ForkProfiles for ConnectionRegistry {
    fn register(&self, profile: &PreparedProfile, name: Option<&str>) -> Result<(usize, ProfileStatus), String> {
        let lease = name.map(|_| self.ensure_lease());
        self.registry.register(profile, name, lease)
    }

    fn adopt(&self, name: &str) -> Result<(usize, PreparedProfile, ProfileStatus), String> {
        let lease = self.ensure_lease();
        self.registry.adopt(name, lease)
    }

    fn release(&self, name: &str) -> Result<ProfileRelease, String> {
        let Some(lease) = self.lease.get() else {
            return Ok(ProfileRelease::default());
        };
        self.registry.release(name, lease)
    }

    fn unregister(&self, id: usize) -> Result<bool, String> {
        self.registry.unregister(id)
    }

    fn list(&self) -> Result<Vec<NamedProfile>, String> {
        self.registry.list()
    }

    fn status(&self, id: usize) -> Result<ProfileStatus, String> {
        self.registry.status(id)
    }
}

/// Dispatches a connection without blocking the caller: if a pre-booted warm
/// thread is already waiting, sends directly; otherwise spawns a worker thread
/// to wait or boot on demand.
fn dispatch_connection(
    registry: Arc<EmulatedRegistry>,
    mut assignment: EmulatedAssignment,
    profile: Option<usize>,
) -> std::io::Result<()> {
    {
        let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
        let warm = match profile {
            Some(id) if id < state.profiles.len() && state.profiles[id].active => state.profiles[id].warm.take(),
            None if registry.prepare_count > 0 => state.root_warm.take(),
            _ => None,
        };
        drop(state);
        if let Some(tx) = warm {
            match tx.try_send(assignment) {
                Ok(()) => return Ok(()),
                Err(std::sync::mpsc::TrySendError::Full(a) | std::sync::mpsc::TrySendError::Disconnected(a)) => {
                    assignment = a;
                }
            }
        }
    }
    std::thread::Builder::new()
        .name("pyro-emulated-conn".into())
        .spawn(move || match profile {
            Some(id) => serve_profile_connection(registry, assignment, id),
            None => serve_root_connection(registry, assignment),
        })
        .map(|_| ())
}

fn run_root_warm(registry: Arc<EmulatedRegistry>) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<EmulatedAssignment>(1);
    match boot_root_browser(&registry.browser_profile, registry.prepare_count) {
        Ok((mut browser, outbox, outbound)) => {
            let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return;
            }
            for i in 0..registry.prepare_count.min(state.profiles.len()) {
                state.profiles[i].status = ProfileStatus::Ready;
            }
            state.root_ready = true;
            state.root_warm = Some(tx);
            registry.changed.notify_all();
            drop(state);

            if let Ok(assignment) = rx.recv() {
                sync_unbooted_profiles(&registry, &mut browser, registry.prepare_count);
                browser.set_fork_child(Box::new(ConnectionRegistry::new(Arc::clone(&registry))));
                crate::serve::serve_browser(
                    browser,
                    outbox,
                    outbound,
                    assignment.socket,
                    &assignment.buffered,
                    registry.config.clone(),
                    AfterServe::TearDown,
                    None,
                );
                drop(assignment.finished);
            }
        }
        Err(err) => {
            let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
            state.root_error = Some(err);
            state.root_ready = true;
            registry.changed.notify_all();
        }
    }
}

fn run_profile_warm(registry: Arc<EmulatedRegistry>, id: usize) {
    let (chain, all_active) = {
        let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.shutdown || id >= state.profiles.len() || !state.profiles[id].active {
                return;
            }
            if matches!(state.profiles[id].status, ProfileStatus::Failed { .. }) {
                return;
            }
            if let Some(base) = state.profiles[id].definition.base {
                if base >= state.profiles.len() || !state.profiles[base].active {
                    let err = format!("no profile {base} to start from");
                    EmulatedRegistry::record_failure_locked(&mut state, id, err);
                    registry.changed.notify_all();
                    return;
                }
                match state.profiles[base].status.clone() {
                    ProfileStatus::Booting => {
                        state = registry.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    ProfileStatus::Failed { error } => {
                        let err = format!("base profile {} failed: {error}", label_locked(&state, base));
                        EmulatedRegistry::record_failure_locked(&mut state, id, err);
                        registry.changed.notify_all();
                        return;
                    }
                    ProfileStatus::Ready => break,
                }
            } else {
                break;
            }
        }
        let Some(chain) = collect_chain_locked(&state, id) else {
            return;
        };
        let all_active = collect_active_locked(&state);
        (chain, all_active)
    };

    match boot_profile_chain(&registry.browser_profile, &chain, &all_active) {
        Ok((mut browser, outbox, outbound)) => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<EmulatedAssignment>(1);
            let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown
                || id >= state.profiles.len()
                || !state.profiles[id].active
                || matches!(state.profiles[id].status, ProfileStatus::Failed { .. })
            {
                return;
            }
            state.profiles[id].status = ProfileStatus::Ready;
            state.profiles[id].warm = Some(tx);
            registry.changed.notify_all();
            drop(state);

            if let Ok(assignment) = rx.recv() {
                sync_unbooted_profiles(&registry, &mut browser, 0);
                browser.set_fork_child(Box::new(ConnectionRegistry::new(Arc::clone(&registry))));
                crate::serve::serve_browser(
                    browser,
                    outbox,
                    outbound,
                    assignment.socket,
                    &assignment.buffered,
                    registry.config.clone(),
                    AfterServe::TearDown,
                    None,
                );
                drop(assignment.finished);
            }
        }
        Err(err) => {
            eprintln!("pyro: template: profile {id}: {err}");
            let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
            EmulatedRegistry::record_failure_locked(&mut state, id, err);
            registry.changed.notify_all();
        }
    }
}

fn serve_root_connection(registry: Arc<EmulatedRegistry>, mut assignment: EmulatedAssignment) {
    if registry.prepare_count > 0 {
        let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + LOAD_WAIT;
        while !state.shutdown && !state.root_ready {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = registry.changed.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner());
            state = next;
        }
        if state.shutdown {
            return;
        }
        if let Some(tx) = state.root_warm.take() {
            drop(state);
            match tx.try_send(assignment) {
                Ok(()) => return,
                Err(std::sync::mpsc::TrySendError::Full(a) | std::sync::mpsc::TrySendError::Disconnected(a)) => {
                    assignment = a;
                }
            }
        }
    }

    let prepared = if registry.prepare_count > 0 {
        boot_root_browser(&registry.browser_profile, registry.prepare_count)
    } else {
        empty_browser(&registry.browser_profile)
    };
    match prepared {
        Ok((mut browser, outbox, outbound)) => {
            sync_unbooted_profiles(&registry, &mut browser, registry.prepare_count);
            browser.set_fork_child(Box::new(ConnectionRegistry::new(Arc::clone(&registry))));
            crate::serve::serve_browser(
                browser,
                outbox,
                outbound,
                assignment.socket,
                &assignment.buffered,
                registry.config.clone(),
                AfterServe::TearDown,
                None,
            );
        }
        Err(e) => {
            eprintln!("pyro: {e}");
        }
    }
    drop(assignment.finished);
}

fn serve_profile_connection(registry: Arc<EmulatedRegistry>, mut assignment: EmulatedAssignment, id: usize) {
    enum Action {
        ServeEmpty,
        ServeFailed(PreparedProfile, String),
        BootAndServe(Vec<(usize, PreparedProfile)>, Vec<(usize, PreparedProfile)>),
    }

    let action = {
        let mut state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + DERIVE_WAIT;
        while !state.shutdown
            && id < state.profiles.len()
            && state.profiles[id].active
            && matches!(state.profiles[id].status, ProfileStatus::Booting)
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = registry.changed.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner());
            state = next;
        }
        if state.shutdown {
            return;
        }
        if id < state.profiles.len() && state.profiles[id].active {
            if let Some(tx) = state.profiles[id].warm.take() {
                drop(state);
                match tx.try_send(assignment) {
                    Ok(()) => return,
                    Err(std::sync::mpsc::TrySendError::Full(a) | std::sync::mpsc::TrySendError::Disconnected(a)) => {
                        assignment = a;
                    }
                }
                state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
            }
            if id >= state.profiles.len() || !state.profiles[id].active {
                Action::ServeEmpty
            } else if let ProfileStatus::Failed { error } = &state.profiles[id].status {
                Action::ServeFailed(state.profiles[id].definition.clone(), error.clone())
            } else if let Some(chain) = collect_chain_locked(&state, id) {
                Action::BootAndServe(chain, collect_active_locked(&state))
            } else {
                Action::ServeEmpty
            }
        } else {
            Action::ServeEmpty
        }
    };

    let built = match action {
        Action::ServeEmpty => empty_browser(&registry.browser_profile),
        Action::ServeFailed(def, error) => failed_browser(&registry.browser_profile, id, def, error),
        Action::BootAndServe(chain, all_active) => match boot_profile_chain(&registry.browser_profile, &chain, &all_active) {
            Ok(b) => Ok(b),
            Err(err) => {
                let def = chain.last().map(|(_, d)| d.clone()).expect("non-empty chain");
                failed_browser(&registry.browser_profile, id, def, err)
            }
        },
    };

    match built {
        Ok((mut browser, outbox, outbound)) => {
            sync_unbooted_profiles(&registry, &mut browser, 0);
            browser.set_fork_child(Box::new(ConnectionRegistry::new(Arc::clone(&registry))));
            crate::serve::serve_browser(
                browser,
                outbox,
                outbound,
                assignment.socket,
                &assignment.buffered,
                registry.config.clone(),
                AfterServe::TearDown,
                None,
            );
        }
        Err(e) => {
            eprintln!("pyro: {e}");
        }
    }
    drop(assignment.finished);
}

fn collect_chain_locked(state: &RegistryState, id: usize) -> Option<Vec<(usize, PreparedProfile)>> {
    let mut chain = Vec::new();
    let mut cur = Some(id);
    let mut seen = HashSet::new();
    while let Some(idx) = cur {
        if !seen.insert(idx) || idx >= state.profiles.len() || !state.profiles[idx].active {
            return None;
        }
        let def = state.profiles[idx].definition.clone();
        cur = def.base;
        chain.push((idx, def));
    }
    chain.reverse();
    Some(chain)
}

fn collect_active_locked(state: &RegistryState) -> Vec<(usize, PreparedProfile)> {
    state
        .profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| p.active)
        .map(|(i, p)| (i, p.definition.clone()))
        .collect()
}

/// Ensures every active profile beyond `start_from` has a definition slot in
/// `browser` (without booting pages for it) so `acquirePreparedPage` can give
/// the `?profile=N` hint when asked for a profile served on another URL.
fn sync_unbooted_profiles(registry: &EmulatedRegistry, browser: &mut Browser<EngineHost>, start_from: usize) {
    let active: Vec<(usize, PreparedProfile)> = {
        let state = registry.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .profiles
            .iter()
            .enumerate()
            .skip(start_from)
            .filter(|(_, p)| p.active)
            .map(|(i, p)| (i, p.definition.clone()))
            .collect()
    };
    let existing = browser.prepared_profiles().len();
    for (id, def) in active {
        if id >= existing {
            browser.set_prepared_profile(id, def);
        }
    }
}

fn empty_browser(browser_profile: &BrowserProfile) -> Result<(Browser<EngineHost>, Outbox, OutboundRx), String> {
    let thread = EngineHost::prepare_thread_with(browser_profile, false).map_err(|e| e.message)?;
    let (outbox, outbound) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
    let host = EngineHost::with_thread(thread, outbox.clone(), EngineHost::body_budget()).map_err(|e| e.message)?;
    Ok((Browser::new(host), outbox, outbound))
}

fn failed_browser(
    browser_profile: &BrowserProfile,
    id: usize,
    def: PreparedProfile,
    error: String,
) -> Result<(Browser<EngineHost>, Outbox, OutboundRx), String> {
    let (mut browser, outbox, outbound) = empty_browser(browser_profile)?;
    browser.set_prepared_profile(id, def);
    browser.fail_prepared_profile(id, error);
    Ok((browser, outbox, outbound))
}

fn boot_root_browser(
    browser_profile: &BrowserProfile,
    prepare_count: usize,
) -> Result<(Browser<EngineHost>, Outbox, OutboundRx), String> {
    let mut thread = EngineHost::prepare_thread_with(browser_profile, true).map_err(|e| e.message)?;
    let profiles: Vec<PreparedProfile> = browser_profile.prepared.iter().take(prepare_count).map(one_page).collect();
    let pages = EngineHost::preboot(&mut thread, &profiles);
    let (outbox, mut outbound) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
    let mut host = EngineHost::with_thread(thread, outbox.clone(), EngineHost::body_budget()).map_err(|e| e.message)?;
    host.adopt_prebooted(pages);
    let mut browser = Browser::with_prepared(host, profiles);
    wait_all_pages_ready(&mut browser, &mut outbound);
    browser.host().thread.browser.engine.settle();
    Ok((browser, outbox, outbound))
}

fn boot_profile_chain(
    browser_profile: &BrowserProfile,
    chain: &[(usize, PreparedProfile)],
    all_active: &[(usize, PreparedProfile)],
) -> Result<(Browser<EngineHost>, Outbox, OutboundRx), String> {
    let (root_id, _) = chain.first().ok_or_else(|| "empty profile chain".to_owned())?;
    let thread = EngineHost::prepare_thread_with(browser_profile, true).map_err(|e| e.message)?;
    let (outbox, mut outbound) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
    let host = EngineHost::with_thread(thread, outbox.clone(), EngineHost::body_budget()).map_err(|e| e.message)?;
    let mut browser = Browser::new(host);
    for (id, def) in all_active {
        browser.set_prepared_profile(*id, def.clone());
    }
    for (id, def) in chain {
        browser.set_prepared_profile(*id, def.clone());
    }
    if !browser.boot_prepared_profile(*root_id) {
        let url = &browser.prepared_profiles()[*root_id].url;
        return Err(format!("cannot boot a page at {url}"));
    }

    let mut current_owner = *root_id;
    let mut started = Instant::now();
    let mut loaded_at = None;
    let mut loaded = wait_single_page_ready(&mut browser, &mut outbound, current_owner, started, &mut loaded_at);

    for (pid, def) in chain {
        if !def.setup.is_empty() {
            if !loaded {
                let url = &def.url;
                let page_key = browser
                    .prepared_pages()
                    .into_iter()
                    .find(|(p, _)| *p == current_owner)
                    .map(|(_, k)| k);
                let why = match page_key.is_some_and(|k| browser.host().page_needs_navigation(k)) {
                    true => "its navigation failed",
                    false => "it was still loading",
                };
                return Err(format!("setup: the page did not load within {} s ({url}: {why})", LOAD_WAIT.as_secs()));
            }
            run_setup(&mut browser, &mut outbound, *pid, current_owner, &def.setup).map_err(|e| setup_error(&e))?;
            current_owner = *pid;
            started = Instant::now();
            loaded_at = None;
            loaded = wait_single_page_ready(&mut browser, &mut outbound, current_owner, started, &mut loaded_at);
        } else if current_owner != *pid {
            browser.relabel_prepared(current_owner, *pid);
            current_owner = *pid;
        }
    }

    if loaded {
        browser.host().thread.browser.engine.settle();
    }
    Ok((browser, outbox, outbound))
}

fn run_setup(
    browser: &mut Browser<EngineHost>,
    outbound: &mut OutboundRx,
    id: usize,
    page_of: usize,
    steps: &[Value],
) -> Result<(), String> {
    let page = run_cdp_command(
        browser,
        outbound,
        None,
        "Pyro.acquirePreparedPage",
        serde_json::json!({ "profileId": page_of, "attach": true }),
    )?;
    let (Some(target), Some(session)) = (page["targetId"].as_str(), page["sessionId"].as_str()) else {
        return Err("acquirePreparedPage: no target".into());
    };
    let (target, session) = (target.to_owned(), session.to_owned());
    let run = run_cdp_command(browser, outbound, Some(&session), "Pyro.run", serde_json::json!({ "steps": steps }));
    browser.return_to_prepared(&target).map_err(|e| e.message)?;
    if page_of != id {
        browser.relabel_prepared(page_of, id);
    }
    drain_outbound(outbound);
    run.map(|_| ())
}

fn run_cdp_command(
    browser: &mut Browser<EngineHost>,
    outbound: &mut OutboundRx,
    session: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut message = serde_json::json!({ "id": id, "method": method, "params": params });
    if let Some(session) = session {
        message["sessionId"] = session.into();
    }
    let mut sink: Vec<OutFrame> = Vec::new();
    browser.handle_text(&message.to_string(), &mut sink);
    let deadline = Instant::now() + SETUP_TIMEOUT;
    loop {
        browser.host_mut().flush();
        let mut frames: Vec<Value> = sink.drain(..).filter_map(|f| frame_json(f.finish_text().as_ref())).collect();
        while let Some(item) = outbound.try_recv() {
            match item {
                Outbound::Frame(f) => frames.extend(frame_json(f.as_ref())),
                Outbound::Exceeded => return Err(format!("{method}: outbound budget exceeded")),
            }
        }
        if let Some(reply) = frames.into_iter().find(|v| v["id"] == serde_json::json!(id)) {
            return match reply.get("error") {
                Some(e) => Err(e["message"].as_str().unwrap_or("failed").to_owned()),
                None => Ok(reply["result"].clone()),
            };
        }
        if Instant::now() >= deadline {
            return Err(format!("{method} timed out"));
        }
        browser.host_mut().run_until_work(Some(deadline), || outbound.has_pending());
    }
}

fn drain_outbound(outbound: &mut OutboundRx) {
    while let Some(Outbound::Frame(_)) = outbound.try_recv() {}
}

fn setup_error(error: &str) -> String {
    if error.starts_with("step ") {
        format!("setup {error}")
    } else {
        format!("setup: {error}")
    }
}

fn frame_json(frame: &[u8]) -> Option<Value> {
    if frame.len() < 2 || frame[0] & 0x0f != 1 {
        return None;
    }
    let start = match frame[1] & 0x7f {
        126 => 4,
        127 => 10,
        _ => 2,
    };
    serde_json::from_slice(frame.get(start..)?).ok()
}

fn one_page(p: &PreparedProfile) -> PreparedProfile {
    PreparedProfile { pool: 1, refill_after_close: false, ..p.clone() }
}

fn page_is_quiet(work: &Option<pyro_browser::PageWork>, timeouts: usize, loaded_for: Duration) -> bool {
    work.as_ref().is_none_or(|w| w.quiet()) && timeouts == 0
        || work.as_ref().is_some_and(|w| w.tasks == 0 && w.requests == 0 && w.navigations == 0)
            && loaded_for >= QUIET_WAIT
        || loaded_for >= LOAD_WAIT
}

struct BootWatch {
    page_id: pyro_browser::PageId,
    was_loaded: bool,
    loaded_at: Option<Instant>,
    started: Instant,
}

fn browser_page_loaded(b: &pyro_browser::Browser, page: pyro_browser::PageId) -> bool {
    let Some(p) = b.page(page) else { return false };
    let arrived = p.main_frame.url != "about:blank" && p.main_frame.unreachable.is_none();
    p.main_frame.loaded && p.pending_loader().is_none() && arrived
}

fn boot_transitioned(b: &pyro_browser::Browser, w: &BootWatch, now: Instant) -> bool {
    let now_loaded = browser_page_loaded(b, w.page_id);
    if !w.was_loaded {
        return now_loaded || now.saturating_duration_since(w.started) >= LOAD_WAIT;
    }
    if !now_loaded {
        return true;
    }
    let work = b.page_work(w.page_id);
    let timeouts = b.page_timeouts_due(w.page_id, QUIET_WAIT);
    let loaded_for = w.loaded_at.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
    page_is_quiet(&work, timeouts, loaded_for)
}

fn wait_single_page_ready(
    browser: &mut Browser<EngineHost>,
    outbound: &mut OutboundRx,
    profile_id: usize,
    started: Instant,
    loaded_at: &mut Option<Instant>,
) -> bool {
    loop {
        browser.host_mut().flush();
        drain_outbound(outbound);
        let Some((_, page)) = browser.prepared_pages().into_iter().find(|(id, _)| *id == profile_id) else {
            return false;
        };
        let host = browser.host();
        let loaded = host.page_loaded(page);
        let work = host.page_work(page);
        let timeouts = host.page_timeouts_due(page, QUIET_WAIT);
        if !loaded {
            *loaded_at = None;
        } else if loaded_at.is_none() {
            *loaded_at = Some(Instant::now());
        }
        let loaded_for = loaded_at.map_or(Duration::ZERO, |t| t.elapsed());
        let quiet = page_is_quiet(&work, timeouts, loaded_for);
        let waited = started.elapsed();
        if (loaded && quiet) || (!loaded && waited >= LOAD_WAIT) {
            return loaded;
        }
        let deadline = if !loaded {
            started + LOAD_WAIT
        } else if work.as_ref().is_some_and(|w| w.tasks == 0 && w.requests == 0 && w.navigations == 0) {
            loaded_at.map_or(started + LOAD_WAIT, |t| t + QUIET_WAIT)
        } else {
            loaded_at.map_or(started + LOAD_WAIT, |t| t + LOAD_WAIT)
        };
        if let Some(page_id) = host.pages.get(&page).map(|s| s.id) {
            let watch = BootWatch {
                page_id,
                was_loaded: browser_page_loaded(&host.thread.browser, page_id),
                loaded_at: *loaded_at,
                started,
            };
            let host = browser.host_mut();
            host.thread
                .event_loop
                .run_until(&mut host.thread.browser, Some(deadline), false, |b| {
                    boot_transitioned(b, &watch, Instant::now())
                });
        } else {
            browser.host_mut().run_until_work(Some(deadline), || false);
        }
    }
}

fn wait_all_pages_ready(browser: &mut Browser<EngineHost>, outbound: &mut OutboundRx) {
    let count = browser.prepared_profiles().len();
    let started = vec![Instant::now(); count];
    let mut loaded_at = vec![None; count];
    loop {
        browser.host_mut().flush();
        drain_outbound(outbound);
        let mut all_ready = true;
        let mut earliest: Option<Instant> = None;
        let mut watches = Vec::new();
        for (id, page) in browser.prepared_pages() {
            let host = browser.host();
            let loaded = host.page_loaded(page);
            let work = host.page_work(page);
            let timeouts = host.page_timeouts_due(page, QUIET_WAIT);
            if !loaded {
                loaded_at[id] = None;
            } else if loaded_at[id].is_none() {
                loaded_at[id] = Some(Instant::now());
            }
            let loaded_for = loaded_at[id].map_or(Duration::ZERO, |t| t.elapsed());
            let quiet = page_is_quiet(&work, timeouts, loaded_for);
            let waited = started[id].elapsed();
            if (loaded && quiet) || (!loaded && waited >= LOAD_WAIT) {
                continue;
            }
            all_ready = false;
            let at = if !loaded {
                started[id] + LOAD_WAIT
            } else if work.as_ref().is_some_and(|w| w.tasks == 0 && w.requests == 0 && w.navigations == 0) {
                loaded_at[id].map_or(started[id] + LOAD_WAIT, |t| t + QUIET_WAIT)
            } else {
                loaded_at[id].map_or(started[id] + LOAD_WAIT, |t| t + LOAD_WAIT)
            };
            earliest = Some(earliest.map_or(at, |e| e.min(at)));
            if let Some(page_id) = host.pages.get(&page).map(|s| s.id) {
                watches.push(BootWatch {
                    page_id,
                    was_loaded: browser_page_loaded(&host.thread.browser, page_id),
                    loaded_at: loaded_at[id],
                    started: started[id],
                });
            }
        }
        if all_ready {
            return;
        }
        let host = browser.host_mut();
        host.thread
            .event_loop
            .run_until(&mut host.thread.browser, earliest, false, |b| {
                let now = Instant::now();
                watches.iter().any(|w| boot_transitioned(b, w, now))
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};

    struct EmulatedFactory(Arc<Template>);

    impl crate::server::SessionFactory for EmulatedFactory {
        fn start(&self, _peer: SocketAddr) -> std::io::Result<crate::server::SessionChannels> {
            Err(std::io::Error::other("start_owned only"))
        }

        fn owns_sockets(&self) -> bool {
            true
        }

        fn start_owned(
            &self,
            _peer: SocketAddr,
            path: &str,
            socket: TcpStream,
            buffered: Vec<u8>,
            _config: &ServerConfig,
        ) -> Option<std::io::Result<tokio::sync::oneshot::Receiver<()>>> {
            let profile = path
                .split_once('?')
                .and_then(|(_, query)| query.split('&').find_map(|kv| kv.strip_prefix("profile=")))
                .and_then(|v| v.parse().ok());
            Some(self.0.connect(socket, buffered, profile))
        }
    }

    struct EmulatedServer {
        port: u16,
        _template: Arc<Template>,
        shutdown: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl EmulatedServer {
        fn start(mut options: ServeOptions) -> Self {
            options.fork = true;
            // SAFETY: emulated Template::spawn has no invariants.
            let template = Arc::new(unsafe { Template::spawn(&options) }.unwrap());
            template.wait_ready().unwrap();
            let (port_tx, port_rx) = std::sync::mpsc::channel();
            let (shut_tx, shut_rx) = tokio::sync::oneshot::channel();
            let tpl = Arc::clone(&template);
            let cfg = options.server.clone();
            let thread = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().unwrap();
                rt.block_on(async move {
                    let server = crate::server::Server::bind(
                        SocketAddr::from(([127, 0, 0, 1], 0)),
                        cfg,
                        EmulatedFactory(tpl),
                    )
                    .await
                    .unwrap();
                    port_tx.send(server.local_addr().unwrap().port()).unwrap();
                    tokio::select! {
                        _ = server.run() => {}
                        _ = shut_rx => {}
                    }
                });
            });
            let port = port_rx.recv().unwrap();
            Self { port, _template: template, shutdown: Some(shut_tx), thread: Some(thread) }
        }
    }

    impl Drop for EmulatedServer {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown.take() {
                let _ = tx.send(());
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn connect_to(port: u16, path: &str) -> TcpStream {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut b = [0u8; 1];
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        s
    }

    fn call_message(s: &mut TcpStream, id: u64, method: &str, params: Value, session: Option<&str>) -> Value {
        let mut message = serde_json::json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = serde_json::json!(session);
        }
        let payload = message.to_string().into_bytes();
        let mask = [1u8, 2, 3, 4];
        let mut frame = vec![0x81];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        s.write_all(&frame).unwrap();
        loop {
            let mut h = [0u8; 2];
            s.read_exact(&mut h).unwrap();
            let len = match h[1] & 0x7f {
                126 => {
                    let mut b = [0u8; 2];
                    s.read_exact(&mut b).unwrap();
                    u16::from_be_bytes(b) as usize
                }
                127 => {
                    let mut b = [0u8; 8];
                    s.read_exact(&mut b).unwrap();
                    u64::from_be_bytes(b) as usize
                }
                n => n as usize,
            };
            let mut p = vec![0u8; len];
            s.read_exact(&mut p).unwrap();
            let Ok(m) = serde_json::from_slice::<Value>(&p) else { continue };
            if m["id"] == serde_json::json!(id) {
                return m;
            }
        }
    }

    fn call(s: &mut TcpStream, id: u64, method: &str, params: Value, session: Option<&str>) -> Value {
        let m = call_message(s, id, method, params, session);
        assert!(m.get("error").is_none(), "{method}: {m}");
        m["result"].clone()
    }

    fn eval_in_profile(port: u16, profile: usize, expression: &str) -> Value {
        let mut c = connect_to(port, &format!("/?profile={profile}"));
        let page = call(
            &mut c,
            1,
            "Pyro.acquirePreparedPage",
            serde_json::json!({ "profileId": profile, "attach": true }),
            None,
        );
        assert_eq!(page["ready"], serde_json::json!(true));
        let session = page["sessionId"].as_str().unwrap().to_owned();
        let r = call(
            &mut c,
            2,
            "Runtime.evaluate",
            serde_json::json!({ "expression": expression, "returnByValue": true }),
            Some(&session),
        );
        r["result"]["value"].clone()
    }

    fn settled_status(s: &mut TcpStream, id: &mut u64, profile: u64) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            *id += 1;
            let status = call(s, *id, "Pyro.preparedProfileStatus", serde_json::json!({ "profileId": profile }), None);
            if status["state"] != serde_json::json!("booting") {
                return status;
            }
            assert!(Instant::now() < deadline, "profile {profile} is still booting");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn emulated_prepare_setup_and_base_derivation() {
        let dir = std::env::temp_dir().join(format!("pyro-emulated-fork-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = "<!doctype html><title>app</title><div id=root>loading</div><script src=/app.js></script>";
        let app_js = "window.__boots = (window.__boots || 0) + 1; window.__store = { n: 0 }; \
                      document.getElementById('root').textContent = 'ready';";
        std::fs::write(dir.join("index.html"), app).unwrap();
        std::fs::write(dir.join("other.html"), app).unwrap();
        std::fs::write(dir.join("setup.html"), app).unwrap();
        std::fs::write(dir.join("app.js"), app_js).unwrap();

        let options = ServeOptions {
            static_roots: vec![("http://app.test".into(), dir.clone())],
            prepare: vec!["http://app.test/".into()],
            ..ServeOptions::default()
        };
        let server = EmulatedServer::start(options);
        let port = server.port;

        let mut main = connect_to(port, "/");
        let caps = call(&mut main, 1, "Pyro.capabilities", serde_json::json!({}), None);
        assert_eq!(caps["fork"], serde_json::json!(true));
        assert_eq!(caps["sharedProfiles"], serde_json::json!(true));

        let expr = "JSON.stringify([document.getElementById('root').textContent, window.__boots, ++window.__store.n, Math.random()])";
        let runs: Vec<Value> = (0..3)
            .map(|_| {
                let mut c = connect_to(port, "/");
                let page = call(
                    &mut c,
                    1,
                    "Pyro.acquirePreparedPage",
                    serde_json::json!({ "url": "http://app.test/", "attach": true }),
                    None,
                );
                assert_eq!(page["ready"], serde_json::json!(true));
                let session = page["sessionId"].as_str().unwrap().to_owned();
                let r = call(
                    &mut c,
                    2,
                    "Runtime.evaluate",
                    serde_json::json!({ "expression": expr, "returnByValue": true }),
                    Some(&session),
                );
                serde_json::from_str(r["result"]["value"].as_str().unwrap()).unwrap()
            })
            .collect();
        for r in &runs {
            assert_eq!(r[0], serde_json::json!("ready"));
            assert_eq!(r[1], serde_json::json!(1));
            assert_eq!(r[2], serde_json::json!(1));
        }
        assert_ne!(runs[0][3], runs[1][3]);
        assert_ne!(runs[1][3], runs[2][3]);

        // Dynamic profile deduplication and preparedPages on plain connections.
        let registered = call(
            &mut main,
            2,
            "Pyro.registerPreparedPage",
            serde_json::json!({ "url": "http://app.test/other.html", "initScripts": ["window.__seeded = 42"] }),
            None,
        );
        assert_eq!(registered["profileId"], serde_json::json!(1));
        let again = call(
            &mut main,
            3,
            "Pyro.registerPreparedPage",
            serde_json::json!({ "url": "http://app.test/other.html", "initScripts": ["window.__seeded = 42"] }),
            None,
        );
        assert_eq!(again["profileId"], serde_json::json!(1));
        assert_eq!(
            eval_in_profile(port, 1, "[window.__seeded, location.pathname].join()"),
            serde_json::json!("42,/other.html")
        );

        let mut plain = connect_to(port, "/");
        let pages = call(&mut plain, 1, "Pyro.preparedPages", serde_json::json!({}), None);
        let profiles: Vec<&Value> = pages["pages"].as_array().unwrap().iter().map(|p| &p["profileId"]).collect();
        assert_eq!(profiles, [&serde_json::json!(0)], "{pages}");
        drop(plain);

        // Setup steps + 2-level base derivation.
        let with_setup = call(
            &mut main,
            4,
            "Pyro.registerPreparedPage",
            serde_json::json!({ "url": "http://app.test/setup.html", "setup": [{ "eval": {
                "expression": "window.__store.n += 10; window.__setups = (window.__setups || 0) + 1; \
                               document.getElementById('root').textContent = 'set up'"
            } }] }),
            None,
        );
        assert_eq!(with_setup["profileId"], serde_json::json!(2));
        for _ in 0..2 {
            let state = eval_in_profile(
                port,
                2,
                "[document.getElementById('root').textContent, window.__setups, ++window.__store.n].join()",
            );
            assert_eq!(state, serde_json::json!("set up,1,11"));
        }

        let derived = call(
            &mut main,
            5,
            "Pyro.registerPreparedPage",
            serde_json::json!({ "url": "http://app.test/setup.html", "base": 2, "setup": [{ "eval": {
                "expression": "window.__store.n += 100; window.__derived = (window.__derived || 0) + 1"
            } }] }),
            None,
        );
        assert_eq!(derived["profileId"], serde_json::json!(3));
        let deeper = call(
            &mut main,
            6,
            "Pyro.registerPreparedPage",
            serde_json::json!({ "url": "http://app.test/setup.html", "base": 3, "setup": [{ "eval": {
                "expression": "window.__store.n += 1000"
            } }] }),
            None,
        );
        assert_eq!(deeper["profileId"], serde_json::json!(4));
        for (profile, expected) in [(3, "set up,1,1,111"), (3, "set up,1,1,111"), (4, "set up,1,1,1111")] {
            let state = eval_in_profile(
                port,
                profile,
                "[document.getElementById('root').textContent, window.__setups, window.__derived, ++window.__store.n].join()",
            );
            assert_eq!(state, serde_json::json!(expected), "profile {profile}");
        }
        assert_eq!(eval_in_profile(port, 2, "[window.__derived, window.__store.n].join()"), serde_json::json!(",10"));

        drop(main);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    type Seen = Arc<Mutex<Vec<(String, String)>>>;

    fn recording_site() -> (SocketAddr, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Seen::default();
        let record = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let record = record.clone();
                std::thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut chunk = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&request).into_owned();
                    let line = head.lines().next().unwrap_or_default().to_owned();
                    let agent = head
                        .lines()
                        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("user-agent")))
                        .map(|(_, v)| v.trim().to_owned())
                        .unwrap_or_default();
                    let path = line.split(' ').nth(1).unwrap_or("/").to_owned();
                    record.lock().unwrap().push((line, agent));
                    let (ty, body) = if path.ends_with("/page") {
                        ("text/html", "<!doctype html><p id=ready>ready</p>".to_owned())
                    } else {
                        ("text/plain", format!("ok {path}"))
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                });
            }
        });
        (address, seen)
    }

    #[test]
    fn emulated_setup_failures_leases_adoption_and_user_agent() {
        let (site, seen) = recording_site();
        let server = EmulatedServer::start(ServeOptions::default());
        let port = server.port;

        let mut main = connect_to(port, "/");
        let mut id = 0;
        let mut next = || {
            id += 1;
            id
        };

        let failing = serde_json::json!({ "name": "app", "url": format!("http://{site}/app/page"), "setup": [
            { "eval": { "expression": "document.getElementById('ready').textContent" } },
            { "act": { "locator": { "css": "#missing" }, "action": "click", "timeout": 300 } },
        ] });
        let registered = call(&mut main, next(), "Pyro.registerPreparedPage", failing.clone(), None);
        assert_eq!(registered["state"], serde_json::json!("booting"), "{registered}");
        let app = registered["profileId"].as_u64().unwrap();
        let mut status_id = 1000;
        let status = settled_status(&mut main, &mut status_id, app);
        assert_eq!(status["state"], serde_json::json!("failed"), "{status}");
        let error = status["error"].as_str().unwrap().to_owned();
        assert!(error.starts_with(r##"setup step 1 (Click {"css":"#missing"}): timed out after 300 ms: "##), "{error}");

        let mut forked = connect_to(port, &format!("/?profile={app}"));
        let refused = call_message(
            &mut forked,
            1,
            "Pyro.acquirePreparedPage",
            serde_json::json!({ "profileId": app, "attach": true }),
            None,
        );
        assert_eq!(refused["error"]["code"], serde_json::json!(-32000), "{refused}");
        assert_eq!(refused["error"]["message"], serde_json::json!(format!("profile {app}: {error}")), "{refused}");
        assert_eq!(refused["error"]["data"]["setupError"], serde_json::json!(error), "{refused}");
        drop(forked);

        let mut other = connect_to(port, "/");
        let adopted = call_message(&mut other, 1, "Pyro.adoptPreparedPage", serde_json::json!({ "name": "app" }), None);
        assert_eq!(adopted["error"]["message"], serde_json::json!(format!("profile app: {error}")), "{adopted}");

        let derived = call(
            &mut main,
            next(),
            "Pyro.registerPreparedPage",
            serde_json::json!({ "name": "derived", "url": format!("http://{site}/app/page"), "base": app,
                    "setup": [{ "eval": { "expression": "1" } }] }),
            None,
        );
        assert_eq!(derived["state"], serde_json::json!("failed"), "{derived}");
        assert_eq!(derived["error"], serde_json::json!(format!("base profile app failed: {error}")), "{derived}");
        let listed = call(&mut main, next(), "Pyro.preparedProfiles", serde_json::json!({}), None);
        let summary: Vec<String> = listed["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| format!("{}:{}:{}", p["name"].as_str().unwrap(), p["holders"], p["state"].as_str().unwrap()))
            .collect();
        assert_eq!(summary, ["app:1:failed", "derived:1:failed"], "{listed}");

        let again = call(&mut other, 2, "Pyro.registerPreparedPage", failing, None);
        assert_ne!(again["profileId"], serde_json::json!(app), "{again}");
        assert_eq!(again["state"], serde_json::json!("booting"), "{again}");

        // User-Agent + lease auto-release on connection close.
        let agent = "ForkAgent/2.0 (identity)";
        let identity = serde_json::json!({ "name": "ua", "url": format!("http://{site}/ua/page"), "userAgent": agent,
                               "setup": [{ "eval": { "expression": "fetch('/ua/setup').then((r) => r.text())" } }] });
        let registered = call(&mut main, next(), "Pyro.registerPreparedPage", identity.clone(), None);
        let ua = registered["profileId"].as_u64().unwrap();
        assert_eq!(settled_status(&mut main, &mut status_id, ua)["state"], serde_json::json!("ready"));

        let mut forked = connect_to(port, &format!("/?profile={ua}"));
        let page = call(
            &mut forked,
            1,
            "Pyro.acquirePreparedPage",
            serde_json::json!({ "profileId": ua, "attach": true }),
            None,
        );
        let session = page["sessionId"].as_str().unwrap().to_owned();
        let run = call(
            &mut forked,
            2,
            "Pyro.run",
            serde_json::json!({ "steps": [
                { "eval": { "expression": "navigator.userAgent", "as": "agent" } },
                { "eval": { "expression": "fetch('/ua/fork').then((r) => r.text())", "as": "fetched" } },
            ] }),
            Some(&session),
        );
        assert_eq!(run["reads"], serde_json::json!({ "agent": agent, "fetched": "ok /ua/fork" }), "{run}");
        drop(forked);
        let ua_requests: Vec<(String, String)> =
            seen.lock().unwrap().iter().filter(|(line, _)| line.contains(" /ua/")).cloned().collect();
        let expected: Vec<(String, String)> = ["/ua/page", "/ua/setup", "/ua/fork"]
            .iter()
            .map(|path| (format!("GET {path} HTTP/1.1"), agent.to_owned()))
            .collect();
        assert_eq!(ua_requests, expected);

        let mut changed = identity;
        changed["userAgent"] = serde_json::json!("Other/1.0");
        let refused = call_message(&mut other, 3, "Pyro.registerPreparedPage", changed, None);
        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("different definition"), "{refused}");

        // Dropping `main` & `other` automatically releases leases and retires profiles.
        let mut watcher = connect_to(port, "/");
        drop(main);
        drop(other);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let listed = call(&mut watcher, 1, "Pyro.preparedProfiles", serde_json::json!({}), None);
            if listed["profiles"].as_array().unwrap().is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "profiles not retired after holders dropped: {listed}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[derive(Default)]
    struct Gates {
        state: Mutex<(Vec<String>, HashSet<String>)>,
        changed: Condvar,
    }

    impl Gates {
        fn open(&self, name: &str) {
            self.state.lock().unwrap().1.insert(name.to_owned());
            self.changed.notify_all();
        }

        fn wait_seen(&self, paths: &[&str], why: &str) {
            let all = |seen: &[String]| paths.iter().all(|p| seen.iter().any(|s| s == p));
            let (state, timeout) = self
                .changed
                .wait_timeout_while(self.state.lock().unwrap(), Duration::from_secs(15), |(seen, _)| !all(seen))
                .unwrap();
            assert!(!timeout.timed_out(), "{why}: requested {:?}, not all of {paths:?}", state.0);
        }
    }

    fn gated_site() -> (SocketAddr, Arc<Gates>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let gates = Arc::new(Gates::default());
        let site = gates.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let gates = site.clone();
                std::thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut chunk = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&request).into_owned();
                    let path = head.lines().next().and_then(|l| l.split(' ').nth(1)).unwrap_or("/").to_owned();
                    let name = path.trim_start_matches('/').split('/').next().unwrap_or_default().to_owned();
                    gates.state.lock().unwrap().0.push(path.clone());
                    gates.changed.notify_all();
                    let (ty, body) = if path.ends_with("/page") {
                        let page = "<!doctype html><p id=state>booting</p><script>\
                                    const gate = new XMLHttpRequest(); gate.open('GET', 'gate', false); gate.send();\
                                    document.getElementById('state').textContent = gate.responseText;</script>";
                        ("text/html", page.to_owned())
                    } else {
                        let closed = gates
                            .changed
                            .wait_timeout_while(gates.state.lock().unwrap(), Duration::from_secs(50), |(_, open)| {
                                !open.contains(&name)
                            })
                            .unwrap()
                            .1
                            .timed_out();
                        ("text/plain", if closed { format!("closed {name}") } else { format!("open {name}") })
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                });
            }
        });
        (address, gates)
    }

    #[test]
    fn emulated_profiles_boot_side_by_side() {
        let (site, gates) = gated_site();
        let server = EmulatedServer::start(ServeOptions::default());
        let port = server.port;

        let mut main = connect_to(port, "/");
        let mut id = 0;
        let mut register = |main: &mut TcpStream, name: &str| {
            id += 1;
            let profile = serde_json::json!({ "url": format!("http://{site}/{name}/page") });
            let registered = call(main, id, "Pyro.registerPreparedPage", profile, None);
            registered["profileId"].as_u64().unwrap()
        };
        let mut status_id = 1000;
        let mut state = |main: &mut TcpStream, profile: u64| {
            status_id += 1;
            call(main, status_id, "Pyro.preparedProfileStatus", serde_json::json!({ "profileId": profile }), None)["state"]
                .clone()
        };
        let shown = |profile: u64| eval_in_profile(port, profile as usize, "document.getElementById('state').textContent");

        gates.open("ready");
        let ready = register(&mut main, "ready");
        assert_eq!(settled_status(&mut main, &mut 2000, ready)["state"], serde_json::json!("ready"));

        let first = register(&mut main, "first");
        let second = register(&mut main, "second");
        gates.wait_seen(&["/first/gate", "/second/gate"], "the two profiles did not boot side by side");

        assert_eq!(shown(ready), serde_json::json!("open ready"));
        gates.open("late");
        let late = register(&mut main, "late");
        assert_eq!(settled_status(&mut main, &mut 3000, late)["state"], serde_json::json!("ready"));
        assert_eq!(shown(late), serde_json::json!("open late"));
        assert_eq!(
            (state(&mut main, first), state(&mut main, second)),
            (serde_json::json!("booting"), serde_json::json!("booting"))
        );

        gates.open("second");
        assert_eq!(settled_status(&mut main, &mut 4000, second)["state"], serde_json::json!("ready"));
        assert_eq!(shown(second), serde_json::json!("open second"));
        assert_eq!(state(&mut main, first), serde_json::json!("booting"));
        gates.open("first");
        assert_eq!(settled_status(&mut main, &mut 5000, first)["state"], serde_json::json!("ready"));
        assert_eq!(shown(first), serde_json::json!("open first"));
    }
}
