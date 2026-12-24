//! The frontend-agnostic application state machine.
//!
//! This is the old Slint glue with every window, tray, event-loop and clipboard
//! concern removed. The backend owns the state, the behaviour and the strings;
//! a frontend renders [`crate::Snapshot`] and sends [`crate::Command`] values
//! back. Long operations (the authentication session, connectivity probes, the
//! elevated `netsh` call, the startup page probe) run on their own threads and
//! report progress by publishing snapshots.
//!
//! Locking rules, because they are easy to get wrong:
//!
//! * [`Inner::state`] is the single source of truth. Every method locks it only
//!   for the few assignments it needs and never calls a sink while holding it —
//!   a sink may call [`Service::snapshot`], which locks the same mutex.
//! * [`Inner::sinks`] is a separate mutex; sink callbacks always run after both
//!   locks have been released, on the thread that caused the change.

mod account;
mod imports;
mod network;
use drcom_core::network_recovery::{self, TargetIdentity};
pub use network::NetworkConfirmation;
mod report;

use crate::api::{ImportPreview, RecoveryMode, UpdateView};
use drcom_core::session::SessionControl;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use drcom_core::adapter;
use drcom_core::config::{self, ClientConfig};
use drcom_core::connectivity::{self, Family, ProbeReport, ProbeState};
use drcom_core::event_log;
use drcom_core::ipv6_control;
use drcom_core::page_status::{self, CampusPage};
use drcom_core::preferences::{self, MetadataUpdate, Preferences};
use drcom_core::self_service::{self, BalanceRecord, BalanceReminder};
use drcom_core::session::{LoginSession, SessionConfig, SessionError, SessionEvent, SessionPhase};
use drcom_core::static_ipv4;

use crate::api::{
    API_VERSION, AdapterView, Command, CommandOutcome, ConnectionPhase, ConnectionView,
    FailureView, FormSeed, NetworkEditorView, Notification, PAY_URL, ProbeKind, ProbeView,
    ServiceOptions, SettingsView, Snapshot, post_login_url,
};
use crate::diagnosis;
use crate::text::{
    self, ReconnectBackoff, adapter_view, arrears_alert_message, describe_failure, failure_source,
    failure_stage_and_code, format_duration, host_name, initial_failure, initial_network_editor,
    initial_probe, is_arrears_error, page_probe_status, retry_attempt_admitted, retryable_error,
    saved_password_for_form, unavailable_adapter_view, validate_preferences,
};

/// How long the window stays visible after a successful login before it tucks
/// itself into the tray. The C# client waits the same three seconds, so the user
/// sees the success state instead of watching the window vanish on the same frame
/// the reply arrived.
const HIDE_AFTER_LOGIN: Duration = Duration::from_secs(3);

/// A session that stayed up this long counts as working, so the following
/// automatic reconnect starts from the first, short delay again.
const STABLE_SESSION: Duration = Duration::from_secs(60);

/// The backend's mutable state. Mirrors exactly what the old `Shared` struct in
/// the GUI glue held, minus the window/tray handoff fields (which are now
/// notifications) and plus the views the window used to own as Slint properties.
struct Shared {
    control: Option<SessionControl>,
    editing: String,
    failed_account: Option<String>,
    epoch: u64,
    import_seq: u64,
    import: Option<imports::Task>,
    recovery_pending: bool,
    update: UpdateView,
    last_check: Option<Instant>,
    next_auto_check: Option<Instant>,
    last_probe: Option<Instant>,
    probe_generation: u64,
    network_change: Option<Instant>,
    last_gui_tick: Option<std::time::SystemTime>,
    /// Reserved under the state lock before preflight, through session teardown.
    stop: Option<Arc<AtomicBool>>,
    reconnect_allowed: Arc<AtomicBool>,
    connected_since: Option<Instant>,
    pending_auto: Option<(Preferences, Instant)>,
    page_probe_pending: bool,
    /// When the window should tuck itself away after a successful login. The C#
    /// client waits three seconds so the user actually sees the success state
    /// before the window disappears; hiding on the same frame as the reply reads
    /// as a crash.
    hide_at: Option<Instant>,
    /// Mirror of the "关闭到托盘" option for the session thread, which cannot read
    /// a checkbox.
    minimize_to_tray: bool,
    /// Mirror of the "登录后打开网页" option, applied live when login succeeds.
    open_portal_on_login: bool,
    /// Persisted "禁用 IPv6" toggle state (default OFF).
    disable_ipv6: bool,
    /// True while an elevated IPv6 toggle command is running in the background.
    ipv6_busy: bool,
    /// Imported campus self-service balance record.
    balance: Option<BalanceRecord>,
    /// Imported campus self-service registered MAC address.
    registered_mac: Option<String>,
    /// Last calendar `(year, month)` checked for balance rollover.
    last_checked_ym: (u16, u8),
    /// Prevents duplicate `Notification::ArrearsAlert` modals when a login
    /// attempt already triggered a local balance arrears warning and the server
    /// subsequently rejects the same click.
    arrears_alerted_this_login: bool,
    /// Trimmed account name for the active session, used to build the
    /// post-login notice URL without exposing credentials in snapshots.
    active_username: String,
    /// Ensures `Notification::OpenUrl` fires at most once per login success.
    portal_opened_for_session: bool,
    quitting: bool,
    /// Set once [`Notification::ExitReady`] has been sent, so the session and the
    /// network-editor threads cannot emit it twice.
    exit_ready_sent: bool,
    edit_adapter: Option<adapter::AdapterInfo>,
    // Imported or unsaved form values must not become the system DNS baseline.
    original_dns: String,
    config_status: Option<String>,
    autostart: Option<bool>,
    remembered: Option<Preferences>,
    credentials_unavailable: bool,
    connection_state: String,
    status_detail: String,
    online_duration: String,
    campus_page_status: String,
    tooltip: String,
    failure: FailureView,
    adapter_view: AdapterView,
    probe: ProbeView,
    editor: NetworkEditorView,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            failed_account: None,
            epoch: 0,
            control: None,
            editing: String::new(),
            import_seq: 0,
            import: None,
            recovery_pending: false,
            update: UpdateView::default(),
            last_check: None,
            next_auto_check: None,
            last_probe: None,
            probe_generation: 0,
            network_change: None,
            last_gui_tick: None,
            stop: None,
            reconnect_allowed: Arc::new(AtomicBool::new(false)),
            connected_since: None,
            pending_auto: None,
            page_probe_pending: false,
            hide_at: None,
            // Same default as the C# client's `MinimizeToTray`.
            minimize_to_tray: true,
            open_portal_on_login: false,
            disable_ipv6: false,
            ipv6_busy: false,
            balance: None,
            registered_mac: None,
            last_checked_ym: (0, 0),
            arrears_alerted_this_login: false,
            active_username: String::new(),
            portal_opened_for_session: false,
            quitting: false,
            exit_ready_sent: false,
            edit_adapter: None,
            original_dns: String::new(),
            config_status: None,
            autostart: None,
            remembered: None,
            credentials_unavailable: false,
            connection_state: "未连接".to_string(),
            status_detail: String::new(),
            online_duration: "--".to_string(),
            campus_page_status: String::new(),
            tooltip: String::new(),
            failure: initial_failure(),
            adapter_view: unavailable_adapter_view(),
            probe: initial_probe(),
            editor: initial_network_editor(),
        }
    }
}

impl Shared {
    fn cancel_auto_login(&mut self) {
        if self.pending_auto.take().is_some() && self.connection_state == "等待网络" {
            self.connection_state = "未连接".into();
            self.status_detail = "已取消自动登录".into();
        }
    }

    fn select_editor_adapter(&mut self, found: adapter::AdapterInfo) {
        self.original_dns = found
            .details
            .dns
            .iter()
            .find(|ip| ip.is_ipv4())
            .map(ToString::to_string)
            .unwrap_or_default();
        self.editor = NetworkEditorView {
            visible: true,
            adapter_name: found.friendly_name.clone(),
            ip: found.ipv4.to_string(),
            mask: found
                .details
                .subnet_mask
                .map(|ip| ip.to_string())
                .unwrap_or_default(),
            gateway: found
                .details
                .gateways
                .iter()
                .find(|ip| ip.is_ipv4())
                .map(ToString::to_string)
                .unwrap_or_default(),
            dns: self.original_dns.clone(),
            message: "应用时会请求管理员权限，并可能短暂中断此网卡的连接。".into(),
            busy: false,
        };
        self.cancel_auto_login();
        self.edit_adapter = Some(found);
    }

    fn invalidate_probe(&mut self) {
        self.probe_generation = self.probe_generation.wrapping_add(1);
        self.last_probe = None;
        self.probe = initial_probe();
    }

    fn finish_probe(
        &mut self,
        generation: u64,
        campus: Option<ProbeReport>,
        ipv4: Option<ProbeReport>,
        ipv6: Option<ProbeReport>,
    ) {
        if self.probe_generation != generation || self.quitting {
            return;
        }
        // The IPC view has one timestamp. Every displayed group and its
        // explanation must belong to this run, even for partial probes.
        let mut next = initial_probe();
        next.detail = summarize_probe_detail(campus.as_ref(), ipv4.as_ref(), ipv6.as_ref());
        if let Some(report) = campus {
            next.campus_state = report.state as u8;
            next.campus = report.summary;
        }
        if let Some(report) = ipv4 {
            next.ipv4_state = report.state as u8;
            next.ipv4 = report.summary;
        }
        if let Some(report) = ipv6 {
            next.ipv6_state = report.state as u8;
            next.ipv6 = report.summary;
        }
        next.checked_at = Some(event_log::timestamp());
        self.probe = next;
        self.last_probe = Some(Instant::now());
    }

    fn network_busy(&self) -> bool {
        self.editor.busy || self.ipv6_busy
    }

    fn can_start(&self) -> bool {
        !self.quitting && self.stop.is_none() && !self.network_busy() && self.import.is_none()
    }

    fn reserve_login(&mut self) -> Option<Arc<AtomicBool>> {
        if !self.can_start() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.control = Some(SessionControl::from_stop(stop.clone()));
        self.stop = Some(Arc::clone(&stop));
        Some(stop)
    }

    fn reserve_auto_login(&mut self) -> Option<(Preferences, Arc<AtomicBool>)> {
        if self.page_probe_pending
            || self
                .pending_auto
                .as_ref()
                .is_none_or(|(_, until)| Instant::now() >= *until)
        {
            return None;
        }
        let stop = self.reserve_login()?;
        self.pending_auto.take().map(|(prefs, _)| (prefs, stop))
    }
}

/// What the one-shot startup page probe found out about the program's own state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageProbeOutcome {
    app_session_active: bool,
    canceled_auto_login: bool,
}

fn reconcile_page_probe_state(shared: &mut Shared, page: CampusPage) -> PageProbeOutcome {
    shared.page_probe_pending = false;
    let app_session_active = shared.stop.is_some() || shared.connected_since.is_some();
    let canceled_auto_login = !app_session_active
        && page == CampusPage::CurrentSession
        && shared.pending_auto.take().is_some();
    PageProbeOutcome {
        app_session_active,
        canceled_auto_login,
    }
}

/// Callback invoked with every notification. There may be more than one (for
/// example a daemon broadcasting to several IPC clients).
pub type Sink = Arc<dyn Fn(Notification) + Send + Sync>;

/// Immediate result for an in-process frontend. This is never serialized or
/// replayed on state pushes, and contains no credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandFeedback {
    /// Other commands report their state through the usual snapshots.
    None,
    SettingsSaved,
    PasswordCleared,
    /// Fields explicitly supplied by this import, even if identical to their
    /// previous values. Only these may replace an unsaved editor draft.
    SelfServiceImported {
        ip: bool,
        mask: bool,
        gateway: bool,
        dns: bool,
        save_error: Option<String>,
    },
    /// A command failed or completed only partially. The message belongs to
    /// this operation, even if a background task changes the current status.
    Error(String),
}

struct Inner {
    options: ServiceOptions,
    /// Settings read from `drcom.ini` at startup. Kept immutable; preferences are
    /// what saving changes.
    settings: ClientConfig,
    /// Configuration load/parse complaint captured at startup, surfaced on
    /// login pre-flight diagnosis.
    startup_config_error: Option<String>,
    state: Mutex<Shared>,
    writes: Mutex<()>,
    watcher: Mutex<Option<drcom_core::network_events::NetworkWatcher>>,
    sinks: Mutex<Vec<Sink>>,
}

/// Handle to the application backend.
///
/// Cloning is cheap and shares the same state; every method is safe to call from
/// any thread. The frontend owns the tick: call [`Service::tick`] about once per
/// second.
#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

impl Service {
    /// Builds the backend. `options` selects whether startup side effects
    /// (portal probe, saved auto-login) may run; production frontends use
    /// [`ServiceOptions::default`].
    pub fn new(options: ServiceOptions) -> Self {
        let (settings, discovered_config, startup_complaint) = match &options.settings {
            Some(settings) => (settings.clone(), None, None),
            None => match text::load_settings_with_path() {
                (path, Ok(settings)) => (settings, path, None),
                (path, Err(message)) => (ClientConfig::default(), path, Some(message)),
            },
        };
        let service = Self {
            inner: Arc::new(Inner {
                options,
                settings,
                startup_config_error: startup_complaint.clone(),
                state: Mutex::new(Shared::default()),
                writes: Mutex::new(()),
                watcher: Mutex::new(None),
                sinks: Mutex::new(Vec::new()),
            }),
        };
        service.initialize(discovered_config, startup_complaint);
        if !service.inner.options.isolated {
            let weak = Arc::downgrade(&service.inner);
            let watch = drcom_core::network_events::watch(move || {
                if let Some(inner) = weak.upgrade() {
                    Service { inner }.network_changed();
                }
            })
            .ok();
            *service
                .inner
                .watcher
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = watch;
        }
        service
    }

    /// Build version string of the backend crate.
    pub fn app_version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    /// Registers a callback that receives every subsequent notification. The
    /// callback runs on the thread that caused the change and must not block.
    ///
    /// The new sink first receives the current state, so a frontend that
    /// subscribes late is never left without a snapshot.
    pub fn subscribe(&self, sink: Sink) {
        sink(Notification::State {
            snapshot: self.snapshot(),
        });
        self.sinks().push(sink);
    }

    /// The current complete view for the frontend.
    pub fn snapshot(&self) -> Snapshot {
        build_snapshot(&self.state(), &self.inner.settings)
    }

    /// Account used by this session, independent of the remembered login form.
    /// In-process only, so an unsaved account never enters an IPC snapshot.
    pub fn active_username(&self) -> String {
        self.state().active_username.clone()
    }

    /// Explicit portal opens use only the live session, independently of the
    /// automatic login preference or any edits to the remembered account.
    pub fn active_portal_url(&self) -> Option<String> {
        let shared = self.state();
        (shared.connected_since.is_some()
            && !shared.quitting
            && !shared
                .stop
                .as_ref()
                .is_some_and(|stop| stop.load(Ordering::Relaxed))
            && !shared.active_username.trim().is_empty())
        .then(|| post_login_url(&shared.active_username))
    }

    /// Initial login-form values for in-process frontends (includes the saved
    /// password, so it is not part of [`Snapshot`] and never crosses IPC).
    ///
    /// Merged exactly like the old `seed_window`: the `drcom.ini` account and
    /// password seed the form, then the encrypted preferences file overrides what
    /// the user remembered there.
    pub fn form_seed(&self) -> FormSeed {
        let shared = self.state();
        let defaults = Preferences::default();
        let prefs = shared.remembered.as_ref().unwrap_or(&defaults);
        let mut seed = FormSeed {
            username: if self.inner.settings.account.is_empty() {
                String::new()
            } else {
                self.inner.settings.account.clone()
            },
            password: (!self.inner.settings.account.is_empty())
                .then(|| self.inner.settings.password.clone()),
            auto_login: prefs.auto_login,
            auto_reconnect: prefs.auto_reconnect,
            minimize_to_tray: shared.minimize_to_tray,
            open_portal_on_login: shared.open_portal_on_login,
            disable_ipv6: shared.disable_ipv6,
            start_with_windows: shared.autostart,
            config_status: shared.config_status.clone(),
        };
        if !prefs.username.is_empty() {
            if prefs.username.trim() != seed.username.trim() {
                seed.password = None;
            }
            seed.username = prefs.username.trim().into();
        }
        if let Some(password) = saved_password_for_form(prefs) {
            seed.password = Some(password);
        }
        if seed.username.trim() != shared.editing {
            seed.username.clone_from(&shared.editing);
            seed.password = None;
            seed.auto_login = false;
        }
        if shared.credentials_unavailable {
            seed.password = None;
            seed.auto_login = false;
        }
        seed
    }

    pub fn is_isolated(&self) -> bool {
        self.inner.options.isolated
    }

    /// Called only by the optional desktop updater. Daemons have no updater.
    pub fn set_update_view(&self, update: UpdateView) {
        self.with_state(|s| s.update = update);
        self.publish();
    }

    /// Executes one command. Never blocks longer than an adapter enumeration or a
    /// file write; long work is moved to background threads and reported through
    /// notifications.
    pub fn execute(&self, command: Command) -> CommandOutcome {
        self.execute_with_feedback(command).0
    }

    /// Runs the command once and returns its usual outcome plus a typed result
    /// for saving, clearing credentials or importing account information.
    pub fn execute_with_feedback(&self, command: Command) -> (CommandOutcome, CommandFeedback) {
        let completed = |(snapshot, feedback)| (CommandOutcome::Snapshot(snapshot), feedback);
        let outcome = match command {
            Command::Login {
                username,
                password,
                auto_reconnect,
            } => CommandOutcome::Snapshot(self.login(username, password, auto_reconnect)),
            Command::Logout => CommandOutcome::Snapshot(self.logout()),
            Command::RefreshAdapter => {
                self.refresh_adapter(None);
                CommandOutcome::Snapshot(self.publish_snapshot())
            }
            Command::Probe { kind } => CommandOutcome::Snapshot(self.probe(kind)),
            Command::OpenNetworkEditor => CommandOutcome::Snapshot(self.open_network_editor()),
            Command::CloseNetworkEditor => {
                self.with_state(|shared| {
                    if !shared.editor.busy {
                        shared.editor = initial_network_editor();
                        shared.edit_adapter = None;
                        shared.original_dns.clear();
                    }
                });
                CommandOutcome::Snapshot(self.publish_snapshot())
            }
            Command::ApplyNetwork {
                ip,
                mask,
                gateway,
                dns,
            } => CommandOutcome::Snapshot(self.apply_network(&ip, &mask, &gateway, &dns, None)),
            Command::SaveAccount { username, password } => {
                return completed(self.save_account(username, password));
            }
            Command::SavePreferences {
                auto_login,
                auto_reconnect,
                autostart,
                minimize_to_tray,
                open_portal_on_login,
                disable_ipv6: _,
            } => {
                return completed(self.save_preferences(
                    auto_login,
                    auto_reconnect,
                    autostart,
                    minimize_to_tray,
                    open_portal_on_login,
                ));
            }
            Command::SwitchAccount { username } => {
                CommandOutcome::Snapshot(self.switch_account(username))
            }
            Command::PreviewSelfService { raw_text, source } => {
                let id = match self.begin_import(&source) {
                    Ok(id) => id,
                    Err(e) => return completed(self.feedback_error(e)),
                };
                return self.preview_import(id, raw_text);
            }
            Command::ConfirmSelfServiceImport {
                task_id,
                bind_to_username,
                update_balance,
                update_registered_mac,
                fill_network,
            } => {
                return completed(self.confirm_import(
                    task_id,
                    bind_to_username,
                    update_balance,
                    update_registered_mac,
                    fill_network,
                    fill_network,
                ));
            }
            Command::CancelSelfServiceImport { task_id } => {
                CommandOutcome::Snapshot(self.cancel_import(task_id))
            }
            Command::RestoreNetwork { mode } => {
                CommandOutcome::Snapshot(self.restore_network(mode, None))
            }
            Command::SaveAppearance {
                theme,
                appearance,
                hide_after_login,
                adapter_id,
            } => {
                if let Err(error) =
                    self.save_appearance(&theme, hide_after_login, adapter_id, appearance)
                {
                    return completed(self.feedback_error(error));
                }
                return (
                    CommandOutcome::Snapshot(self.snapshot()),
                    CommandFeedback::SettingsSaved,
                );
            }
            Command::SetPortalConsent { agreed } => {
                if let Err(error) = self.set_portal_consent(agreed) {
                    return completed(self.feedback_error(error));
                }
                return (
                    CommandOutcome::Snapshot(self.snapshot()),
                    CommandFeedback::SettingsSaved,
                );
            }
            Command::SaveSettings {
                username,
                password,
                auto_login,
                auto_reconnect,
                autostart,
                minimize_to_tray,
                open_portal_on_login,
                disable_ipv6,
            } => {
                return completed(self.save_settings(
                    username,
                    password,
                    auto_login,
                    auto_reconnect,
                    autostart,
                    minimize_to_tray,
                    open_portal_on_login,
                    disable_ipv6,
                ));
            }
            Command::ClearSavedPassword {
                username,
                auto_reconnect,
                minimize_to_tray,
                open_portal_on_login,
                disable_ipv6,
            } => {
                return completed(self.clear_saved_password(
                    username,
                    auto_reconnect,
                    minimize_to_tray,
                    open_portal_on_login,
                    disable_ipv6,
                ));
            }
            Command::SetMinimizeToTray { enabled } => {
                CommandOutcome::Snapshot(self.set_minimize_to_tray(enabled))
            }
            Command::SetOpenPortalOnLogin { enabled } => {
                CommandOutcome::Snapshot(self.set_open_portal_on_login(enabled))
            }
            Command::SetDisableIpv6 { enabled } => {
                CommandOutcome::Snapshot(self.set_disable_ipv6(enabled, None))
            }
            Command::ImportSelfService {
                raw_text,
                open_editor,
            } => return completed(self.import_self_service(raw_text, open_editor)),
            Command::DiagnosticsText => CommandOutcome::Text(self.diagnostics_text(false)),
            Command::Shutdown => CommandOutcome::Snapshot(self.shutdown()),
        };
        (outcome, CommandFeedback::None)
    }

    /// Periodic housekeeping: online duration, auto-hide-after-login, pending
    /// auto-login deadlines. Frontends call this about once per second.
    pub fn tick(&self) {
        self.housekeeping(true);
    }

    /// Desktop duration-only updates are suppressed while the window is released.
    pub fn tick_gui(&self, window_visible: bool) {
        let now = std::time::SystemTime::now();
        let resumed = self.with_state(|s| {
            s.last_gui_tick.replace(now).is_some_and(|then| {
                now.duration_since(then)
                    .is_ok_and(|d| d > Duration::from_secs(35))
            })
        });
        if resumed {
            self.network_changed();
        }
        self.housekeeping(window_visible);
    }

    fn housekeeping(&self, duration_updates: bool) {
        self.process_network_events();
        let mut hide_note = None;
        let mut check_auto_adapter = false;
        let mut need_waiting_status = false;
        let mut publish = false;
        let mut balance_alert = None;
        let mut balance_to_save = None;

        {
            let mut shared = self.state();
            if shared.quitting {
                return;
            }
            let now = Instant::now();
            if shared
                .last_check
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(60))
            {
                shared.last_check = Some(now);
                let cur_ym = event_log::local_year_month();
                if cur_ym != shared.last_checked_ym {
                    shared.last_checked_ym = cur_ym;
                    if shared.balance.is_some() {
                        publish = true;
                    }
                }
                if let Some(ref mut record) = shared.balance {
                    let (est, reminder) =
                        self_service::evaluate_reminder(record, cur_ym.0, cur_ym.1, false);
                    if reminder == BalanceReminder::ZeroOnce {
                        record.zero_reminded = true;
                        let updated = record.clone();
                        let prefs = shared.remembered.get_or_insert_with(Preferences::default);
                        prefs.balance = Some(updated.clone());
                        balance_to_save = Some(updated);
                        balance_alert = text::balance_reminder_message(reminder, est)
                            .map(|message| (message, PAY_URL.to_string()));
                        publish = true;
                    }
                }
            }
            // The hide-after-login delay runs off this one-second timer rather than
            // a second timer of its own.
            if let Some(due) = shared.hide_at
                && Instant::now() >= due
            {
                shared.hide_at = None;
                shared.tooltip = "登录成功，已在后台运行".to_string();
                hide_note = Some(shared.tooltip.clone());
                publish = true;
            }
            if duration_updates && let Some(start) = shared.connected_since {
                // The old window read `connection.duration` every tick; the backend
                // formats it so every frontend shows the same text.
                shared.online_duration = format_duration(start.elapsed());
                publish = true;
            }
            if hide_note.is_none()
                && let Some((_, deadline)) = &shared.pending_auto
            {
                if Instant::now() >= *deadline {
                    shared.pending_auto = None;
                    set_failure_text_in_state(&mut shared, "自动登录等待可用网络超时");
                    shared.connection_state = "未连接".to_string();
                    shared.status_detail = "自动登录等待网卡超时，请连接网络后手动连接".to_string();
                    publish = true;
                } else if !shared.page_probe_pending
                    && shared.can_start()
                    && shared.next_auto_check.is_none_or(|t| now >= t)
                {
                    shared.next_auto_check = Some(now + Duration::from_secs(10));
                    check_auto_adapter = true;
                    need_waiting_status = shared.connection_state != "等待网络";
                }
            }
        }

        if let Some(balance) = balance_to_save {
            self.persist_reminder(balance);
        }

        if let Some(note) = hide_note {
            if publish {
                // Keep the final duration in the snapshot that announces the hide.
                self.publish();
            }
            self.emit(Notification::HideToTray { note });
            if let Some((message, pay_url)) = balance_alert {
                self.emit(Notification::ArrearsAlert { message, pay_url });
            }
            return;
        }

        if check_auto_adapter {
            if self.selected_adapter().is_some() {
                if let Some((prefs, stop)) = self.with_state(Shared::reserve_auto_login) {
                    if publish {
                        self.publish();
                    }
                    if let Some((message, pay_url)) = balance_alert {
                        self.emit(Notification::ArrearsAlert { message, pay_url });
                    }
                    self.login_reserved(prefs.username, prefs.password, prefs.auto_reconnect, stop);
                    return;
                }
            } else if need_waiting_status {
                let updated = self.with_state(|shared| {
                    if shared.can_start()
                        && !shared.page_probe_pending
                        && shared.pending_auto.is_some()
                        && shared.connection_state != "等待网络"
                    {
                        shared.connection_state = "等待网络".to_string();
                        shared.status_detail = "自动登录正在等待可用网卡…".to_string();
                        true
                    } else {
                        false
                    }
                });
                if updated {
                    publish = true;
                }
            }
        }

        if publish {
            self.publish();
        }
        if let Some((message, pay_url)) = balance_alert {
            self.emit(Notification::ArrearsAlert { message, pay_url });
        }
    }
}

impl Service {
    /// Reads the configuration, preferences and autostart state, applies the
    /// startup complaint, initialises the adapter panel and starts the one-shot
    /// page probe. Everything here survives for the process lifetime, so it is
    /// the backend's job instead of a window's.
    fn initialize(&self, discovered_config: Option<PathBuf>, complaint: Option<String>) {
        event_log::record(&format!(
            "启动 DrCom Rust {}，配置文件：{}",
            env!("CARGO_PKG_VERSION"),
            match discovered_config {
                Some(path) => path.display().to_string(),
                None => "无（使用内置认证服务器）".to_string(),
            }
        ));

        match if self.is_isolated() {
            Ok(test_preferences_override().flatten().unwrap_or_default())
        } else {
            preferences::path().and_then(|path| preferences::load(&path))
        } {
            Ok(prefs) => {
                self.with_state(|shared| {
                    shared.minimize_to_tray = prefs.minimize_to_tray;
                    shared.open_portal_on_login =
                        prefs.open_portal_on_login && prefs.portal_consent;
                    shared.disable_ipv6 = prefs.disable_ipv6;

                    shared.last_checked_ym = event_log::local_year_month();
                    shared.config_status = if prefs.username.is_empty() {
                        None
                    } else {
                        Some("已记住你的账号".to_string())
                    };
                    let auto_ready = !prefs.username.is_empty() && !prefs.password.is_empty();
                    if complaint.is_none()
                        && self.inner.options.auto_login
                        && prefs.auto_login
                        && auto_ready
                    {
                        shared.pending_auto =
                            Some((prefs.clone(), Instant::now() + Duration::from_secs(90)));
                    }
                    shared.remembered = Some(prefs);
                });
            }
            Err(error) => {
                let non_sensitive = preferences::path()
                    .and_then(|path| preferences::load_non_sensitive(&path))
                    .ok();
                self.with_state(|shared| {
                    // A locked/missing keyring must not erase UI preferences or
                    // trigger auto-login with an empty/stale password.
                    shared.credentials_unavailable = true;
                    if let Some(prefs) = non_sensitive {
                        shared.minimize_to_tray = prefs.minimize_to_tray;
                        shared.open_portal_on_login =
                            prefs.open_portal_on_login && prefs.portal_consent;
                        shared.disable_ipv6 = prefs.disable_ipv6;

                        shared.remembered = Some(prefs);
                    }
                    shared.last_checked_ym = event_log::local_year_month();
                    shared.config_status = Some(format!(
                        "凭据未读取：{error}；可手动登录，解锁密钥环后重新保存"
                    ));
                });
            }
        }
        let recovery_pending = !self.is_isolated() && drcom_core::network_recovery::has_pending();
        self.with_state(|shared| {
            shared.recovery_pending = recovery_pending;
            shared.editing = shared
                .remembered
                .as_ref()
                .map(|p| p.username.trim())
                .filter(|v| !v.is_empty())
                .unwrap_or(self.inner.settings.account.trim())
                .to_string();
            shared.sync_profile();
        });
        if !self.is_isolated() {
            match preferences::autostart::enabled() {
                Ok(enabled) => self.with_state(|shared| shared.autostart = Some(enabled)),
                Err(_) => self.with_state(|shared| {
                    shared.config_status = Some("无法读取开机启动状态".to_string());
                    shared.autostart = None;
                }),
            }
        }
        // The old window replayed this on every open (seed_window ->
        // refresh_adapter(None)); a headless backend has to put it in the first
        // snapshot instead.
        self.refresh_adapter(None);

        if let Some(complaint) = complaint {
            self.with_state(|shared| {
                set_diagnosis_failure_in_state(
                    shared,
                    "配置文件",
                    "配置加载",
                    "CONFIG-INI",
                    &complaint,
                );
                shared.connection_state = "未连接".to_string();
                shared.status_detail = complaint;
            });
        }

        if self.inner.options.startup_probe && !self.is_isolated() {
            self.start_page_probe();
        }
        self.publish();
    }

    /// One read-only portal probe per launch, with or without a frontend: the
    /// answer is kept in state and replayed to whichever frontend attaches.
    fn start_page_probe(&self) {
        self.with_state(|shared| {
            shared.page_probe_pending = true;
            shared.campus_page_status = "正在只读查询认证服务器首页…".to_string();
        });
        self.publish();
        let server = self.inner.settings.first_server_or_env();
        let backend = self.clone();
        thread::spawn(move || {
            let result = server.map(page_status::probe);
            let (page, failed) = match result {
                Some(Ok(page)) => (page, false),
                Some(Err(_)) | None => (CampusPage::Unknown, true),
            };
            backend.complete_page_probe(page, failed);
        });
    }

    fn complete_page_probe(&self, page: CampusPage, failed: bool) {
        let canceled_auto_login = self.with_state(|shared| {
            let outcome = reconcile_page_probe_state(shared, page);
            shared.campus_page_status =
                page_probe_status(page, failed, outcome.app_session_active).to_string();
            if outcome.canceled_auto_login {
                shared.status_detail =
                    "网页显示已有认证；本程序未接管外部会话，也未启动 UDP 保活".to_string();
            }
            outcome.canceled_auto_login
        });
        if canceled_auto_login {
            event_log::record("启动网页状态显示已有认证；跳过本次自动登录，未接管外部会话");
        }
        self.publish();
    }

    /// Re-enumerates adapters and updates the panel plus the status line the old
    /// window showed under it.
    fn refresh_adapter(&self, note: Option<&str>) {
        let selected = self.selected_adapter();
        let note = note.map(str::to_string);
        self.with_state(|shared| match selected {
            Some(found) => {
                shared.adapter_view = adapter_view(&found);
                shared.adapter_view.mac_mismatch_warning = text::mac_mismatch_warning(
                    shared.registered_mac.as_deref(),
                    &shared.adapter_view,
                );
                shared.status_detail =
                    note.unwrap_or_else(|| "网络已就绪，填写账号密码后即可连接".to_string());
            }
            None => {
                shared.adapter_view = unavailable_adapter_view();
                shared.status_detail = note.unwrap_or_else(|| {
                    "没有找到可用的网络连接，请插好网线或连接校园 Wi-Fi 后刷新".to_string()
                });
            }
        });
    }

    /// Starts a session. Every early return leaves a status or failure the
    /// frontend can render; a successful call returns after the reconnect-loop
    /// thread has been spawned.
    fn login(&self, username: String, password: String, auto_reconnect: bool) -> Snapshot {
        let stop = self.with_state(|shared| {
            let stop = shared.reserve_login();
            if stop.is_some() {
                shared.pending_auto = None;
            } else if !shared.quitting {
                shared.status_detail = if shared.network_busy() {
                    "正在应用网络设置，请稍后再连接"
                } else {
                    "连接已在进行中"
                }
                .into();
            }
            stop
        });
        let Some(stop) = stop else {
            return self.publish_snapshot();
        };
        self.login_reserved(username, password, auto_reconnect, stop)
    }

    fn login_reserved(
        &self,
        username: String,
        password: String,
        auto_reconnect: bool,
        stop: Arc<AtomicBool>,
    ) -> Snapshot {
        let (login_balance_alert, balance_to_save) = self.with_state(|shared| {
            shared.arrears_alerted_this_login = false;
            if username.trim().is_empty()
                || password.is_empty()
                || !shared
                    .remembered
                    .as_ref()
                    .is_some_and(|p| p.owns_profile(&username))
            {
                return (None, None);
            }
            let cur_ym = event_log::local_year_month();
            let Some(ref mut record) = shared.balance else {
                return (None, None);
            };
            let (est, reminder) = self_service::evaluate_reminder(record, cur_ym.0, cur_ym.1, true);
            match reminder {
                BalanceReminder::None => (None, None),
                BalanceReminder::ZeroOnce => {
                    record.zero_reminded = true;
                    shared.arrears_alerted_this_login = true;
                    let updated = record.clone();
                    let prefs = shared.remembered.get_or_insert_with(Preferences::default);
                    prefs.balance = Some(updated.clone());
                    let alert = text::balance_reminder_message(reminder, est)
                        .map(|message| (message, PAY_URL.to_string()));
                    (alert, Some(updated))
                }
                BalanceReminder::EveryLoginArrears => {
                    shared.arrears_alerted_this_login = true;
                    let alert = text::balance_reminder_message(reminder, est)
                        .map(|message| (message, PAY_URL.to_string()));
                    (alert, None)
                }
            }
        });
        if let Some(balance) = balance_to_save {
            self.persist_reminder(balance);
        }
        if let Some((message, pay_url)) = login_balance_alert {
            self.emit(Notification::ArrearsAlert { message, pay_url });
        }
        let pinned = self.adapter_preference();
        let mut adapters = if self.is_isolated() {
            vec![]
        } else {
            adapter::candidates_for(self.inner.settings.first_server_or_env())
        };
        if let Some(id) = &pinned {
            adapters.retain(|a| a.stable_id == *id);
        }
        let physical_statuses = if !self.is_isolated() && adapters.is_empty() {
            adapter::physical_adapter_statuses()
        } else {
            Vec::new()
        };
        let env_server_raw = std::env::var(config::SERVER_ENV).ok();
        let report = match diagnosis::diagnose_login_preflight(
            &username,
            &password,
            &self.inner.settings,
            self.inner.startup_config_error.as_deref(),
            env_server_raw.as_deref(),
            &adapters,
            &physical_statuses,
        ) {
            Ok(report) => report,
            Err(issue) => {
                if issue.code != "INPUT-EMPTY" {
                    event_log::record(&format!(
                        "登录预检未通过（{} / {}）：{}",
                        issue.source, issue.code, issue.message
                    ));
                }
                self.with_state(|shared| {
                    shared.stop = None;
                    shared.control = None;
                    if stop.load(Ordering::Relaxed) {
                        shared.connection_state = "未连接".into();
                        shared.status_detail = "已取消连接".into();
                        return;
                    }
                    set_diagnosis_failure_in_state(
                        shared,
                        issue.source,
                        issue.stage,
                        issue.code,
                        &issue.message,
                    );
                    shared.connection_state = "未连接".to_string();
                    shared.status_detail = issue.status_detail;
                });
                let snapshot = self.publish_snapshot();
                self.maybe_emit_exit_ready();
                return snapshot;
            }
        };

        for warning in &report.warnings {
            event_log::record(&format!("预检提示：{warning}"));
        }

        let trimmed_username = username.trim();
        let servers = report.servers;
        let found = report.adapter;

        let mut session_config = SessionConfig::new(
            servers,
            trimmed_username.as_bytes().to_vec(),
            password.into_bytes(),
        );
        session_config.local_ipv4 = found.ipv4;
        session_config.mac = found.mac;
        session_config.auto_adapter = self.inner.settings.local_ip.is_none() && pinned.is_none();
        session_config.interface_index = Some(found.interface_index);
        session_config.adapter_mac_override = self.inner.settings.mac;
        session_config.hostname = host_name().into_bytes();
        text::apply_settings(&mut session_config, &self.inner.settings);
        session_config.allow_loopback_server = false;
        // The account never reaches the log; the interface and server are what
        // make a stale-log entry useful.
        event_log::record(&format!(
            "开始认证：网卡 {}（{}，{}），服务器 {}",
            found.friendly_name,
            found.description,
            found.ipv4,
            session_config
                .servers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));

        let reconnect_allowed = Arc::new(AtomicBool::new(auto_reconnect));
        let active_username = trimmed_username.to_string();
        let initial_snapshot = self.with_state(|shared| {
            if shared.quitting || shared.network_busy() || stop.load(Ordering::Relaxed) {
                shared.stop = None;
                shared.control = None;
                shared.connection_state = "未连接".into();
                shared.status_detail = "已取消连接".into();
                return None;
            }
            shared.adapter_view = adapter_view(&found);
            shared.adapter_view.mac_mismatch_warning =
                text::mac_mismatch_warning(shared.registered_mac.as_deref(), &shared.adapter_view);
            shared.reconnect_allowed = Arc::clone(&reconnect_allowed);
            shared.connected_since = None;
            shared.pending_auto = None;
            shared.active_username = active_username;
            shared.sync_profile();
            shared.portal_opened_for_session = false;
            shared.failure.arrears = false;
            shared.connection_state = "连接中".to_string();
            shared.status_detail = "正在联系校园网服务器…".to_string();
            Some(build_snapshot(shared, &self.inner.settings))
        });
        let Some(initial_snapshot) = initial_snapshot else {
            let snapshot = self.publish_snapshot();
            self.maybe_emit_exit_ready();
            return snapshot;
        };
        self.broadcast(Notification::State {
            snapshot: initial_snapshot.clone(),
        });

        let backend = self.clone();
        thread::spawn(move || {
            let control = backend
                .state()
                .control
                .clone()
                .expect("reserved login control");
            let mut backoff = ReconnectBackoff::new();
            let mut first_attempt = true;
            let mut retry_result: Option<(Result<(), SessionError>, Duration)> = None;
            loop {
                // Admission and password clearing share this mutex, so clearing
                // credentials after the backoff wait is observed before another
                // session can be constructed with the captured old password.
                let admitted = backend.with_state(|shared| {
                    retry_attempt_admitted(
                        first_attempt,
                        shared.reconnect_allowed.load(Ordering::Relaxed),
                        stop.load(Ordering::Relaxed),
                    )
                });
                if !admitted {
                    let (result, elapsed) = retry_result
                        .take()
                        .unwrap_or((Err(SessionError::Stopped), Duration::ZERO));
                    let result = if stop.load(Ordering::Relaxed) {
                        Err(SessionError::Stopped)
                    } else {
                        result
                    };
                    backend.finish(result, elapsed);
                    break;
                }
                first_attempt = false;

                let started = Instant::now();
                let result = match LoginSession::new(session_config.clone()) {
                    Ok(mut session) => {
                        session.use_control(control.clone());
                        if !session_config.auto_adapter {
                            session.pin_adapter(&found);
                        }
                        session.run(&mut |event| backend.on_event(event))
                    }
                    Err(error) => Err(error),
                };
                let elapsed = started.elapsed();
                let retry = auto_reconnect
                    && reconnect_allowed.load(Ordering::Relaxed)
                    && !stop.load(Ordering::Relaxed)
                    && result.as_ref().is_err_and(retryable_error);
                if !retry {
                    backend.finish(result, elapsed);
                    break;
                }
                // A session that stayed up long enough to count as working starts
                // the next wait over. Without this rule, a link that flaps every
                // few seconds would keep the delay at its first step forever.
                if started.elapsed() >= STABLE_SESSION {
                    backoff.reset();
                }
                let delay = backoff.next_delay();
                let seconds = delay.as_secs();
                let reason = match &result {
                    Ok(()) => "会话结束".to_string(),
                    Err(error) => describe_failure(error),
                };
                event_log::record(&format!("连接中断：{reason}；{seconds} 秒后重试"));
                let guard = backend.write_lock();
                backend.with_state(|shared| {
                    if let Err(error) = &result {
                        set_session_failure_in_state(
                            shared,
                            error,
                            elapsed,
                            &format!("将在 {seconds} 秒后重试；本次会复用当前会话凭据"),
                        );
                    }
                    shared.epoch = shared.epoch.wrapping_add(1);
                    shared.import = None;
                    shared.invalidate_probe();
                    shared.connection_state = "重连中".to_string();
                    shared.status_detail = format!("{reason}（{seconds} 秒后自动重试）");
                    shared.tooltip = format!("{reason}，{seconds} 秒后重试");
                    shared.connected_since = None;
                    shared.hide_at = None;
                    shared.online_duration = "--".to_string();
                });
                drop(guard);
                backend.publish();
                if !control.wait_retry(delay, &reconnect_allowed) {
                    if stop.load(Ordering::Relaxed) {
                        backend.finish(Err(SessionError::Stopped), elapsed);
                    } else {
                        backend.finish(result, elapsed);
                    }
                    break;
                }
                // Automatic sessions discover again inside the session, using
                // the last successfully authenticated GUID as first candidate.
                // A manually configured address remains fixed.
                if session_config.auto_adapter {
                    while adapter::list().is_empty() {
                        backend.set_connection("等待网络", "等待物理网卡获取可用地址");
                        backend.publish();
                        if !control.wait_retry(backoff.next_delay(), &reconnect_allowed) {
                            backend.finish(Err(SessionError::Stopped), elapsed);
                            return;
                        }
                    }
                } else {
                    loop {
                        let target = adapter::list().into_iter().find(|a| {
                            a.stable_id == found.stable_id
                                && a.mac == found.mac
                                && backend
                                    .inner
                                    .settings
                                    .local_ip
                                    .is_none_or(|ip| ip == a.ipv4)
                        });
                        if let Some(card) = target {
                            session_config.interface_index = Some(card.interface_index);
                            session_config.local_ipv4 = card.ipv4;
                            break;
                        }
                        backend.set_connection("等待网络", "等待指定的物理网卡和地址恢复");
                        backend.publish();
                        if !control.wait_retry(backoff.next_delay(), &reconnect_allowed) {
                            backend.finish(Err(SessionError::Stopped), elapsed);
                            return;
                        }
                    }
                }
                retry_result = Some((result, elapsed));
            }
        });
        initial_snapshot
    }

    fn on_event(&self, event: SessionEvent) {
        match event {
            SessionEvent::AdapterSelected(found) => {
                self.with_state(|shared| {
                    shared.adapter_view = adapter_view(&found);
                    shared.adapter_view.mac_mismatch_warning = text::mac_mismatch_warning(
                        shared.registered_mac.as_deref(),
                        &shared.adapter_view,
                    );
                });
                self.publish();
            }
            SessionEvent::Phase(phase) => match phase {
                SessionPhase::Challenge => {
                    self.set_connection("连接中", "正在联系校园网服务器…");
                    self.publish();
                }
                SessionPhase::Authenticating => {
                    self.set_connection("连接中", "正在检查账号和密码…");
                    self.publish();
                }
                SessionPhase::Online => {
                    let guard = self.write_lock();
                    let outcome = self.with_state(|shared| {
                        if shared.quitting
                            || shared
                                .stop
                                .as_ref()
                                .is_some_and(|stop| stop.load(Ordering::Relaxed))
                        {
                            return None;
                        }
                        let now = Instant::now();
                        if shared.connected_since.is_none() {
                            shared.epoch = shared.epoch.wrapping_add(1);
                            shared.import = None;
                            shared.invalidate_probe();
                        }
                        shared.connected_since = Some(now);
                        let minimize = shared
                            .remembered
                            .as_ref()
                            .and_then(|p| p.hide_after_login)
                            .unwrap_or(shared.minimize_to_tray);
                        shared.hide_at = minimize.then(|| now + HIDE_AFTER_LOGIN);
                        shared.campus_page_status = "此程序 UDP 保活已建立".to_string();
                        shared.connection_state = "已连接".to_string();
                        shared.status_detail = "登录成功，可以使用校园网了".to_string();
                        shared.online_duration = "0 秒".to_string();
                        // The window is about to disappear, so the status line has to
                        // carry the news as well.
                        shared.tooltip = if minimize {
                            "已连接，稍后最小化到托盘"
                        } else {
                            "已连接，正在保持在线"
                        }
                        .to_string();
                        let open_url = if shared.open_portal_on_login
                            && shared.remembered.as_ref().is_some_and(|p| p.portal_consent)
                            && !shared.portal_opened_for_session
                            && !shared.active_username.is_empty()
                        {
                            shared.portal_opened_for_session = true;
                            Some(post_login_url(&shared.active_username))
                        } else {
                            None
                        };
                        Some(open_url)
                    });
                    drop(guard);
                    let Some(open_url) = outcome else {
                        return;
                    };
                    event_log::record("登录成功");
                    self.publish();
                    if let Some(url) = open_url {
                        self.emit(Notification::OpenUrl { url });
                    }
                }
                SessionPhase::KeepAlive => {
                    self.set_connection("已连接", "连接正常，正在保持在线");
                    self.publish();
                }
                SessionPhase::LoggedOut => {
                    event_log::record("已发送下线报文");
                    self.with_state(|shared| {
                        shared.campus_page_status = "此程序 UDP 保活已停止".to_string();
                        shared.connection_state = "未连接".to_string();
                        shared.status_detail = "已下线".to_string();
                    });
                    self.publish();
                }
            },
            // Protocol notes include salts, session tokens and sequence counters.
            // Keep them out of the everyday UI and shareable diagnostics.
            SessionEvent::Note(_) => {}
            SessionEvent::KeepAliveCycle { .. } => {
                self.with_state(|shared| {
                    if shared.quitting
                        || shared
                            .stop
                            .as_ref()
                            .is_some_and(|stop| stop.load(Ordering::Relaxed))
                    {
                        return;
                    }
                    shared.status_detail = "连接正常，正在保持在线".to_string();
                    if let Some(start) = shared.connected_since {
                        shared.online_duration = format_duration(start.elapsed());
                    }
                });
                self.publish();
            }
        }
    }

    /// Tears a session down: clears the stop handle and success timers, records
    /// the failure card (unless the reason was the user's own stop) and hands the
    /// frontend the final "未连接" state. If a shutdown is waiting for the
    /// session, this is also where the exit becomes possible.
    fn finish(&self, result: Result<(), SessionError>, elapsed: Duration) {
        let (detail, transport_kind, arrears_alert) = match &result {
            Ok(()) | Err(SessionError::Stopped) => ("已下线".to_string(), None, None),
            Err(error) => {
                let detail = describe_failure(error);
                let kind = match error {
                    SessionError::Transport(kind) => Some(*kind),
                    _ => None,
                };
                let alert =
                    arrears_alert_message(error).map(|message| (message, PAY_URL.to_string()));
                (detail, kind, alert)
            }
        };
        if let Some(kind) = transport_kind {
            event_log::record(&format!("网络错误类别：{kind:?}"));
        }
        event_log::record(&format!("会话结束：{detail}"));

        let guard = self.write_lock();
        let (exit_ready, already_alerted) = self.with_state(|shared| {
            let already_alerted = shared.arrears_alerted_this_login;
            shared.stop = None;
            shared.control = None;
            shared.failed_account = Some(shared.active_username.clone());
            shared.epoch = shared.epoch.wrapping_add(1);
            shared.import = None;
            shared.invalidate_probe();
            shared.active_username.clear();
            shared.sync_profile();
            shared.connected_since = None;
            shared.hide_at = None;
            shared.portal_opened_for_session = false;
            shared.online_duration = "--".to_string();
            if let Err(error) = &result
                && !matches!(error, SessionError::Stopped)
            {
                set_session_failure_in_state(shared, error, elapsed, "不会自动重试");
            }
            // By now the window is usually in the tray, where the status line is
            // invisible. Without this the user's only clue is a green dot turning grey.
            shared.tooltip = detail.clone();
            shared.connection_state = "未连接".to_string();
            shared.status_detail = detail;
            let exit_ready = if shared.quitting
                && !shared.exit_ready_sent
                && !shared.editor.busy
                && !shared.ipv6_busy
            {
                shared.exit_ready_sent = true;
                true
            } else {
                false
            };
            (exit_ready, already_alerted)
        });
        drop(guard);
        self.publish();
        if !already_alerted && let Some((message, pay_url)) = arrears_alert {
            self.emit(Notification::ArrearsAlert { message, pay_url });
        }
        if exit_ready {
            self.emit(Notification::ExitReady);
        }
    }

    fn logout(&self) -> Snapshot {
        let guard = self.write_lock();
        self.with_state(|shared| {
            shared.epoch = shared.epoch.wrapping_add(1);
            shared.import = None;
            shared.invalidate_probe();
            shared.reconnect_allowed.store(false, Ordering::Relaxed);
            if let Some(stop) = &shared.stop {
                if let Some(c) = &shared.control {
                    c.stop()
                } else {
                    stop.store(true, Ordering::Relaxed);
                }
                shared.connection_state = "断开中".into();
                shared.status_detail = "正在下线…".into();
            } else if shared.pending_auto.take().is_some() {
                shared.connection_state = "未连接".into();
                shared.status_detail = "已取消自动登录".into();
            } else {
                shared.status_detail = "当前没有进行中的连接".into();
            }
        });
        drop(guard);
        self.publish_snapshot()
    }

    fn probe(&self, kind: ProbeKind) -> Snapshot {
        let Some((generation, ipv6_disabled, pinned)) = self.with_state(|shared| {
            if self.is_isolated() || shared.probe.busy || shared.quitting || shared.network_busy() {
                return None;
            }
            shared.probe.busy = true;
            Some((
                shared.probe_generation,
                shared.disable_ipv6,
                shared
                    .remembered
                    .as_ref()
                    .and_then(|p| p.adapter_id.as_ref())
                    .is_some(),
            ))
        }) else {
            return self.snapshot();
        };
        let snapshot = self.publish_snapshot();
        let backend = self.clone();
        thread::spawn(move || {
            let selected = if pinned {
                backend.selected_adapter()
            } else {
                text::select_session_adapter(&backend.inner.settings)
            };
            if selected.is_none() && (pinned || backend.inner.settings.local_ip.is_some()) {
                backend.with_state(|s| {
                    if s.probe_generation == generation {
                        s.invalidate_probe();
                        s.probe.detail = "指定网卡或地址不可用，请检查连接后重试".into();
                    }
                });
                backend.publish();
                return;
            }
            let servers = backend.inner.settings.servers_or_env();
            let include_campus = kind.includes_campus();
            let include_internet = kind.includes_internet();
            let (campus, ipv4, ipv6) = thread::scope(|scope| {
                let campus = scope.spawn(|| {
                    include_campus
                        .then(|| connectivity::campus_probe_for(&servers, selected.as_ref()))
                });
                let ipv4 = scope.spawn(|| {
                    include_internet.then(|| {
                        connectivity::internet_probe(Family::V4, selected.as_ref(), ipv6_disabled)
                    })
                });
                let ipv6 = scope.spawn(|| {
                    include_internet.then(|| {
                        connectivity::internet_probe(Family::V6, selected.as_ref(), ipv6_disabled)
                    })
                });
                (
                    campus.join().unwrap(),
                    ipv4.join().unwrap(),
                    ipv6.join().unwrap(),
                )
            });
            for (label, result) in [
                ("校内测试", campus.as_ref()),
                ("公网测试 IPv4", ipv4.as_ref()),
                ("公网测试 IPv6", ipv6.as_ref()),
            ] {
                if let Some(report) = result {
                    event_log::record(&format!("{label}：{}｜{}", report.summary, report.detail));
                }
            }
            backend.with_state(|s| s.finish_probe(generation, campus, ipv4, ipv6));
            backend.publish();
        });
        snapshot
    }

    fn open_network_editor(&self) -> Snapshot {
        if let Some(reason) = static_ipv4::unsupported_reason() {
            self.set_status(reason);
            return self.publish_snapshot();
        }
        if !self.with_state(|shared| shared.can_start()) {
            return self.snapshot();
        }
        let Some(found) = self.selected_adapter() else {
            self.set_status("未找到可配置的物理网卡");
            return self.publish_snapshot();
        };
        self.with_state(|shared| {
            // Adapter enumeration releases the state lock. A concurrent apply
            // must never have its busy flag reset by a late editor open.
            if !shared.can_start() {
                return;
            }
            shared.select_editor_adapter(found);
        });
        self.publish_snapshot()
    }

    fn apply_network(
        &self,
        ip: &str,
        mask: &str,
        gateway: &str,
        dns: &str,
        preview: Option<(TargetIdentity, String)>,
    ) -> Snapshot {
        let (blocked, edit_adapter, original_dns) = self.with_state(|shared| {
            (
                !shared.can_start(),
                shared.edit_adapter.clone(),
                shared.original_dns.clone(),
            )
        });
        if blocked {
            return self.snapshot();
        }
        if preview
            .as_ref()
            .is_some_and(|(_, before_dns)| *before_dns != original_dns)
        {
            self.with_state(|s| s.editor.message = "原 DNS 已变化，请重新预览".into());
            return self.publish_snapshot();
        }
        let config =
            match static_ipv4::Configuration::parse_edit(ip, mask, gateway, dns, &original_dns) {
                Ok(config) => config,
                Err(error) => {
                    self.with_state(|shared| shared.editor.message = error);
                    return self.publish_snapshot();
                }
            };
        let Some(found) = edit_adapter else {
            self.with_state(|shared| {
                shared.editor.message = "请连接物理网卡后重新打开网络设置".into()
            });
            return self.publish_snapshot();
        };
        // Confirm that the selected physical adapter still exists before elevation.
        if self.is_isolated()
            || !adapter::list()
                .iter()
                .any(|item| item.same_physical_adapter(&found))
        {
            self.with_state(|shared| {
                shared.editor.message = "网卡已变化，请返回后重新打开网络设置".to_string();
            });
            return self.publish_snapshot();
        }
        let started = self.with_state(|shared| {
            if !shared.can_start()
                || shared.original_dns != original_dns
                || shared
                    .edit_adapter
                    .as_ref()
                    .is_none_or(|current| !current.same_physical_adapter(&found))
            {
                return false;
            }
            shared.editor.busy = true;
            shared.editor.ip = ip.trim().into();
            shared.editor.mask = mask.trim().into();
            shared.editor.gateway = gateway.trim().into();
            shared.editor.dns = dns.trim().into();
            shared.editor.message = "等待管理员授权与应用结果…".to_string();
            true
        });
        if !started {
            return self.snapshot();
        }
        let snapshot = self.publish_snapshot();
        let backend = self.clone();
        thread::spawn(move || {
            let result = match preview {
                Some((target, _)) => {
                    network_recovery::apply_static_with_target(&found, &config, &target)
                }
                None => config.apply_to_adapter(&found),
            };
            // Keep the busy flag raised until every visible field is final, so a
            // shutdown that races this thread can only observe "still applying".
            backend.refresh_after_write();
            backend.with_state(|shared| {
                shared.editor.busy = false;
                shared.editor.message = match result {
                    Ok(()) => {
                        if !shared.editor.dns.is_empty() {
                            shared.original_dns.clone_from(&shared.editor.dns);
                        }
                        "IPv4 设置已应用，可返回主界面连接".to_string()
                    }
                    Err(error) => error,
                };
            });
            backend.publish();
            backend.maybe_emit_exit_ready();
        });
        snapshot
    }

    fn finish_password_clear_locked(
        &self,
        prefs: Preferences,
        result: std::io::Result<()>,
        guard: std::sync::MutexGuard<'_, ()>,
    ) -> (Snapshot, CommandFeedback) {
        let ini_has_password = !self.inner.settings.password.is_empty();
        let (snapshot, feedback) = self.with_state(|shared| {
            // Even a failed deletion must stop further automatic use of this
            // session's credentials. Only a successful write changes the seed.
            shared.cancel_auto_login();
            shared.reconnect_allowed.store(false, Ordering::Relaxed);
            if let Some(c)=&shared.control{c.wake();}
            if shared.connection_state == "重连中" {
                shared.failure.retry = "已取消重连；不会再使用本次会话凭据".to_string();
            }
            let feedback = match result {
                Ok(()) => {
                    shared.credentials_unavailable = false;
                    shared.minimize_to_tray = prefs.minimize_to_tray;
                    shared.open_portal_on_login = prefs.open_portal_on_login && prefs.portal_consent;
                    shared.disable_ipv6 = prefs.disable_ipv6;
                    shared.remembered = Some(prefs);
                    shared.sync_profile();
                    shared.config_status = Some("已清除此程序保存的密码".into());
                    shared.status_detail = if ini_has_password {
                        "此程序保存的密码已清除；drcom.ini 中仍有你配置的密码，本程序不会自动回填或修改它"
                    } else {
                        "已清除保存的密码；当前 UDP 保活继续运行，连接中断后不会用旧密码重连"
                    }
                    .to_string();
                    CommandFeedback::PasswordCleared
                }
                Err(error) => {
                    shared.config_status = Some("清除密码未完成，请重试".into());
                    let message = format!("清除密码未完成：{error}");
                    shared.status_detail = format!("{message}。本次已取消自动登录和重连");
                    CommandFeedback::Error(message)
                }
            };
            (build_snapshot(shared, &self.inner.settings), feedback)
        });
        drop(guard);
        event_log::record(if feedback == CommandFeedback::PasswordCleared {
            "用户清除已保存密码；取消待自动登录并停用后续凭据重连"
        } else {
            "用户请求清除已保存密码；保存清除状态失败，取消待自动登录并停用后续凭据重连"
        });
        self.broadcast(Notification::State {
            snapshot: snapshot.clone(),
        });
        (snapshot, feedback)
    }

    /// Applies the (unsaved) "关闭到托盘" checkbox immediately; saving is the
    /// frontend's separate action. Clearing an auto-hide that is already due
    /// keeps the old window's promise: with the option off you never get hidden.
    fn set_minimize_to_tray(&self, enabled: bool) -> Snapshot {
        let (changed, snapshot) = self.with_state(|shared| {
            let mut changed = shared.minimize_to_tray != enabled;
            shared.minimize_to_tray = enabled;
            if !enabled && shared.hide_at.take().is_some() {
                changed = true;
            }
            (changed, build_snapshot(shared, &self.inner.settings))
        });
        if changed {
            self.broadcast(Notification::State {
                snapshot: snapshot.clone(),
            });
        }
        snapshot
    }

    /// Applies the (unsaved) "登录后打开网页" checkbox immediately.
    fn set_open_portal_on_login(&self, enabled: bool) -> Snapshot {
        let (changed, snapshot) = self.with_state(|shared| {
            let changed = shared.open_portal_on_login != enabled;
            shared.open_portal_on_login = enabled;
            (changed, build_snapshot(shared, &self.inner.settings))
        });
        if changed {
            self.broadcast(Notification::State {
                snapshot: snapshot.clone(),
            });
        }
        snapshot
    }

    /// Applies the "禁用 IPv6" toggle via platform elevation on a background
    /// thread and persists `disable_ipv6` only when the OS change succeeds.
    fn set_disable_ipv6(&self, enabled: bool, preview: Option<TargetIdentity>) -> Snapshot {
        if let Some(reason) = ipv6_control::unsupported_reason() {
            self.set_status(reason);
            return self.publish_snapshot();
        }
        enum StartIpv6 {
            Blocked,
            SessionActive,
            AlreadyMatches,
            Ready,
        }
        let gate = self.with_state(|shared| {
            if shared.quitting || shared.network_busy() || shared.import.is_some() {
                StartIpv6::Blocked
            } else if shared.stop.is_some() {
                StartIpv6::SessionActive
            } else if shared.disable_ipv6 == enabled {
                StartIpv6::AlreadyMatches
            } else {
                StartIpv6::Ready
            }
        });
        match gate {
            StartIpv6::Blocked | StartIpv6::AlreadyMatches => return self.snapshot(),
            StartIpv6::SessionActive => {
                self.set_status("请先下线后再切换 IPv6 状态");
                return self.publish_snapshot();
            }
            StartIpv6::Ready => {}
        }

        let guard = self.write_lock();
        let Some(found) = self.selected_adapter() else {
            drop(guard);
            self.set_status("未检测到物理网卡，无法修改 IPv6 设置");
            return self.publish_snapshot();
        };

        let started = self.with_state(|shared| {
            if !shared.can_start() || shared.disable_ipv6 == enabled {
                return false;
            }
            shared.ipv6_busy = true;
            shared.cancel_auto_login();
            shared.status_detail = if enabled {
                "正在禁用当前网卡 IPv6（等待系统授权）…".to_string()
            } else {
                "正在恢复当前网卡 IPv6（等待系统授权）…".to_string()
            };
            true
        });
        drop(guard);
        if !started {
            return self.snapshot();
        }
        let snapshot = self.publish_snapshot();
        let backend = self.clone();
        thread::spawn(move || {
            let result = match preview {
                Some(target) => network_recovery::toggle_ipv6_with_target(&found, enabled, &target),
                None => ipv6_control::apply_to_adapter(&found, enabled),
            };
            backend.refresh_after_write();
            match result {
                Ok(()) => {
                    let save_error = backend.persist_disable_ipv6(enabled).err();
                    backend.with_state(|shared| {
                        shared.ipv6_busy = false;
                        shared.disable_ipv6 = enabled;
                        if let Some(err) = save_error {
                            shared.status_detail = format!(
                                "{}，但保存配置失败：{err}",
                                if enabled {
                                    "已禁用当前网卡 IPv6"
                                } else {
                                    "已恢复当前网卡 IPv6"
                                }
                            );
                        } else {
                            shared.status_detail = if enabled {
                                "已禁用当前网卡 IPv6".to_string()
                            } else {
                                "已恢复当前网卡 IPv6".to_string()
                            };
                        }
                    });
                    event_log::record(if enabled {
                        "已禁用当前网卡 IPv6"
                    } else {
                        "已恢复当前网卡 IPv6"
                    });
                }
                Err(error) => {
                    backend.with_state(|shared| {
                        shared.ipv6_busy = false;
                        shared.disable_ipv6 = !enabled;
                        shared.status_detail = format!(
                            "{} IPv6 失败：{error}",
                            if enabled { "禁用" } else { "恢复" }
                        );
                    });
                    event_log::record(&format!(
                        "{} IPv6 失败：{error}",
                        if enabled { "禁用" } else { "恢复" }
                    ));
                }
            }
            backend.publish();
            backend.maybe_emit_exit_ready();
        });
        snapshot
    }

    fn persist_disable_ipv6(&self, enabled: bool) -> Result<(), String> {
        let _guard = self.write_lock();
        self.persist_metadata(MetadataUpdate {
            disable_ipv6: Some(enabled),
            ..Default::default()
        })?;
        self.with_state(|shared| {
            shared
                .remembered
                .get_or_insert_with(Preferences::default)
                .disable_ipv6 = enabled
        });
        Ok(())
    }

    fn shutdown(&self) -> Snapshot {
        let guard = self.write_lock();
        let (already_quitting, network_busy, stop) = self.with_state(|shared| {
            let already_quitting = shared.quitting;
            shared.quitting = true;
            shared.import = None;
            shared.pending_auto = None;
            shared.hide_at = None;
            if let Some(stop) = &shared.stop {
                if let Some(c) = &shared.control {
                    c.stop()
                } else {
                    stop.store(true, Ordering::Relaxed);
                }
                shared.reconnect_allowed.store(false, Ordering::Relaxed);
            }
            (
                already_quitting,
                shared.editor.busy || shared.ipv6_busy,
                shared.stop.clone(),
            )
        });
        drop(guard);
        if already_quitting {
            self.maybe_emit_exit_ready();
            return self.snapshot();
        }
        event_log::record("请求退出");
        if network_busy {
            self.with_state(|shared| {
                if stop.is_some() {
                    shared.connection_state = "断开中".to_string();
                }
                shared.status_detail = "等待网络设置操作完成后退出…".to_string();
            });
            // The network thread (and the session thread, if any) call
            // `maybe_emit_exit_ready`, so the frontend only exits once both are done.
            return self.publish_snapshot();
        }
        if stop.is_some() {
            self.with_state(|shared| {
                shared.connection_state = "断开中".to_string();
                shared.status_detail = "正在下线，完成后退出…".to_string();
            });
            self.publish_snapshot()
        } else {
            let snapshot = self.publish_snapshot();
            self.maybe_emit_exit_ready();
            snapshot
        }
    }

    fn set_status(&self, text: &str) {
        self.with_state(|shared| shared.status_detail = text.to_string());
    }

    fn set_connection(&self, state: &str, detail: &str) {
        self.with_state(|shared| {
            shared.connection_state = state.to_string();
            shared.status_detail = detail.to_string();
        });
    }

    /// Sends `Notification::ExitReady` once every reason to stay alive is gone:
    /// the user asked to quit, no elevated network operation is running and no
    /// session is still shutting down. Called by the session thread after
    /// [`Service::finish`] and by the network-editor thread after applying.
    fn maybe_emit_exit_ready(&self) {
        let ready = self.with_state(|shared| {
            if shared.quitting
                && !shared.exit_ready_sent
                && !shared.editor.busy
                && !shared.ipv6_busy
                && shared.stop.is_none()
            {
                shared.exit_ready_sent = true;
                true
            } else {
                false
            }
        });
        if ready {
            self.emit(Notification::ExitReady);
        }
    }

    fn sinks(&self) -> std::sync::MutexGuard<'_, Vec<Sink>> {
        self.inner
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn with_state<R>(&self, mutate: impl FnOnce(&mut Shared) -> R) -> R {
        let mut shared = self.state();
        mutate(&mut shared)
    }

    /// Publishes the current snapshot to every sink and returns it.
    fn publish_snapshot(&self) -> Snapshot {
        let snapshot = self.snapshot();
        self.broadcast(Notification::State {
            snapshot: snapshot.clone(),
        });
        snapshot
    }

    /// Publishes the current snapshot to every sink.
    ///
    /// The snapshot is built only when at least one sink is subscribed, before
    /// the sink list is locked, and callbacks run with no lock held: a sink is
    /// allowed to call [`Service::snapshot`] or [`Service::form_seed`].
    fn publish(&self) {
        if self.sinks().is_empty() {
            return;
        }
        let snapshot = self.snapshot();
        self.broadcast(Notification::State { snapshot });
    }

    fn emit(&self, notification: Notification) {
        self.broadcast(notification);
    }

    fn broadcast(&self, notification: Notification) {
        let sinks = {
            let guard = self.sinks();
            if guard.is_empty() {
                return;
            }
            guard.clone()
        };
        let mut iter = sinks.into_iter().peekable();
        while let Some(sink) = iter.next() {
            // Deliberately no lock held: sinks marshal into their own frontend
            // and may call back into this service.
            if iter.peek().is_none() {
                sink(notification);
                break;
            }
            sink(notification.clone());
        }
    }
}

fn summarize_probe_detail(
    campus: Option<&ProbeReport>,
    ipv4: Option<&ProbeReport>,
    ipv6: Option<&ProbeReport>,
) -> String {
    let mut parts = Vec::new();
    for (label, report) in [("校内", campus), ("IPv4", ipv4), ("IPv6", ipv6)] {
        if let Some(report) = report
            && !report.detail.is_empty()
            && report.state != ProbeState::Ok
        {
            parts.push(format!("{label}：{}", report.detail));
        }
    }
    if parts.is_empty() {
        for (label, report) in [("IPv4", ipv4), ("校内", campus), ("IPv6", ipv6)] {
            if let Some(report) = report
                && !report.detail.is_empty()
            {
                parts.push(format!("{label}：{}", report.detail));
                break;
            }
        }
    }
    parts.join("；")
}

fn set_diagnosis_failure_in_state(
    shared: &mut Shared,
    source: &str,
    stage: &str,
    code: &str,
    detail: &str,
) {
    shared.failure.message = detail.to_string();
    shared.failure.time = event_log::timestamp();
    shared.failure.stage = stage.to_string();
    shared.failure.code = code.to_string();
    shared.failure.duration = "未开始".to_string();
    shared.failure.retry = "不会自动重试".to_string();
    shared.failure.arrears = false;
    shared.failure.source = source.to_string();
}

fn set_failure_text_in_state(shared: &mut Shared, detail: &str) {
    set_diagnosis_failure_in_state(shared, "网卡配置", "连接准备", "LOCAL-NETWORK", detail);
}

fn set_session_failure_in_state(
    shared: &mut Shared,
    error: &SessionError,
    elapsed: Duration,
    retry_summary: &str,
) {
    let reason = describe_failure(error);
    let (stage, code) = failure_stage_and_code(error);
    shared.failure.message = reason;
    shared.failure.time = event_log::timestamp();
    shared.failure.stage = stage;
    shared.failure.code = code;
    shared.failure.duration = format!("{}.{:03} 秒", elapsed.as_secs(), elapsed.subsec_millis());
    shared.failure.retry = retry_summary.to_string();
    shared.failure.arrears = is_arrears_error(error);
    shared.failure.source = failure_source(error).to_string();
}

/// The current snapshot, built from the shared state and the immutable settings.
fn build_snapshot(shared: &Shared, settings: &ClientConfig) -> Snapshot {
    // Snapshots are sent every second. Don't duplicate the saved password.
    let defaults = Preferences::default();
    let prefs = shared.remembered.as_ref().unwrap_or(&defaults);
    let (cur_y, cur_m) = event_log::local_year_month();
    let mut adapter = shared.adapter_view.clone();
    adapter.mac_mismatch_warning =
        text::mac_mismatch_warning(shared.registered_mac.as_deref(), &adapter);
    let phase = match shared.connection_state.as_str() {
        "已连接" => ConnectionPhase::Connected,
        "连接中" => ConnectionPhase::Connecting,
        "重连中" => ConnectionPhase::Reconnecting,
        "断开中" => ConnectionPhase::Disconnecting,
        "等待网络" => ConnectionPhase::WaitingForNetwork,
        _ => ConnectionPhase::Disconnected,
    };
    Snapshot {
        api_version: API_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        connection: ConnectionView {
            phase,
            state_text: shared.connection_state.clone(),
            detail: shared.status_detail.clone(),
            online: shared.connection_state == "已连接",
            session_active: shared.connection_state != "未连接",
            online_seconds: shared
                .connected_since
                .map(|start| start.elapsed().as_secs()),
            online_duration: shared
                .connected_since
                .map(|t| format_duration(t.elapsed()))
                .unwrap_or_else(|| shared.online_duration.clone()),
        },
        settings: SettingsView {
            username: if prefs.username.is_empty() {
                settings.account.clone()
            } else {
                prefs.username.clone()
            },
            auto_login: prefs.auto_login
                && prefs.username.trim() == shared.editing
                && !shared.credentials_unavailable,
            auto_reconnect: prefs.auto_reconnect,
            minimize_to_tray: shared.minimize_to_tray,
            open_portal_on_login: shared.open_portal_on_login,
            disable_ipv6: shared.disable_ipv6,
            ipv6_busy: shared.ipv6_busy,
            start_with_windows: shared.autostart,
            config_status: shared.config_status.clone(),
            portal_consent: prefs.portal_consent,
            hide_after_login: prefs.hide_after_login.unwrap_or(shared.minimize_to_tray),
            theme: prefs.theme.clone(),
            appearance: prefs.appearance,
            adapter_id: prefs.adapter_id.clone(),
        },
        adapter,
        failure: shared.failure.clone(),
        probe: shared.probe.clone(),
        network_editor: shared.editor.clone(),
        campus_page: shared.campus_page_status.clone(),
        tooltip: shared.tooltip.clone(),
        balance: shared.balance_for_view(cur_y, cur_m),
        import_preview: shared.import.as_ref().map(|t| t.view.clone()),
        update: shared.update.clone(),
        recovery_pending: shared.recovery_pending,
    }
}

// ---------------------------------------------------------------------------
// Startup preferences. Tests replace the DPAPI file read with a thread-local
// value so they never depend on (or disturb) the real user's saved credentials.
// ---------------------------------------------------------------------------

#[cfg(test)]
thread_local! {
    /// `None` means "no override"; `Some(None)` means "no saved preferences".
    static TEST_PREFERENCES: std::cell::RefCell<Option<Option<Preferences>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_test_preferences(prefs: Option<Preferences>) {
    TEST_PREFERENCES.with(|slot| *slot.borrow_mut() = Some(prefs));
}

#[cfg(test)]
fn test_preferences_override() -> Option<Option<Preferences>> {
    TEST_PREFERENCES.with(|slot| slot.borrow().clone())
}

#[cfg(not(test))]
fn test_preferences_override() -> Option<Option<Preferences>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ProbeKind;
    use crate::text::ipv6_display;
    use serde_json::json;
    use std::sync::Mutex as StdMutex;

    /// Builds a service with deterministic, side-effect-free startup state: the
    /// `for_test` options plus a thread-local override for the encrypted
    /// preferences file. Nothing here starts a session or touches the network.
    fn service_with_preferences(
        prefs: Option<Preferences>,
        settings: Option<ClientConfig>,
    ) -> Service {
        set_test_preferences(prefs);
        let mut options = ServiceOptions::for_test();
        if let Some(settings) = settings {
            options.settings = Some(settings);
        }
        Service::new(options)
    }

    fn recording_sink() -> (Sink, Arc<StdMutex<Vec<Notification>>>) {
        let received = Arc::new(StdMutex::new(Vec::new()));
        let sink: Sink = {
            let received = Arc::clone(&received);
            Arc::new(move |notification| {
                received.lock().unwrap().push(notification);
            })
        };
        (sink, received)
    }

    fn default_prefs() -> Preferences {
        Preferences::default()
    }

    #[test]
    fn external_session_probe_cancels_pending_auto_login_without_starting_our_session() {
        let mut shared = Shared {
            page_probe_pending: true,
            pending_auto: Some((
                Preferences::default(),
                Instant::now() + Duration::from_secs(90),
            )),
            ..Default::default()
        };

        let outcome = reconcile_page_probe_state(&mut shared, CampusPage::CurrentSession);

        assert!(!outcome.app_session_active);
        assert!(outcome.canceled_auto_login);
        assert!(!shared.page_probe_pending);
        assert!(shared.pending_auto.is_none());
        assert!(shared.stop.is_none());
        assert_eq!(
            page_probe_status(
                CampusPage::CurrentSession,
                false,
                outcome.app_session_active
            ),
            "网页显示已有认证（外部会话）；此程序未建立 UDP 保活"
        );
    }

    #[test]
    fn late_page_probe_preserves_an_active_manual_udp_session() {
        let stop = Arc::new(AtomicBool::new(false));
        let mut shared = Shared {
            stop: Some(Arc::clone(&stop)),
            connected_since: Some(Instant::now()),
            page_probe_pending: true,
            ..Shared::default()
        };

        let outcome = reconcile_page_probe_state(&mut shared, CampusPage::CurrentSession);

        assert!(outcome.app_session_active);
        assert!(!outcome.canceled_auto_login);
        assert!(!shared.page_probe_pending);
        assert!(Arc::ptr_eq(shared.stop.as_ref().unwrap(), &stop));
        assert!(!stop.load(Ordering::Relaxed));
        assert!(shared.connected_since.is_some());
        assert_eq!(
            page_probe_status(
                CampusPage::CurrentSession,
                false,
                outcome.app_session_active
            ),
            "此程序会话由左上角连接状态和 UDP 保活管理"
        );
    }

    #[test]
    fn login_form_probe_does_not_cancel_pending_auto_login() {
        let mut shared = Shared::default();
        let prefs = Preferences {
            auto_login: true,
            username: "test-user".into(),
            password: "test-pass".into(),
            ..Default::default()
        };
        shared.pending_auto = Some((prefs, Instant::now() + Duration::from_secs(90)));

        let outcome = reconcile_page_probe_state(&mut shared, CampusPage::LoginForm);

        assert!(!outcome.app_session_active);
        assert!(!outcome.canceled_auto_login);
        assert!(shared.pending_auto.is_some());
    }

    #[test]
    fn closing_to_tray_is_on_by_default_like_the_c_sharp_client() {
        assert!(Shared::default().minimize_to_tray);
        assert!(Preferences::default().minimize_to_tray);
    }

    #[test]
    fn initial_snapshot_has_the_old_window_defaults() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = service.snapshot();

        assert_eq!(snapshot.api_version, API_VERSION);
        assert_eq!(snapshot.app_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(snapshot.connection.phase, ConnectionPhase::Disconnected);
        assert_eq!(snapshot.connection.state_text, "未连接");
        assert!(!snapshot.connection.online);
        assert!(!snapshot.connection.session_active);
        assert_eq!(snapshot.connection.online_seconds, None);
        assert_eq!(snapshot.connection.online_duration, "--");
        // The adapter panel is initialised from the real machine, but it must
        // always have a name and never claim availability without one.
        assert!(!snapshot.adapter.name.is_empty());
        assert_eq!(snapshot.adapter.available, snapshot.adapter.ipv4 != "--");
        assert_eq!(snapshot.failure, initial_failure());
        assert_eq!(snapshot.probe, initial_probe());
        assert!(!snapshot.network_editor.visible);
        assert!(!snapshot.network_editor.busy);
        assert!(snapshot.network_editor.message.is_empty());
        assert!(!snapshot.settings.auto_login);
        assert!(snapshot.settings.auto_reconnect);
        assert!(snapshot.settings.minimize_to_tray);
        assert!(!snapshot.settings.open_portal_on_login);
        assert!(!snapshot.settings.disable_ipv6);
        assert!(!snapshot.settings.ipv6_busy);
        assert!(!snapshot.failure.arrears);
        assert_eq!(snapshot.failure.source, "--");
        assert_eq!(snapshot.probe.campus_state, 0);
        assert_eq!(snapshot.probe.ipv4_state, 0);
        assert_eq!(snapshot.probe.ipv6_state, 0);
        assert!(snapshot.probe.detail.is_empty());
        assert!(snapshot.campus_page.is_empty());
        assert!(snapshot.tooltip.is_empty());
    }

    #[test]
    fn snapshot_serialises_without_the_password() {
        let prefs = Preferences {
            username: "snapshot-account-marker".into(),
            password: "snapshot-password-marker".into(),
            auto_login: true,
            ..Default::default()
        };
        let service = service_with_preferences(Some(prefs), None);
        let encoded = serde_json::to_string(&service.snapshot()).unwrap();
        assert!(
            !encoded.contains("snapshot-password-marker"),
            "the password must never be part of a snapshot: {encoded}"
        );
        assert!(
            !encoded.contains("\"password\""),
            "snapshots have no password field: {encoded}"
        );
        // The remembered account is a display value and is expected to be there.
        assert!(encoded.contains("snapshot-account-marker"));
    }

    #[test]
    fn diagnostics_text_is_useful_and_never_leaks_credentials() {
        let prefs = Preferences {
            username: "diag-account-marker".into(),
            password: "diag-password-marker".into(),
            auto_login: true,
            ..Default::default()
        };
        let service = service_with_preferences(Some(prefs), None);
        let report = match service.execute(Command::DiagnosticsText) {
            CommandOutcome::Text(text) => text,
            CommandOutcome::Snapshot(_) => panic!("DiagnosticsText must return text"),
        };
        assert!(report.contains("DrCom 校园网助手"));
        assert!(report.contains("当前状态：未连接"));
        assert!(report.contains("本次运行的诊断摘要"));
        assert!(
            !report.contains("diag-password-marker"),
            "diagnostics must not leak the password"
        );
        assert!(
            !report.contains("diag-account-marker"),
            "diagnostics must not leak the account"
        );
    }

    #[test]
    fn subscribe_sends_the_current_snapshot_before_registering() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 1);
        match &received[0] {
            Notification::State { snapshot } => {
                assert_eq!(snapshot.api_version, service.snapshot().api_version);
                assert_eq!(snapshot.connection.state_text, "未连接");
            }
            other => panic!("expected an initial state notification, got {other:?}"),
        }
    }

    #[test]
    fn shutdown_when_idle_sends_exit_ready() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        let outcome = service.execute(Command::Shutdown);
        assert!(matches!(outcome, CommandOutcome::Snapshot(_)));
        let received = received.lock().unwrap();
        assert!(
            matches!(received.last(), Some(Notification::ExitReady)),
            "the last notification must release the frontend: {received:?}"
        );
        assert!(!service.snapshot().connection.session_active);
    }

    #[test]
    fn logout_without_a_session_reports_it_instead_of_blocking() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = match service.execute(Command::Logout) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("Logout must return a snapshot"),
        };
        assert_eq!(snapshot.connection.state_text, "未连接");
        assert_eq!(snapshot.connection.detail, "当前没有进行中的连接");
    }

    #[test]
    fn unavailable_credentials_require_explicit_clear_or_new_password() {
        let service = service_with_preferences(Some(default_prefs()), None);
        service.with_state(|shared| shared.credentials_unavailable = true);
        let (snapshot, feedback) = service.save_settings(
            "student".into(),
            String::new(),
            false,
            true,
            false,
            true,
            false,
            false,
        );
        assert!(matches!(feedback, CommandFeedback::Error(_)));
        assert!(
            snapshot
                .settings
                .config_status
                .unwrap()
                .contains("原凭据未读取")
        );
        assert!(
            !service
                .state()
                .remembered
                .as_ref()
                .unwrap()
                .password_cleared
        );
        let (_, feedback) =
            service.clear_saved_password("student".into(), true, true, false, false);
        assert_eq!(feedback, CommandFeedback::PasswordCleared);
        let shared = service.state();
        assert!(shared.remembered.as_ref().unwrap().password_cleared);
        assert!(!shared.credentials_unavailable);
    }

    #[test]
    fn failed_password_deletion_keeps_the_previous_seed_and_stops_automatic_retries() {
        let prefs = Preferences {
            username: "previous".into(),
            password: "test-value".into(),
            auto_login: true,
            ..default_prefs()
        };
        let service = service_with_preferences(Some(prefs.clone()), None);
        service.with_state(|shared| {
            shared.pending_auto = Some((prefs, Instant::now() + Duration::from_secs(90)));
            shared.reconnect_allowed.store(true, Ordering::Relaxed);
        });
        let (snapshot, feedback) = service.finish_password_clear_locked(
            Preferences {
                password_cleared: true,
                ..default_prefs()
            },
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "locked",
            )),
            service.write_lock(),
        );
        assert!(matches!(feedback, CommandFeedback::Error(message) if message.contains("locked")));
        assert_eq!(snapshot.settings.username, "previous");
        assert!(snapshot.settings.auto_login);
        assert_eq!(service.form_seed().password.as_deref(), Some("test-value"));
        let shared = service.state();
        assert!(shared.pending_auto.is_none());
        assert!(!shared.reconnect_allowed.load(Ordering::Relaxed));
    }

    #[test]
    fn saving_new_account_cancels_startup_attempt_with_old_credentials() {
        let service = service_with_preferences(Some(default_prefs()), None);
        service.with_state(|shared| {
            shared.pending_auto = Some((default_prefs(), Instant::now() + Duration::from_secs(90)));
            shared.connection_state = "等待网络".into();
        });
        let (snapshot, feedback) = service.save_settings(
            "student".into(),
            "secret".into(),
            false,
            true,
            false,
            true,
            false,
            false,
        );
        assert_eq!(feedback, CommandFeedback::SettingsSaved);
        assert!(!snapshot.connection.session_active);
        assert!(service.state().pending_auto.is_none());
    }

    #[test]
    fn network_changes_defer_auto_login_and_reject_manual_login() {
        for ipv6 in [false, true] {
            let service = service_with_preferences(Some(default_prefs()), None);
            service.with_state(|shared| {
                shared.editor.busy = !ipv6;
                shared.ipv6_busy = ipv6;
                shared.pending_auto =
                    Some((default_prefs(), Instant::now() + Duration::from_secs(90)));
            });
            service.tick();
            let blocked = service.login(String::new(), String::new(), false);
            assert_eq!(blocked.connection.detail, "正在应用网络设置，请稍后再连接");
            service.with_state(|shared| {
                assert!(shared.reserve_auto_login().is_none());
                assert!(shared.pending_auto.is_some());
                assert!(shared.stop.is_none());
                shared.editor.busy = false;
                shared.ipv6_busy = false;
                let (_, stop) = shared.reserve_auto_login().unwrap();
                assert!(Arc::ptr_eq(&stop, shared.stop.as_ref().unwrap()));
                assert!(shared.pending_auto.is_none());
                assert!(!shared.can_start());
                assert!(shared.reserve_login().is_none());
            });
        }
    }

    #[test]
    fn shutdown_during_preflight_releases_reservation_and_exits_once() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        let stop = service.with_state(Shared::reserve_login).unwrap();
        service.shutdown();
        assert!(stop.load(Ordering::Relaxed));
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|n| matches!(n, Notification::ExitReady))
        );
        let snapshot = service.login_reserved(String::new(), String::new(), false, stop);
        assert!(!snapshot.connection.session_active);
        assert!(service.state().stop.is_none());
        service.shutdown();
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ExitReady))
                .count(),
            1
        );
    }

    #[test]
    fn closing_editor_drops_stale_adapter_and_dns_but_cannot_interrupt_apply() {
        let service = service_with_preferences(Some(default_prefs()), None);
        service.with_state(|shared| {
            shared.pending_auto = Some((default_prefs(), Instant::now() + Duration::from_secs(90)));
            shared.connection_state = "等待网络".into();
            shared.select_editor_adapter(adapter::AdapterInfo {
                stable_id: "en0".into(),
                friendly_name: "Wi-Fi".into(),
                description: String::new(),
                ipv4: "10.0.0.2".parse().unwrap(),
                mac: 1,
                is_wireless: true,
                has_gateway: true,
                interface_index: 1,
                details: adapter::NetworkDetails {
                    dns: vec![
                        "::1".parse().unwrap(),
                        "1.1.1.1".parse().unwrap(),
                        "8.8.8.8".parse().unwrap(),
                    ],
                    ..Default::default()
                },
            });
            assert_eq!(shared.editor.dns, "1.1.1.1");
            assert_eq!(shared.connection_state, "未连接");
            shared.editor.dns = "9.9.9.9".into();
            assert_eq!(shared.original_dns, "1.1.1.1");
            shared.editor.busy = true;
        });
        service.execute(Command::CloseNetworkEditor);
        assert!(service.snapshot().network_editor.visible);
        service.with_state(|shared| shared.editor.busy = false);
        service.execute(Command::CloseNetworkEditor);
        let state = service.state();
        assert!(!state.editor.visible);
        assert!(state.edit_adapter.is_none());
        assert!(state.original_dns.is_empty());
    }

    #[test]
    fn login_with_empty_credentials_never_starts_a_session() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = match service.execute(Command::Login {
            username: "  ".into(),
            password: "secret".into(),
            auto_reconnect: true,
        }) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("Login must return a snapshot"),
        };
        assert_eq!(snapshot.connection.state_text, "未连接");
        assert_eq!(snapshot.connection.detail, "请先填写账号和密码");
        assert!(!snapshot.connection.session_active);

        let snapshot = match service.execute(Command::Login {
            username: "someone".into(),
            password: String::new(),
            auto_reconnect: false,
        }) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("Login must return a snapshot"),
        };
        assert_eq!(snapshot.connection.detail, "请先填写账号和密码");
        assert!(!snapshot.connection.session_active);
    }

    #[test]
    fn refresh_adapter_updates_the_panel_and_old_detail_text() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = match service.execute(Command::RefreshAdapter) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("RefreshAdapter must return a snapshot"),
        };
        if snapshot.adapter.available {
            assert_eq!(
                snapshot.connection.detail,
                "网络已就绪，填写账号密码后即可连接"
            );
            assert_ne!(snapshot.adapter.mac, "--");
        } else {
            assert_eq!(
                snapshot.connection.detail,
                "没有找到可用的网络连接，请插好网线或连接校园 Wi-Fi 后刷新"
            );
            assert_eq!(snapshot.adapter.name, "未检测到物理网卡");
        }
    }

    #[test]
    fn applying_an_invalid_static_ipv4_reports_validation_without_elevation() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = match service.execute(Command::ApplyNetwork {
            ip: "not-an-address".into(),
            mask: "255.255.255.0".into(),
            gateway: "10.0.0.1".into(),
            dns: "1.1.1.1".into(),
        }) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("ApplyNetwork must return a snapshot"),
        };
        assert_eq!(
            snapshot.network_editor.message,
            "IPv4 地址「not-an-address」不是有效的 IPv4 地址"
        );
        assert!(!snapshot.network_editor.busy);
    }

    #[test]
    fn set_minimize_to_tray_applies_live() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = match service.execute(Command::SetMinimizeToTray { enabled: false }) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("SetMinimizeToTray must return a snapshot"),
        };
        assert!(!snapshot.settings.minimize_to_tray);
    }

    #[test]
    fn form_seed_merges_ini_and_remembered_preferences_like_the_old_window() {
        // Only drcom.ini knows the account: both fields come from it.
        let ini = ClientConfig {
            account: "ini-account".into(),
            password: "ini-password".into(),
            ..Default::default()
        };
        let service = service_with_preferences(None, Some(ini.clone()));
        let seed = service.form_seed();
        assert_eq!(seed.username, "ini-account");
        assert_eq!(seed.password.as_deref(), Some("ini-password"));
        assert!(!seed.auto_login);
        assert!(seed.auto_reconnect);

        // Preferences override the account and password.
        let prefs = Preferences {
            username: "saved-account".into(),
            password: "saved-password".into(),
            auto_login: true,
            auto_reconnect: false,
            minimize_to_tray: false,
            ..Default::default()
        };
        let service = service_with_preferences(Some(prefs), Some(ini.clone()));
        let seed = service.form_seed();
        assert_eq!(seed.username, "saved-account");
        assert_eq!(seed.password.as_deref(), Some("saved-password"));
        assert!(seed.auto_login);
        assert!(!seed.auto_reconnect);
        assert!(!seed.minimize_to_tray);
        assert_eq!(seed.config_status.as_deref(), Some("已记住你的账号"));

        // A cleared password wins over the drcom.ini password.
        let cleared = Preferences {
            username: "saved-account".into(),
            password_cleared: true,
            ..Default::default()
        };
        let service = service_with_preferences(Some(cleared), Some(ini));
        assert_eq!(service.form_seed().password.as_deref(), Some(""));
    }

    #[test]
    fn command_and_notification_json_tags_are_stable_for_ipc() {
        assert_eq!(
            serde_json::to_value(Command::Login {
                username: "u".into(),
                password: "p".into(),
                auto_reconnect: true,
            })
            .unwrap(),
            json!({"command": "login", "username": "u", "password": "p", "auto_reconnect": true})
        );
        assert_eq!(
            serde_json::to_value(Command::Logout).unwrap(),
            json!({"command": "logout"})
        );
        assert_eq!(
            serde_json::to_value(Command::DiagnosticsText).unwrap(),
            json!({"command": "diagnostics_text"})
        );
        assert_eq!(
            serde_json::to_value(Command::Probe {
                kind: ProbeKind::All
            })
            .unwrap(),
            json!({"command": "probe", "kind": "all"})
        );
        assert_eq!(
            serde_json::to_value(Notification::ExitReady).unwrap(),
            json!({"event": "exit_ready"})
        );
        assert_eq!(
            serde_json::to_value(Notification::HideToTray {
                note: "已最小化到托盘".into()
            })
            .unwrap(),
            json!({"event": "hide_to_tray", "note": "已最小化到托盘"})
        );
        assert_eq!(
            serde_json::to_value(ConnectionPhase::WaitingForNetwork).unwrap(),
            json!("waiting_for_network")
        );

        let service = service_with_preferences(Some(default_prefs()), None);
        let notification = Notification::State {
            snapshot: service.snapshot(),
        };
        let encoded = serde_json::to_string(&notification).unwrap();
        assert!(encoded.contains("\"event\":\"state\""));
        let decoded: Notification = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, notification);
    }

    #[test]
    fn probe_results_are_truncated_before_the_separator_in_the_snapshot() {
        // The probe threads are not started here: this pins the documented shape
        // of the display fields (the part before "｜") without touching the network.
        let shared = Shared::default();
        let snapshot = build_snapshot(&shared, &ClientConfig::default());
        assert_eq!(snapshot.probe.ipv4, "未检测");
        assert_eq!(snapshot.probe.ipv6, "未检测");
        assert_eq!(ipv6_display(&[]), "--");
        // And the failure card never borrows state from an earlier attempt.
        assert_eq!(snapshot.failure.message, "本次运行尚未发生连接问题");
    }

    #[test]
    fn a_tick_without_a_session_does_not_publish_anything() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();
        service.tick();
        assert!(received.lock().unwrap().is_empty());
    }

    #[test]
    fn hide_to_tray_is_notified_when_the_auto_hide_is_due() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();
        service.with_state(|shared| {
            shared.connected_since = Some(Instant::now());
            shared.online_duration = "0 秒".to_string();
            shared.connection_state = "已连接".to_string();
            shared.hide_at = Some(Instant::now());
        });
        service.tick();
        let received = received.lock().unwrap();
        assert!(
            received.iter().any(|notification| matches!(
                notification,
                Notification::HideToTray { note } if note == "登录成功，已在后台运行"
            )),
            "auto-hide must be a notification: {received:?}"
        );
        assert!(service.snapshot().connection.online);
        assert!(service.with_state(|shared| shared.hide_at.is_none()));
    }

    #[test]
    fn online_ticks_republish_the_duration_even_without_a_new_event() {
        let service = service_with_preferences(Some(default_prefs()), None);
        service.with_state(|shared| {
            shared.connected_since = Some(Instant::now());
            shared.connection_state = "已连接".to_string();
            shared.status_detail = "连接正常，正在保持在线".to_string();
        });
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();
        service.tick();
        let received = received.lock().unwrap();
        let last = received.last().expect("online ticks must publish");
        match last {
            Notification::State { snapshot } => {
                assert!(snapshot.connection.online);
                assert_eq!(snapshot.connection.online_duration, "0 秒");
            }
            other => panic!("expected a state notification, got {other:?}"),
        }
        assert_eq!(
            service.snapshot().connection.online_duration,
            "0 秒",
            "the snapshot and the pushed state must agree"
        );
    }

    #[test]
    fn shutdown_waits_for_the_network_editor_thread_before_exit_ready() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();
        // Pretend the elevated apply is in flight: the frontend must not exit
        // before that operation has finished.
        service.with_state(|shared| shared.editor.busy = true);
        service.execute(Command::Shutdown);
        assert_eq!(
            service.snapshot().connection.detail,
            "等待网络设置操作完成后退出…"
        );
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|notification| matches!(notification, Notification::ExitReady))
        );
        // This is what the apply thread does when it finishes.
        service.with_state(|shared| shared.editor.busy = false);
        service.maybe_emit_exit_ready();
        assert!(matches!(
            received.lock().unwrap().last(),
            Some(Notification::ExitReady)
        ));
    }

    #[test]
    fn saving_incomplete_automatic_login_preferences_is_rejected_before_writing() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snapshot = match service.execute(Command::SaveSettings {
            username: String::new(),
            password: String::new(),
            auto_login: true,
            auto_reconnect: true,
            autostart: false,
            minimize_to_tray: true,
            open_portal_on_login: false,
            disable_ipv6: false,
        }) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("SaveSettings must return a snapshot"),
        };
        assert_eq!(
            snapshot.settings.config_status.as_deref(),
            Some("保存未完成")
        );
        assert_eq!(snapshot.connection.detail, "缺少 account（账号）");
    }

    #[test]
    fn active_account_is_separate_from_the_form_and_absent_from_ipc() {
        let service = service_with_preferences(
            Some(Preferences {
                username: "saved-user".into(),
                password: "saved-password".into(),
                ..default_prefs()
            }),
            None,
        );
        service.with_state(|shared| shared.active_username = "active-user".into());
        service.on_event(SessionEvent::Phase(SessionPhase::Online));
        assert_eq!(service.active_username(), "active-user");
        assert_eq!(service.form_seed().username, "saved-user");
        assert_eq!(
            service.form_seed().password.as_deref(),
            Some("saved-password")
        );
        assert!(
            !serde_json::to_string(&service.snapshot())
                .unwrap()
                .contains("active-user")
        );
        service.finish(Ok(()), Duration::ZERO);
        assert!(service.active_username().is_empty());
    }

    #[test]
    fn portal_retry_requires_a_live_session_and_uses_its_account_with_auto_open_off() {
        let service = service_with_preferences(Some(default_prefs()), None);
        assert!(service.active_portal_url().is_none());
        let stop = Arc::new(AtomicBool::new(false));
        service.with_state(|shared| {
            shared.active_username = "live + &".into();
            shared.stop = Some(stop.clone());
        });
        assert!(service.active_portal_url().is_none());
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        service.on_event(SessionEvent::Phase(SessionPhase::Online));
        assert_eq!(
            service.active_portal_url(),
            Some(post_login_url("live + &"))
        );
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|item| matches!(item, Notification::OpenUrl { .. }))
        );
        stop.store(true, Ordering::Relaxed);
        assert!(service.active_portal_url().is_none());
    }

    #[test]
    fn open_portal_on_login_defaults_off_toggles_live_and_emits_open_url_once() {
        let service = service_with_preferences(Some(default_prefs()), None);
        assert!(!service.form_seed().open_portal_on_login);
        assert!(!service.snapshot().settings.open_portal_on_login);

        service.set_portal_consent(true).unwrap();
        // Live toggle on.
        let snapshot = match service.execute(Command::SetOpenPortalOnLogin { enabled: true }) {
            CommandOutcome::Snapshot(snapshot) => snapshot,
            CommandOutcome::Text(_) => panic!("SetOpenPortalOnLogin must return a snapshot"),
        };
        assert!(snapshot.settings.open_portal_on_login);
        assert!(service.form_seed().open_portal_on_login);

        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();

        service.with_state(|shared| {
            shared.active_username = "20230001".to_string();
        });
        service.on_event(SessionEvent::Phase(SessionPhase::Online));
        // Repeated Online or KeepAlive must not open the browser a second time.
        service.on_event(SessionEvent::Phase(SessionPhase::Online));
        service.on_event(SessionEvent::Phase(SessionPhase::KeepAlive));

        let open_urls: Vec<String> = received
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                Notification::OpenUrl { url } => Some(url.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            open_urls,
            vec!["http://login.jlu.edu.cn/notice.php?id=20230001"]
        );

        assert_eq!(
            post_login_url("  2023 0001&x=1 "),
            "http://login.jlu.edu.cn/notice.php?id=2023%200001%26x%3D1"
        );
    }

    #[test]
    fn arrears_rejection_sets_failure_flag_emits_alert_and_resets_on_other_failure() {
        use drcom_core::login_response::LoginFailure;

        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();

        // GBK `账号录入错误或欠费`
        let gbk_arrears = vec![
            0xd5, 0xcb, 0xba, 0xc5, 0xc2, 0xbc, 0xc8, 0xeb, 0xb4, 0xed, 0xce, 0xf3, 0xbb, 0xf2,
            0xc7, 0xb7, 0xb7, 0xd1,
        ];
        service.finish(
            Err(SessionError::Rejected(LoginFailure {
                code: 21,
                ip: None,
                mac: None,
                message: Some(gbk_arrears),
            })),
            Duration::from_millis(250),
        );

        let snap = service.snapshot();
        assert!(snap.failure.arrears);
        assert_eq!(snap.failure.code, "DRCOM-21");
        let alerts: Vec<(String, String)> = received
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                Notification::ArrearsAlert { message, pay_url } => {
                    Some((message.clone(), pay_url.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].1, PAY_URL);

        // Non-arrears failure must clear failure.arrears and not emit ArrearsAlert.
        received.lock().unwrap().clear();
        service.finish(
            Err(SessionError::Rejected(LoginFailure {
                code: 2,
                ip: None,
                mac: None,
                message: None,
            })),
            Duration::from_millis(120),
        );
        assert!(!service.snapshot().failure.arrears);
        assert_eq!(service.snapshot().failure.source, "认证服务器");
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|n| matches!(n, Notification::ArrearsAlert { .. }))
        );
    }

    #[test]
    fn preflight_diagnosis_populates_failure_source_for_input_and_config_errors() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let snap = match service.execute(Command::Login {
            username: " 20230001 ".into(),
            password: "secret".into(),
            auto_reconnect: false,
        }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("Login must return snapshot"),
        };
        assert!(!snap.connection.session_active);
        assert_eq!(snap.failure.source, "用户输入");
        assert_eq!(snap.failure.code, "INPUT-USERNAME-WHITESPACE");

        let cjk_long = "校园网".repeat(13); // 117 bytes > 36
        let snap = match service.execute(Command::Login {
            username: cjk_long,
            password: "secret".into(),
            auto_reconnect: false,
        }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("Login must return snapshot"),
        };
        assert_eq!(snap.failure.source, "用户输入");
        assert!(snap.failure.message.contains("117 字节"));
        assert!(snap.failure.message.contains("36 字节"));
    }

    #[test]
    fn disable_ipv6_defaults_off_and_rejects_when_session_active() {
        let service = service_with_preferences(Some(default_prefs()), None);
        assert!(!service.form_seed().disable_ipv6);
        assert!(!service.snapshot().settings.disable_ipv6);
        assert!(!service.snapshot().settings.ipv6_busy);

        service.with_state(|shared| {
            shared.stop = Some(Arc::new(AtomicBool::new(false)));
        });
        let snap = match service.execute(Command::SetDisableIpv6 { enabled: true }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("SetDisableIpv6 must return snapshot"),
        };
        assert!(!snap.settings.disable_ipv6);
        assert!(!snap.settings.ipv6_busy);
        if ipv6_control::is_supported() {
            assert_eq!(snap.connection.detail, "请先下线后再切换 IPv6 状态");
        }
    }

    #[test]
    fn import_self_service_fills_editor_emits_username_and_survives_settings_saves() {
        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();

        let sample = "电子信箱\ttestuser@mails.jlu.edu.cn\n\
                      网卡物理地址\tAA:BB:CC:DD:EE:FF\n\
                      帐户余额\t160\n\
                      IP地址\t10.0.0.9\n\
                      网关地址\t10.0.0.1\n\
                      子网掩码\t255.255.255.0\n\
                      首选DNS\t10.10.10.10\n\
                      备用DNS\t202.98.18.3\n";
        let (outcome, feedback) = service.execute_with_feedback(Command::ImportSelfService {
            raw_text: sample.to_string(),
            open_editor: true,
        });
        assert_eq!(
            feedback,
            CommandFeedback::SelfServiceImported {
                ip: true,
                mask: true,
                gateway: true,
                dns: true,
                save_error: None,
            }
        );
        let snap = match outcome {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("ImportSelfService must return snapshot"),
        };
        assert!(snap.network_editor.visible);
        if snap.network_editor.adapter_name.is_empty() {
            assert!(!snap.network_editor.message.contains("应用 IPv4 设置"));
        }
        assert_eq!(snap.network_editor.ip, "10.0.0.9");
        assert_eq!(snap.network_editor.mask, "255.255.255.0");
        assert_eq!(snap.network_editor.gateway, "10.0.0.1");
        assert_eq!(snap.network_editor.dns, "10.10.10.10");
        assert!(snap.balance.available);
        assert_eq!(snap.balance.estimated_yuan, 160);
        assert_eq!(snap.balance.status, 1);

        let notifications = received.lock().unwrap().clone();
        assert!(notifications.iter().any(|n| matches!(
            n,
            Notification::FillUsername { username } if username == "testuser"
        )));
        assert!(
            !notifications
                .iter()
                .any(|n| matches!(n, Notification::ArrearsAlert { .. }))
        );

        // SaveSettings and ClearSavedPassword must preserve balance & registered_mac.
        let saved = match service.execute(Command::SaveSettings {
            username: "testuser".into(),
            password: "secret".into(),
            auto_login: false,
            auto_reconnect: true,
            autostart: false,
            minimize_to_tray: true,
            open_portal_on_login: false,
            disable_ipv6: false,
        }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("SaveSettings must return snapshot"),
        };
        assert!(saved.balance.available);
        assert_eq!(saved.balance.estimated_yuan, 160);

        let cleared = match service.execute(Command::ClearSavedPassword {
            username: "testuser".into(),
            auto_reconnect: false,
            minimize_to_tray: true,
            open_portal_on_login: false,
            disable_ipv6: false,
        }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("ClearSavedPassword must return snapshot"),
        };
        assert!(cleared.balance.available);
        assert_eq!(cleared.balance.estimated_yuan, 160);
        assert_eq!(
            service.with_state(|s| s.registered_mac.clone()).as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );

        // Invalid import updates error message without wiping existing balance.
        let (outcome, feedback) = service.execute_with_feedback(Command::ImportSelfService {
            raw_text: "not valid self-service text".into(),
            open_editor: false,
        });
        let bad = match outcome {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("ImportSelfService must return snapshot"),
        };
        assert!(!bad.network_editor.message.is_empty());
        assert_eq!(bad.connection.detail, bad.network_editor.message);
        assert_eq!(feedback, CommandFeedback::Error(bad.connection.detail));
        assert!(bad.balance.available);
    }

    #[test]
    fn zero_balance_reminds_once_and_arrears_balance_reminds_every_login_without_duplicate() {
        use drcom_core::login_response::LoginFailure;

        let service = service_with_preferences(Some(default_prefs()), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();

        // Importing 0 balance fires ZeroOnce immediately, then never repeats on tick.
        let snap = match service.execute(Command::ImportSelfService {
            raw_text: "电子信箱\ttestuser@mails.jlu.edu.cn\n帐户余额\t0".into(),
            open_editor: false,
        }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("ImportSelfService must return snapshot"),
        };
        assert_eq!(snap.balance.status, 2);
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ArrearsAlert { .. }))
                .count(),
            1
        );
        received.lock().unwrap().clear();
        service.tick();
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|n| matches!(n, Notification::ArrearsAlert { .. }))
        );

        // Importing -20 balance fires EveryLoginArrears immediately and on every login click.
        let snap = match service.execute(Command::ImportSelfService {
            raw_text: "电子信箱\ttestuser@mails.jlu.edu.cn\n帐户余额\t-20".into(),
            open_editor: false,
        }) {
            CommandOutcome::Snapshot(s) => s,
            CommandOutcome::Text(_) => panic!("ImportSelfService must return snapshot"),
        };
        assert_eq!(snap.balance.status, 3);
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ArrearsAlert { .. }))
                .count(),
            1
        );

        // First login click triggers ArrearsAlert and suppresses duplicate server rejection modal.
        received.lock().unwrap().clear();
        service.execute(Command::Login {
            username: "testuser".into(),
            password: "secret".into(),
            auto_reconnect: false,
        });
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ArrearsAlert { .. }))
                .count(),
            1
        );
        service.finish(
            Err(SessionError::Rejected(LoginFailure {
                code: 5,
                ip: None,
                mac: None,
                message: None,
            })),
            Duration::from_millis(50),
        );
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ArrearsAlert { .. }))
                .count(),
            1,
            "server rejection for the same login click must not pop a second modal"
        );

        // Second login click clears the flag and alerts again.
        received.lock().unwrap().clear();
        service.execute(Command::Login {
            username: "testuser".into(),
            password: "secret".into(),
            auto_reconnect: false,
        });
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ArrearsAlert { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn tick_emits_zero_once_when_unreminded_zero_balance_is_loaded() {
        let (cur_y, cur_m) = event_log::local_year_month();
        let prefs = Preferences {
            username: "testuser".into(),
            profile_owner: Some("testuser".into()),
            balance: Some(BalanceRecord {
                base_balance: 0,
                recorded_year: cur_y,
                recorded_month: cur_m,
                zero_reminded: false,
            }),
            ..Default::default()
        };
        let service = service_with_preferences(Some(prefs), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        received.lock().unwrap().clear();

        service.tick();
        assert_eq!(
            received
                .lock()
                .unwrap()
                .iter()
                .filter(|n| matches!(n, Notification::ArrearsAlert { .. }))
                .count(),
            1
        );

        received.lock().unwrap().clear();
        service.tick();
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|n| matches!(n, Notification::ArrearsAlert { .. }))
        );
    }

    fn account_fixture() -> Preferences {
        Preferences {
            username: "alice".into(),
            password: "alice-secret".into(),
            auto_login: true,
            profile_owner: Some("alice".into()),
            registered_mac: Some("AA:BB:CC:DD:EE:FF".into()),
            balance: Some(BalanceRecord {
                base_balance: 160,
                recorded_year: 2026,
                recorded_month: 12,
                zero_reminded: false,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn editor_change_does_not_reuse_secrets_or_delete_saved_credentials() {
        let service = service_with_preferences(Some(account_fixture()), None);
        assert!(service.snapshot().balance.available);
        service.switch_account(" bob ".into());
        let seed = service.form_seed();
        assert_eq!(seed.username, "bob");
        assert!(seed.password.is_none() && !seed.auto_login);
        assert!(!service.snapshot().balance.available);
        assert!(service.state().registered_mac.is_none());
        assert!(matches!(
            service.save_account("bob".into(), String::new()).1,
            CommandFeedback::Error(_)
        ));
        service.save_preferences(false, true, false, true, false);
        assert_eq!(
            service.state().remembered.as_ref().unwrap().password,
            "alice-secret"
        );
        assert!(
            !serde_json::to_string(&service.snapshot())
                .unwrap()
                .contains("alice-secret")
        );
        service.switch_account("alice".into());
        assert!(service.snapshot().balance.available);
    }

    #[test]
    fn unowned_legacy_metadata_never_drives_reminders() {
        let mut prefs = account_fixture();
        prefs.profile_owner = None;
        let service = service_with_preferences(Some(prefs), None);
        assert!(!service.snapshot().balance.available);
        assert!(service.state().registered_mac.is_none());
        assert!(service.snapshot().balance.note.contains("重新同步"));
    }

    #[test]
    fn unidentified_metadata_needs_explicit_matching_owner_and_network_is_independent() {
        let service = service_with_preferences(Some(account_fixture()), None);
        let id = service.begin_import("clipboard").unwrap();
        let (_, feedback) = service.preview_import(id, "帐户余额\t320\nIP地址\t10.0.0.9".into());
        assert_eq!(feedback, CommandFeedback::None);
        assert!(
            service
                .snapshot()
                .import_preview
                .unwrap()
                .account_confirmation_required
        );
        for wrong in ["", "bob"] {
            assert!(matches!(
                service
                    .confirm_import(id, wrong.into(), true, false, true, true)
                    .1,
                CommandFeedback::Error(_)
            ));
        }
        assert_eq!(service.state().balance.as_ref().unwrap().base_balance, 160);
        let (snap, _) = service.confirm_import(id, String::new(), false, false, true, true);
        assert_eq!(snap.network_editor.ip, "10.0.0.9");
        assert_eq!(service.state().balance.as_ref().unwrap().base_balance, 160);
        let id = service.begin_import("file").unwrap();
        service.preview_import(id, "帐户余额\t320".into());
        service.confirm_import(id, "alice".into(), true, false, false, true);
        assert_eq!(service.state().balance.as_ref().unwrap().base_balance, 320);
        assert!(
            service
                .state()
                .remembered
                .as_ref()
                .unwrap()
                .imported_at
                .is_some()
        );
    }

    #[test]
    fn late_import_cannot_replace_new_task_or_changed_session() {
        let service = service_with_preferences(Some(account_fixture()), None);
        let first = service.begin_import("browser").unwrap();
        assert!(service.begin_import("file").is_err());
        service.cancel_import(first);
        let second = service.begin_import("file").unwrap();
        assert!(matches!(
            service.preview_import(first, "帐户余额\t10".into()).1,
            CommandFeedback::Error(_)
        ));
        assert_eq!(service.snapshot().import_preview.unwrap().task_id, second);
        service.with_state(|s| s.epoch += 1);
        assert!(matches!(
            service.preview_import(second, "帐户余额\t10".into()).1,
            CommandFeedback::Error(_)
        ));
        let third = service.begin_import("file").unwrap();
        service.preview_import(third, "电子信箱\tbob@mails.jlu.edu.cn".into());
        service.switch_account("carol".into());
        assert!(matches!(
            service
                .confirm_import(third, "bob".into(), true, true, true, true)
                .1,
            CommandFeedback::Error(_)
        ));
        assert_eq!(service.form_seed().username, "carol");
        assert!(service.snapshot().import_preview.is_none());
    }

    #[test]
    fn hidden_ticks_skip_duration_snapshots_but_daemon_ticks_still_publish() {
        let service = service_with_preferences(None, None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        service.with_state(|s| s.connected_since = Some(Instant::now()));
        received.lock().unwrap().clear();
        for _ in 0..600 {
            service.tick_gui(false);
        }
        assert!(received.lock().unwrap().is_empty());
        service.tick();
        service.tick_gui(true);
        assert_eq!(received.lock().unwrap().len(), 2);
    }

    #[test]
    fn expired_auto_login_is_discarded_even_during_the_page_probe() {
        let service = service_with_preferences(None, None);
        service.with_state(|s| {
            s.pending_auto = Some((account_fixture(), Instant::now() - Duration::from_secs(1)));
            s.page_probe_pending = true;
        });
        service.tick_gui(false);
        assert!(service.state().pending_auto.is_none());
        assert!(service.state().stop.is_none());
    }

    #[test]
    fn legacy_portal_preference_cannot_bypass_consent() {
        let mut prefs = account_fixture();
        prefs.open_portal_on_login = true;
        let service = service_with_preferences(Some(prefs), None);
        let (sink, received) = recording_sink();
        service.subscribe(sink);
        service.with_state(|s| s.active_username = "alice".into());
        service.on_event(SessionEvent::Phase(SessionPhase::Online));
        assert!(
            !received
                .lock()
                .unwrap()
                .iter()
                .any(|n| matches!(n, Notification::OpenUrl { .. }))
        );
    }

    #[test]
    fn partial_probe_never_refreshes_stale_groups_or_their_explanation() {
        let service = service_with_preferences(None, None);
        let report = || ProbeReport {
            state: ProbeState::Ok,
            summary: "成功".into(),
            detail: String::new(),
        };
        service.with_state(|s| {
            s.finish_probe(0, Some(report()), Some(report()), Some(report()));
            s.probe.detail = "旧诊断".into();
            s.last_probe = Some(Instant::now() - Duration::from_secs(301));
        });
        service.process_network_events();
        service.with_state(|s| {
            assert!(s.probe.checked_at.as_deref().unwrap().contains("已过期"));
            s.probe.busy = true;
            s.finish_probe(0, Some(report()), None, None);
            assert_eq!(s.probe.campus_state, 1);
            assert_eq!((s.probe.ipv4_state, s.probe.ipv6_state), (0, 0));
            assert_eq!(s.probe.ipv4, "未检测");
            assert_eq!(s.probe.ipv6, "未检测");
            assert!(s.probe.detail.is_empty());
            assert!(!s.probe.busy && s.last_probe.is_some());
            assert!(!s.probe.checked_at.as_deref().unwrap().contains("已过期"));
            s.finish_probe(0, None, Some(report()), Some(report()));
            assert_eq!(s.probe.campus_state, 0);
            assert_eq!(s.probe.campus, "未检测");
            assert_eq!((s.probe.ipv4_state, s.probe.ipv6_state), (1, 1));
            s.invalidate_probe();
            s.finish_probe(0, Some(report()), None, None);
            assert_eq!(s.probe, initial_probe());
        });
    }

    #[test]
    fn a_new_network_invalidates_the_inflight_probe_without_starving_refresh() {
        let service = service_with_preferences(None, None);
        let previous = service.with_state(|s| {
            s.probe.busy = true;
            s.probe_generation
        });
        service.network_changed();
        let first = service.state().network_change;
        service.network_changed();
        let s = service.state();
        assert_ne!(previous, s.probe_generation);
        assert_eq!(s.network_change, first);
        assert!(!s.probe.busy && s.probe.checked_at.is_none());
    }

    #[test]
    fn fee_rejection_overrides_the_matching_account_only() {
        let service = service_with_preferences(Some(account_fixture()), None);
        service.with_state(|s| {
            s.failed_account = Some("alice".into());
            s.failure.arrears = true;
        });
        assert_eq!(service.snapshot().balance.status, 4);
        service.switch_account("bob".into());
        assert!(!service.snapshot().balance.available);
    }

    #[test]
    fn changing_only_the_mac_does_not_refresh_a_stale_balance() {
        let mut prefs = account_fixture();
        prefs.imported_at = Some("2026-03-01".into());
        let service = service_with_preferences(Some(prefs), None);
        let task = service.begin_import("clipboard").unwrap();
        service.preview_import(task, "网卡物理地址\t12:34:56:78:9A:BC".into());
        let (_, feedback) = service.confirm_import(task, "alice".into(), false, true, false, false);
        assert!(matches!(
            feedback,
            CommandFeedback::SelfServiceImported { .. }
        ));
        assert_eq!(
            service
                .state()
                .remembered
                .as_ref()
                .unwrap()
                .imported_at
                .as_deref(),
            Some("2026-03-01")
        );
    }
}
