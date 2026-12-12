//! Glue between the Slint window and the application service.
//!
//! Everything that decides *what* the client is doing lives in `drcom-service`.
//! This module only mirrors its snapshots into the window and turns window
//! callbacks into commands; no session, preference or diagnostics logic is
//! duplicated here.
//!
//! Notifications arrive on the thread that caused the change, so they are
//! marshalled into Slint's event loop before touching a component. The window is
//! built on demand and released when it goes to the tray (see `main.rs`), which is
//! why the service — not the component — is the source of truth a rebuilt window
//! replays.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use drcom_core::event_log;
use drcom_service::{
    Command, CommandFeedback, CommandOutcome, ConnectionPhase, FormSeed, Notification, PAY_URL,
    ProbeKind, SELF_SERVICE_INFO_URL, Service, Snapshot,
};
use slint::ComponentHandle;

use crate::{AppTray, AppWindow, platform};

/// Shell tooltips clip a long string without any ellipsis, so the useful part has
/// to be the front of the note.
const TOOLTIP_NOTE_CHARS: usize = 48;

/// One-shot results that can arrive while the tray has no window.
#[derive(Default)]
struct PendingResults {
    username: Option<String>,
    notice: Option<String>,
}

#[derive(Clone)]
pub struct Backend {
    /// The frontend's whole application backend. Cheap to clone, safe to call
    /// from any thread, and the only thing that knows the session state.
    service: Arc<Service>,
    /// The window is created on demand and dropped again when the user closes it
    /// to the tray, so anything that outlives a single window — service
    /// notifications, the tray, the release timer — looks the window up here
    /// instead of capturing one. Slint keeps the render target for as long as the
    /// component exists, and that target is the largest single block this process
    /// commits.
    ui: Arc<Mutex<slint::Weak<AppWindow>>>,
    /// The tray icon is a separate Slint component, so the only way to keep its
    /// tooltip in step with the backend is to hold a handle to it here.
    tray: slint::Weak<AppTray>,
    /// Last note passed to `set_tray_tooltip`, used to skip redundant Win32
    /// `Shell_NotifyIconW` updates on 1-second ticks.
    last_tooltip: Arc<Mutex<Option<String>>>,
    /// Pending arrears alert (`(message, pay_url)`), shown immediately on a
    /// live window or replayed when a tray-hidden window is reopened.
    pending_arrears: Arc<Mutex<Option<(String, String)>>>,
    /// Set when the backend asked for the window to go to the tray. The event
    /// loop owns the component and therefore the release itself; a notification
    /// from a session thread can only record that the release is due.
    release_requested: Arc<AtomicBool>,
    /// Set when an urgent alert (such as arrears) needs a tray-hidden window
    /// to be opened and brought to the foreground.
    wake_requested: Arc<AtomicBool>,
    pending_results: Arc<Mutex<PendingResults>>,
    /// Only one browser, file or clipboard import may be active.
    import_busy: Arc<AtomicBool>,
    webview_cancel: Arc<AtomicBool>,
    webview_worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl Backend {
    /// Wires the service into the tray and the (yet to be built) window.
    pub fn new(tray: Option<&AppTray>, service: Service) -> Self {
        let backend = Self {
            service: Arc::new(service),
            ui: Arc::new(Mutex::new(slint::Weak::default())),
            tray: tray.map(|tray| tray.as_weak()).unwrap_or_default(),
            last_tooltip: Arc::new(Mutex::new(None)),
            pending_arrears: Arc::new(Mutex::new(None)),
            release_requested: Arc::new(AtomicBool::new(false)),
            wake_requested: Arc::new(AtomicBool::new(false)),
            pending_results: Arc::default(),
            import_busy: Arc::new(AtomicBool::new(false)),
            webview_worker: Arc::default(),
            webview_cancel: Arc::new(AtomicBool::new(false)),
        };
        backend.subscribe();
        backend
    }

    /// Every service notification is marshalled onto the Slint thread; the sink
    /// itself never touches a component.
    fn subscribe(&self) {
        // The service owns this callback. A strong handle would keep it alive.
        let service = Arc::downgrade(&self.service);
        let ui = Arc::clone(&self.ui);
        let tray = self.tray.clone();
        let last_tooltip = Arc::clone(&self.last_tooltip);
        let pending_arrears = Arc::clone(&self.pending_arrears);
        let release_requested = Arc::clone(&self.release_requested);
        let wake_requested = Arc::clone(&self.wake_requested);
        let pending_results = Arc::clone(&self.pending_results);
        let sink = Arc::new(move |notification: Notification| {
            let pending_results = Arc::clone(&pending_results);
            let service = service.clone();
            let ui = Arc::clone(&ui);
            let tray = tray.clone();
            let last_tooltip = Arc::clone(&last_tooltip);
            let pending_arrears = Arc::clone(&pending_arrears);
            let release_requested = Arc::clone(&release_requested);
            let wake_requested = Arc::clone(&wake_requested);
            let _ = slint::invoke_from_event_loop(move || match notification {
                Notification::State { snapshot } => {
                    if let Some(window) = upgrade(&ui) {
                        sync_session_username(&window, snapshot.connection.online, || {
                            service
                                .upgrade()
                                .map(|s| s.active_username())
                                .unwrap_or_default()
                        });
                        apply_snapshot(&window, &snapshot);
                    }
                    // The tray is the only visible part of the program while the
                    // window is in the tray, so the status line has to follow the
                    // service there too — including when no window exists at all.
                    if !snapshot.tooltip.is_empty() {
                        set_tray_tooltip_cached(&tray, &last_tooltip, &snapshot.tooltip);
                    }
                }
                Notification::HideToTray { note } => {
                    request_hide_to_tray(&ui, &tray, &last_tooltip, &release_requested, &note);
                }
                Notification::OpenUrl { url } => {
                    open_portal(url, ui, pending_results);
                }
                Notification::ArrearsAlert { message, pay_url } => {
                    set_mutex(&pending_arrears, Some((message.clone(), pay_url.clone())));
                    if let Some(window) = upgrade(&ui)
                        && window.window().is_visible()
                    {
                        apply_arrears_dialog(&window, &message, &pay_url);
                        window.window().set_minimized(false);
                        let _ = window.show();
                    } else {
                        wake_requested.store(true, Ordering::Relaxed);
                    }
                }
                Notification::FillUsername { username } => {
                    if let Some(window) = upgrade(&ui) {
                        apply_fill_username(&window, &username);
                    } else {
                        pending_results.lock().unwrap().username = Some(username);
                    }
                }
                Notification::ExitReady => {
                    let _ = slint::quit_event_loop();
                }
            });
        });
        self.service.subscribe(sink);
    }

    /// Publishes a freshly built window, replays the state it is supposed to
    /// show, and wires its callbacks. Called on every open, not just the first
    /// one: each open builds a new component, so the callbacks the previous one
    /// carried went away with it.
    pub fn bind(&self, window: &AppWindow) {
        self.publish(window);
        window.set_ui_font_family(platform::font_family().into());
        window.set_tray_available(platform::has_tray_ui(self.tray.upgrade().is_some()));
        window.set_self_service_busy(self.import_busy.load(Ordering::Acquire));

        // The form seed is the one source of a saved password, and it is applied
        // only here. State pushes must not overwrite what the user is typing.
        seed_form(window, &self.service.form_seed());
        let pending = std::mem::take(&mut *self.pending_results.lock().unwrap());
        if let Some(username) = pending.username {
            // Do not pair a just-imported account with another account's
            // remembered password when there was no live login form.
            if window.get_username().as_str() != username {
                window.set_password("".into());
                window.set_auto_login(false);
            }
            apply_fill_username(window, &username);
        }
        if let Some(message) = pending.notice {
            notify(window, &message);
        }
        let snapshot = self.service.snapshot();
        sync_session_username(window, snapshot.connection.online, || {
            self.service.active_username()
        });
        apply_snapshot(window, &snapshot);
        if let Some((message, pay_url)) = clone_mutex(&self.pending_arrears) {
            apply_arrears_dialog(window, &message, &pay_url);
        }
        self.attach_callbacks(window);
    }

    fn publish(&self, window: &AppWindow) {
        match self.ui.lock() {
            Ok(mut slot) => *slot = window.as_weak(),
            Err(poisoned) => *poisoned.into_inner() = window.as_weak(),
        }
    }

    /// The window currently on screen, if any. Running with no window at all is a
    /// normal state here: the process lives in the tray and only builds a window
    /// when the user asks for one.
    fn ui(&self) -> Option<AppWindow> {
        upgrade(&self.ui)
    }

    /// Takes the pending "send the window to the tray" request, if any. Whoever
    /// takes it is responsible for hiding and releasing the component.
    pub fn take_release_request(&self) -> bool {
        self.release_requested.swap(false, Ordering::Relaxed)
    }

    /// Takes the pending "wake and show window" request (e.g. for an arrears
    /// alert while hidden in the tray).
    pub fn take_wake_request(&self) -> bool {
        self.wake_requested.swap(false, Ordering::Relaxed)
    }

    /// Forgets a request that a rebuilt window has already satisfied.
    pub fn clear_release_request(&self) {
        self.release_requested.store(false, Ordering::Relaxed);
    }

    fn clear_pending_arrears(&self) {
        set_mutex(&self.pending_arrears, None);
    }

    /// Drops the handle so a window that is going away stops receiving writes.
    pub fn unbind(&self) {
        match self.ui.lock() {
            Ok(mut slot) => *slot = slint::Weak::default(),
            Err(poisoned) => *poisoned.into_inner() = slint::Weak::default(),
        }
    }

    /// One second of housekeeping. The duration refresh and the auto-hide after a
    /// login run inside the service; the event loop only has to keep the clock,
    /// then release the window it may have been asked to hide.
    pub fn tick(&self) {
        self.service.tick();
    }

    /// Handles the window's close button. Returns `true` when the window should
    /// merely be hidden, and `false` when the caller should start shutting down.
    ///
    /// This mirrors the C# client's `OnClosing`: with 关闭到托盘 on, closing hides
    /// the window; with it off, closing really exits. The option is read live from
    /// the checkbox rather than from the saved preferences, so it applies to the
    /// running session without a restart.
    pub fn close_to_tray(&self) -> bool {
        let minimize = self
            .ui()
            .map(|window| window.get_minimize_to_tray())
            .unwrap_or(true);
        // Apply the (unsaved) checkbox immediately, exactly like the old glue
        // did: the backend reports a login-hide based on this value.
        self.service
            .execute(Command::SetMinimizeToTray { enabled: minimize });
        if minimize {
            let note = if platform::has_tray_ui(self.tray.upgrade().is_some()) {
                "已最小化到托盘"
            } else {
                "已最小化到后台"
            };
            event_log::record(&format!("关闭窗口：{note}"));
            self.hide_to_tray(note);
        } else {
            event_log::record("关闭窗口：按设置直接退出");
        }
        minimize
    }

    /// Asks the service to log out and shut down. The event loop is not quit here:
    /// the service sends `Notification::ExitReady` once the logout packet (if any)
    /// has been sent, and the sink then quits the loop.
    pub fn quit(&self) {
        self.webview_cancel.store(true, Ordering::Release);
        self.service.execute(Command::Shutdown);
    }

    /// Called after the event loop has stopped. Wait for the private browser
    /// profile to be cleaned up before the process terminates.
    pub fn finish_webview(&self) {
        self.webview_cancel.store(true, Ordering::Release);
        let worker = self.webview_worker.lock().unwrap().take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }

    /// Sends the window to the tray and says so in the tooltip, which is the only
    /// part of the program still visible once the window is hidden.
    pub(crate) fn hide_to_tray(&self, note: &str) {
        request_hide_to_tray(
            &self.ui,
            &self.tray,
            &self.last_tooltip,
            &self.release_requested,
            note,
        );
    }

    fn notify(&self, text: &str) {
        if let Some(window) = self.ui() {
            notify(&window, text);
        } else {
            self.pending_results.lock().unwrap().notice = Some(text.into());
        }
    }

    fn start_import(&self, source: ImportSource) {
        if self.webview_cancel.load(Ordering::Acquire)
            || self.import_busy.swap(true, Ordering::AcqRel)
        {
            return;
        }
        if let Some(window) = self.ui() {
            window.set_self_service_busy(true);
        }
        if matches!(source, ImportSource::Browser) {
            self.notify("请登录自助服务平台，再点击「信息」自动导入。");
        }
        let backend = self.clone();
        let worker = std::thread::spawn(move || {
            let result = match source {
                ImportSource::Browser => crate::self_service_webview::fetch_via_webview(
                    SELF_SERVICE_INFO_URL,
                    &backend.webview_cancel,
                ),
                ImportSource::Clipboard => platform::paste().map(Some),
                ImportSource::File => platform::pick_self_service_file()
                    .map(|data| data.map(|bytes| drcom_core::self_service::decode_bytes(&bytes))),
            };
            if backend.webview_cancel.load(Ordering::Acquire) {
                return;
            }
            let _ = slint::invoke_from_event_loop(move || {
                backend.import_busy.store(false, Ordering::Release);
                if let Some(window) = backend.ui() {
                    window.set_self_service_busy(false);
                }
                if backend.webview_cancel.load(Ordering::Acquire) {
                    return;
                }
                match result {
                    Ok(Some(raw_text)) => backend.import_self_service(raw_text),
                    Ok(None) => backend.notify("已取消导入"),
                    Err(error) => {
                        let message = match source {
                            ImportSource::Browser => format!(
                                "自助导入失败：{error}。可改用「剪贴板导入」或「文件导入」。"
                            ),
                            ImportSource::Clipboard => format!("读取剪贴板失败：{error}"),
                            ImportSource::File => format!("读取文件失败：{error}"),
                        };
                        event_log::record(&message);
                        backend.notify(&message);
                    }
                }
            });
        });
        // A native file picker may stay open indefinitely. Only the browser
        // owns temporary profile data and participates in shutdown.
        if matches!(source, ImportSource::Browser) {
            set_mutex(&self.webview_worker, Some(worker));
        }
    }

    fn import_self_service(&self, raw_text: String) {
        self.execute_with_feedback(Command::ImportSelfService {
            raw_text,
            open_editor: true,
        });
    }

    fn execute_with_feedback(&self, command: Command) {
        let (CommandOutcome::Snapshot(snapshot), feedback) =
            self.service.execute_with_feedback(command)
        else {
            return;
        };
        if let Some(window) = self.ui() {
            apply_feedback(&window, &snapshot, feedback);
        } else if let CommandFeedback::Error(message)
        | CommandFeedback::SelfServiceImported {
            save_error: Some(message),
            ..
        } = feedback
        {
            self.notify(&message);
        }
    }

    /// Wires the window callbacks to service commands. Every callback runs on the
    /// Slint thread, which is the thread `Service::execute` is called on, as in
    /// the old in-process glue.
    fn attach_callbacks(&self, window: &AppWindow) {
        let connect = self.clone();
        window.on_connect_requested(move |username, password, auto_reconnect| {
            connect.clear_pending_arrears();
            if let Some(window) = connect.ui() {
                window.set_arrears_dialog_visible(false);
            }
            connect.service.execute(Command::Login {
                username: username.to_string(),
                password: password.to_string(),
                auto_reconnect,
            });
        });

        let disconnect = self.clone();
        window.on_disconnect_requested(move || {
            disconnect.service.execute(Command::Logout);
        });

        let quit = self.clone();
        window.on_quit_requested(move || quit.quit());

        let refresh = self.clone();
        window.on_refresh_requested(move || {
            if let CommandOutcome::Snapshot(snapshot) =
                refresh.service.execute(Command::RefreshAdapter)
            {
                refresh.notify(if snapshot.adapter.available {
                    "已刷新网络信息"
                } else {
                    &snapshot.connection.detail
                });
            }
        });

        let probe = self.clone();
        window.on_probe_requested(move |kind| {
            probe.service.execute(Command::Probe {
                kind: probe_kind(kind),
            });
        });

        let network = self.clone();
        window.on_network_settings_requested(move || {
            if drcom_core::static_ipv4::is_supported() {
                if let CommandOutcome::Snapshot(snapshot) =
                    network.service.execute(Command::OpenNetworkEditor)
                    && !snapshot.network_editor.visible
                {
                    network.notify(network_error(&snapshot, &snapshot.connection.detail));
                }
            } else if let Err(error) = platform::open_network_settings() {
                network.notify(&format!("无法打开网络设置：{error}"));
            }
        });

        let close_editor = self.clone();
        window.on_close_network_editor_requested(move || {
            close_editor.service.execute(Command::CloseNetworkEditor);
        });

        let browser = self.clone();
        window.on_import_webview_requested(move || browser.start_import(ImportSource::Browser));
        let clipboard = self.clone();
        window
            .on_import_clipboard_requested(move || clipboard.start_import(ImportSource::Clipboard));
        let file = self.clone();
        window.on_import_file_requested(move || file.start_import(ImportSource::File));

        let system = self.clone();
        window.on_system_network_requested(move || {
            if let Err(error) = platform::open_network_settings() {
                system.notify(&format!("无法打开网络设置：{error}"));
            }
        });

        let apply = self.clone();
        window.on_apply_network_requested(move |ip, mask, gateway, dns| {
            if let CommandOutcome::Snapshot(snapshot) =
                apply.service.execute(Command::ApplyNetwork {
                    ip: ip.to_string(),
                    mask: mask.to_string(),
                    gateway: gateway.to_string(),
                    dns: dns.to_string(),
                })
                && !snapshot.network_editor.busy
            {
                apply.notify(network_error(&snapshot, &snapshot.network_editor.message));
            }
        });

        let save = self.clone();
        window.on_save_requested(
            move |username,
                  password,
                  auto_login,
                  auto_reconnect,
                  autostart,
                  minimize_to_tray,
                  open_portal_on_login,
                  disable_ipv6| {
                save.execute_with_feedback(Command::SaveSettings {
                    username: username.to_string(),
                    password: password.to_string(),
                    auto_login,
                    auto_reconnect,
                    autostart,
                    minimize_to_tray,
                    open_portal_on_login,
                    disable_ipv6,
                });
            },
        );

        let clear = self.clone();
        window.on_clear_password_requested(move || {
            let Some(window) = clear.ui() else {
                return;
            };
            clear.execute_with_feedback(Command::ClearSavedPassword {
                username: window.get_username().trim().to_string(),
                auto_reconnect: window.get_auto_reconnect(),
                minimize_to_tray: window.get_minimize_to_tray(),
                open_portal_on_login: window.get_open_portal_on_login(),
                disable_ipv6: window.get_disable_ipv6(),
            });
        });

        let copy = self.clone();
        window.on_copy_requested(move || {
            if let CommandOutcome::Text(report) = copy.service.execute(Command::DiagnosticsText) {
                match platform::copy(&report) {
                    Ok(()) => copy.notify("诊断已复制（不包含账号密码）"),
                    Err(error) => copy.notify(&format!("复制失败：{error}")),
                }
            }
        });

        let export = self.clone();
        window.on_export_requested(move || {
            if let CommandOutcome::Text(report) = export.service.execute(Command::DiagnosticsText) {
                match platform::export(&report) {
                    Ok(path) => {
                        event_log::record(&format!("导出诊断文件：{}", path.display()));
                        export.notify(&format!("诊断已导出：{}", path.display()));
                    }
                    Err(error) => export.notify(&format!("导出诊断失败：{error}")),
                }
            }
        });

        let toggle = self.clone();
        window.on_minimize_to_tray_toggled(move |enabled| {
            toggle
                .service
                .execute(Command::SetMinimizeToTray { enabled });
        });

        let portal_toggle = self.clone();
        window.on_open_portal_on_login_toggled(move |enabled| {
            portal_toggle
                .service
                .execute(Command::SetOpenPortalOnLogin { enabled });
            portal_toggle.notify(if enabled {
                "下次登录成功时打开校园网之窗。保存设置后，下次启动也会沿用。"
            } else {
                "已关闭自动打开。保存设置后，下次启动也会沿用。"
            });
        });

        let portal = self.clone();
        window.on_open_portal_requested(move || {
            if let Some(url) = portal.service.active_portal_url() {
                open_portal(url, portal.ui.clone(), portal.pending_results.clone());
            } else {
                portal.notify("请先连接校园网");
            }
        });

        let ipv6_toggle = self.clone();
        window.on_disable_ipv6_toggled(move |enabled| {
            if let CommandOutcome::Snapshot(snapshot) = ipv6_toggle
                .service
                .execute(Command::SetDisableIpv6 { enabled })
                && let Some(window) = ipv6_toggle.ui()
            {
                apply_snapshot(&window, &snapshot);
                if !snapshot.settings.ipv6_busy && snapshot.settings.disable_ipv6 != enabled {
                    notify(
                        &window,
                        if snapshot.network_editor.busy {
                            "请等待 IPv4 设置完成"
                        } else {
                            &snapshot.connection.detail
                        },
                    );
                }
            }
        });

        let pay = self.clone();
        window.on_open_pay_url_requested(move || {
            let url = pay
                .ui()
                .map(|window| {
                    window.set_arrears_dialog_visible(false);
                    window.get_arrears_pay_url().to_string()
                })
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| PAY_URL.to_string());
            pay.clear_pending_arrears();
            if let Err(error) = platform::open_url(&url) {
                pay.notify(&format!("无法打开缴费页面：{error}"));
            }
        });

        let dismiss_arrears = self.clone();
        window.on_dismiss_arrears_dialog_requested(move || {
            dismiss_arrears.clear_pending_arrears();
            if let Some(window) = dismiss_arrears.ui() {
                window.set_arrears_dialog_visible(false);
            }
        });
    }
}

fn connection_phase_id(phase: ConnectionPhase) -> i32 {
    match phase {
        ConnectionPhase::Disconnected => 0,
        ConnectionPhase::Connecting => 1,
        ConnectionPhase::Connected => 2,
        ConnectionPhase::Reconnecting => 3,
        ConnectionPhase::Disconnecting => 4,
        ConnectionPhase::WaitingForNetwork => 5,
    }
}

/// The Slint probe callback still passes the old integer: 0 = campus only,
/// 1 = internet only, 2 = both.
fn probe_kind(kind: i32) -> ProbeKind {
    match kind {
        0 => ProbeKind::Campus,
        1 => ProbeKind::Internet,
        _ => ProbeKind::All,
    }
}

fn upgrade(ui: &Mutex<slint::Weak<AppWindow>>) -> Option<AppWindow> {
    match ui.lock() {
        Ok(slot) => slot.upgrade(),
        Err(poisoned) => poisoned.into_inner().upgrade(),
    }
}

#[derive(Clone, Copy)]
enum ImportSource {
    Browser,
    Clipboard,
    File,
}

fn open_portal(
    url: String,
    ui: Arc<Mutex<slint::Weak<AppWindow>>>,
    pending: Arc<Mutex<PendingResults>>,
) {
    std::thread::spawn(move || {
        if let Err(error) = platform::open_portal_window(&url) {
            let message = format!("无法打开校园网之窗：{error}");
            event_log::record(&message);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = upgrade(&ui) {
                    notify(&window, &message);
                } else {
                    pending.lock().unwrap().notice = Some(message);
                }
            });
        }
    });
}

fn set_mutex<T>(mutex: &Mutex<T>, value: T) {
    match mutex.lock() {
        Ok(mut guard) => *guard = value,
        Err(poisoned) => *poisoned.into_inner() = value,
    }
}

fn clone_mutex<T: Clone>(mutex: &Mutex<T>) -> T {
    match mutex.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn seed_form(window: &AppWindow, seed: &FormSeed) {
    if !seed.username.is_empty() {
        window.set_username(seed.username.as_str().into());
    }
    if let Some(password) = &seed.password {
        window.set_password(password.as_str().into());
    }
    window.set_auto_login(seed.auto_login);
    window.set_auto_reconnect(seed.auto_reconnect);
    window.set_minimize_to_tray(seed.minimize_to_tray);
    window.set_open_portal_on_login(seed.open_portal_on_login);
    window.set_disable_ipv6(seed.disable_ipv6);
    if let Some(enabled) = seed.start_with_windows {
        window.set_start_with_windows(enabled);
    }
    if let Some(status) = &seed.config_status {
        window.set_config_status(status.as_str().into());
    }
}

/// Keep action feedback independent of the connection status updated by ticks.
fn notify(window: &AppWindow, message: &str) {
    if !message.is_empty() {
        window.invoke_notify(message.into());
    }
}

fn network_error<'a>(snapshot: &Snapshot, detail: &'a str) -> &'a str {
    // A blocked network command returns an unchanged snapshot. Its previous
    // status may describe an entirely unrelated operation.
    if snapshot.connection.session_active {
        "请先下线后再修改网络设置"
    } else if snapshot.settings.ipv6_busy {
        "请等待 IPv6 设置完成"
    } else {
        detail
    }
}

fn apply_feedback(window: &AppWindow, snapshot: &Snapshot, feedback: CommandFeedback) {
    match feedback {
        CommandFeedback::SettingsSaved => {
            if let Some(enabled) = snapshot.settings.start_with_windows {
                window.set_start_with_windows(enabled);
            }
            notify(window, &snapshot.connection.detail);
        }
        CommandFeedback::PasswordCleared => {
            // Passwords are never in snapshots. Clear the draft only after
            // the credential store confirms that the operation succeeded.
            window.set_password("".into());
            window.set_auto_login(false);
            window.set_failure_details_expanded(false);
            if let Some(message) = &snapshot.settings.config_status {
                notify(window, message);
            }
        }
        CommandFeedback::SelfServiceImported {
            ip,
            mask,
            gateway,
            dns,
            save_error,
        } => {
            let editor = &snapshot.network_editor;
            if editor.visible
                && !editor.busy
                && !snapshot.connection.session_active
                && !snapshot.settings.ipv6_busy
            {
                if ip {
                    window.set_edit_ip(editor.ip.as_str().into());
                }
                if mask {
                    window.set_edit_mask(editor.mask.as_str().into());
                }
                if gateway {
                    window.set_edit_gateway(editor.gateway.as_str().into());
                }
                if dns {
                    window.set_edit_dns(editor.dns.as_str().into());
                }
                window.invoke_notify("".into());
            } else {
                notify(window, &snapshot.connection.detail);
            }
            if let Some(message) = save_error {
                notify(window, &message);
            }
        }
        CommandFeedback::Error(message) => notify(window, &message),
        CommandFeedback::None => {}
    }
}

/// Read the session account on login or window rebuild, never on duration ticks.
fn sync_session_username(window: &AppWindow, online: bool, read: impl FnOnce() -> String) {
    if online {
        if !window.get_online() || window.get_session_username().is_empty() {
            window.set_session_username(read().into());
        }
    } else if !window.get_session_username().is_empty() {
        window.set_session_username("".into());
    }
}

fn apply_fill_username(window: &AppWindow, username: &str) {
    set_str_if_changed(window.get_username(), username, |value| {
        window.set_username(value);
    });
}

fn apply_arrears_dialog(window: &AppWindow, message: &str, pay_url: &str) {
    set_str_if_changed(window.get_arrears_message(), message, |value| {
        window.set_arrears_message(value);
    });
    set_str_if_changed(window.get_arrears_pay_url(), pay_url, |value| {
        window.set_arrears_pay_url(value);
    });
    set_bool_if_changed(window.get_arrears_dialog_visible(), true, |value| {
        window.set_arrears_dialog_visible(value);
    });
}

fn set_str_if_changed(
    current: slint::SharedString,
    next: &str,
    apply: impl FnOnce(slint::SharedString),
) {
    if current.as_str() != next {
        apply(next.into());
    }
}

fn set_bool_if_changed(current: bool, next: bool, apply: impl FnOnce(bool)) {
    if current != next {
        apply(next);
    }
}

fn set_i32_if_changed(current: i32, next: i32, apply: impl FnOnce(i32)) {
    if current != next {
        apply(next);
    }
}

/// Mirrors a service snapshot into the window.
///
/// The login form belongs to the user: state pushes never overwrite username,
/// password, auto-login, auto-reconnect, 开机启动, 关闭到托盘, or 登录后打开网页.
/// These are seeded in [`Backend::bind`]. Everything else here is backend-owned
/// display state, diffed against current Slint properties to avoid redundant
/// invalidations on 1-second ticks.
fn apply_snapshot(window: &AppWindow, snapshot: &Snapshot) {
    let connection = &snapshot.connection;
    set_i32_if_changed(
        window.get_connection_phase(),
        connection_phase_id(connection.phase),
        |value| window.set_connection_phase(value),
    );
    set_str_if_changed(
        window.get_connection_state(),
        &connection.state_text,
        |value| window.set_connection_state(value),
    );
    set_str_if_changed(window.get_status_detail(), &connection.detail, |value| {
        window.set_status_detail(value);
    });
    set_bool_if_changed(window.get_online(), connection.online, |value| {
        window.set_online(value);
    });
    set_bool_if_changed(
        window.get_session_active(),
        connection.session_active,
        |value| window.set_session_active(value),
    );
    set_str_if_changed(
        window.get_duration(),
        &connection.online_duration,
        |value| window.set_duration(value),
    );

    let adapter = &snapshot.adapter;
    set_bool_if_changed(window.get_adapter_available(), adapter.available, |value| {
        window.set_adapter_available(value);
    });
    set_str_if_changed(window.get_adapter_name(), &adapter.name, |value| {
        window.set_adapter_name(value);
    });
    set_str_if_changed(window.get_ipv4_address(), &adapter.ipv4, |value| {
        window.set_ipv4_address(value);
    });
    set_str_if_changed(window.get_mac_address(), &adapter.mac, |value| {
        window.set_mac_address(value);
    });
    set_str_if_changed(window.get_gateway(), &adapter.gateway, |value| {
        window.set_gateway(value);
    });
    set_str_if_changed(window.get_dns(), &adapter.dns, |value| {
        window.set_dns(value);
    });
    set_str_if_changed(window.get_ipv6(), &adapter.ipv6, |value| {
        window.set_ipv6(value);
    });
    set_str_if_changed(
        window.get_mac_mismatch_warning(),
        &adapter.mac_mismatch_warning,
        |value| window.set_mac_mismatch_warning(value),
    );

    let balance = &snapshot.balance;
    set_bool_if_changed(window.get_balance_available(), balance.available, |value| {
        window.set_balance_available(value)
    });
    set_str_if_changed(window.get_balance_display(), &balance.display, |value| {
        window.set_balance_display(value);
    });
    set_str_if_changed(window.get_balance_note(), &balance.note, |value| {
        window.set_balance_note(value);
    });
    set_i32_if_changed(
        window.get_balance_status(),
        i32::from(balance.status),
        |value| window.set_balance_status(value),
    );

    let failure = &snapshot.failure;
    set_str_if_changed(window.get_last_failure(), &failure.message, |value| {
        window.set_last_failure(value);
    });
    set_str_if_changed(window.get_last_failure_source(), &failure.source, |value| {
        window.set_last_failure_source(value);
    });
    set_str_if_changed(window.get_last_failure_time(), &failure.time, |value| {
        window.set_last_failure_time(value);
    });
    set_str_if_changed(window.get_last_failure_stage(), &failure.stage, |value| {
        window.set_last_failure_stage(value);
    });
    set_str_if_changed(window.get_last_failure_code(), &failure.code, |value| {
        window.set_last_failure_code(value);
    });
    set_str_if_changed(
        window.get_last_failure_duration(),
        &failure.duration,
        |value| window.set_last_failure_duration(value),
    );
    set_str_if_changed(window.get_last_failure_retry(), &failure.retry, |value| {
        window.set_last_failure_retry(value);
    });
    set_bool_if_changed(window.get_failure_arrears(), failure.arrears, |value| {
        window.set_failure_arrears(value);
    });

    let probe = &snapshot.probe;
    set_bool_if_changed(window.get_probe_busy(), probe.busy, |value| {
        window.set_probe_busy(value);
    });
    set_str_if_changed(window.get_campus_result(), &probe.campus, |value| {
        window.set_campus_result(value);
    });
    set_str_if_changed(window.get_ipv4_result(), &probe.ipv4, |value| {
        window.set_ipv4_result(value);
    });
    set_str_if_changed(window.get_ipv6_result(), &probe.ipv6, |value| {
        window.set_ipv6_result(value);
    });
    set_i32_if_changed(
        window.get_campus_state(),
        i32::from(probe.campus_state),
        |value| window.set_campus_state(value),
    );
    set_i32_if_changed(
        window.get_ipv4_state(),
        i32::from(probe.ipv4_state),
        |value| window.set_ipv4_state(value),
    );
    set_i32_if_changed(
        window.get_ipv6_state(),
        i32::from(probe.ipv6_state),
        |value| window.set_ipv6_state(value),
    );
    set_str_if_changed(window.get_probe_detail(), &probe.detail, |value| {
        window.set_probe_detail(value);
    });

    let editor = &snapshot.network_editor;
    if window.get_network_busy() && !editor.busy {
        notify(window, &editor.message);
    }
    let reset = !window.get_network_editor_visible()
        || window.get_edit_adapter_name().as_str() != editor.adapter_name;
    set_bool_if_changed(
        window.get_network_editor_visible(),
        editor.visible,
        |value| window.set_network_editor_visible(value),
    );
    set_bool_if_changed(window.get_network_busy(), editor.busy, |value| {
        window.set_network_busy(value);
    });
    set_str_if_changed(
        window.get_edit_adapter_name(),
        &editor.adapter_name,
        |value| window.set_edit_adapter_name(value),
    );
    // Background probes and validation errors also publish snapshots. Only
    // re-seed fields actually changed by the backend (e.g. a partial import).
    if editor.visible {
        let mut seed = window.get_editor_seed();
        if reset || seed.ip.as_str() != editor.ip {
            seed.ip = editor.ip.as_str().into();
            window.set_edit_ip(seed.ip.clone());
        }
        if reset || seed.mask.as_str() != editor.mask {
            seed.mask = editor.mask.as_str().into();
            window.set_edit_mask(seed.mask.clone());
        }
        if reset || seed.gateway.as_str() != editor.gateway {
            seed.gateway = editor.gateway.as_str().into();
            window.set_edit_gateway(seed.gateway.clone());
        }
        if reset || seed.dns.as_str() != editor.dns {
            seed.dns = editor.dns.as_str().into();
            window.set_edit_dns(seed.dns.clone());
        }
        window.set_editor_seed(seed);
    }
    set_str_if_changed(window.get_network_message(), &editor.message, |value| {
        window.set_network_message(value);
    });

    set_str_if_changed(window.get_app_version(), &snapshot.app_version, |value| {
        window.set_app_version(value);
    });
    set_str_if_changed(
        window.get_campus_page_status(),
        &snapshot.campus_page,
        |value| window.set_campus_page_status(value),
    );

    // The autostart checkbox is a draft until SaveSettings succeeds.
    if let Some(status) = &snapshot.settings.config_status {
        set_str_if_changed(window.get_config_status(), status, |value| {
            window.set_config_status(value);
        });
    }
    if window.get_ipv6_busy() && !snapshot.settings.ipv6_busy {
        notify(window, &connection.detail);
    }
    set_bool_if_changed(
        window.get_ipv6_busy(),
        snapshot.settings.ipv6_busy,
        |value| window.set_ipv6_busy(value),
    );
    // Keep the user's in-flight switch position until the elevated operation
    // completes; once ipv6_busy clears, sync (or revert) from the backend.
    if !snapshot.settings.ipv6_busy {
        set_bool_if_changed(
            window.get_disable_ipv6(),
            snapshot.settings.disable_ipv6,
            |value| window.set_disable_ipv6(value),
        );
    }
}

/// Sets the tray tooltip, records the release request and hides the window.
/// Runs on the Slint thread.
fn request_hide_to_tray(
    ui: &Mutex<slint::Weak<AppWindow>>,
    tray: &slint::Weak<AppTray>,
    last_tooltip: &Mutex<Option<String>>,
    release_requested: &AtomicBool,
    note: &str,
) {
    set_tray_tooltip_cached(tray, last_tooltip, note);
    if !platform::can_release_window(tray.upgrade().is_some()) {
        if let Some(window) = upgrade(ui) {
            window.window().set_minimized(true);
        }
        return;
    }
    // Hiding alone leaves a window whose renderer still believes its buffer holds
    // a full frame; `main.rs` releases the component on the next timer tick (or
    // immediately on the next open) so the next window starts from a fresh render
    // target.
    release_requested.store(true, Ordering::Relaxed);
    if let Some(window) = upgrade(ui) {
        let _ = window.hide();
    }
}

fn set_tray_tooltip_cached(
    tray: &slint::Weak<AppTray>,
    last_tooltip: &Mutex<Option<String>>,
    note: &str,
) {
    let mut guard = match last_tooltip.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.as_deref() == Some(note) {
        return;
    }
    *guard = Some(note.to_string());
    drop(guard);
    set_tray_tooltip(tray, note);
}

fn set_tray_tooltip(tray: &slint::Weak<AppTray>, note: &str) {
    if let Some(tray) = tray.upgrade() {
        tray.set_tray_tooltip(tray_tooltip_text(note).into());
    }
}

/// The shell clips a tooltip without an ellipsis, so only the front of a long
/// note survives; keep the prefix out of the budget for the same reason the old
/// glue truncated before adding it.
fn tray_tooltip_text(note: &str) -> String {
    let note: String = note.chars().take(TOOLTIP_NOTE_CHARS).collect();
    format!("DrCom 校园网助手 - {note}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use drcom_service::ServiceOptions;

    #[test]
    fn connection_phase_ids_match_slint_contract() {
        assert_eq!(connection_phase_id(ConnectionPhase::Disconnected), 0);
        assert_eq!(connection_phase_id(ConnectionPhase::Connecting), 1);
        assert_eq!(connection_phase_id(ConnectionPhase::Connected), 2);
        assert_eq!(connection_phase_id(ConnectionPhase::Reconnecting), 3);
        assert_eq!(connection_phase_id(ConnectionPhase::Disconnecting), 4);
        assert_eq!(connection_phase_id(ConnectionPhase::WaitingForNetwork), 5);
    }

    #[test]
    fn probe_kinds_match_the_slint_callback_contract() {
        assert_eq!(probe_kind(0), ProbeKind::Campus);
        assert_eq!(probe_kind(1), ProbeKind::Internet);
        assert_eq!(probe_kind(2), ProbeKind::All);
        assert_eq!(probe_kind(99), ProbeKind::All);
    }

    #[test]
    fn tray_tooltip_keeps_the_prefix_and_only_the_front_of_a_long_note() {
        assert_eq!(tray_tooltip_text("已连接"), "DrCom 校园网助手 - 已连接");
        let long = "断".repeat(80);
        let text = tray_tooltip_text(&long);
        assert!(text.starts_with("DrCom 校园网助手 - "));
        let note = text.trim_start_matches("DrCom 校园网助手 - ");
        assert_eq!(note.chars().count(), TOOLTIP_NOTE_CHARS);
    }

    #[test]
    fn editor_preserves_drafts_on_status_updates_and_accepts_partial_imports() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.network_editor.visible = true;
        snapshot.network_editor.ip = "10.0.0.2".into();
        snapshot.network_editor.dns = "1.1.1.1".into();
        apply_snapshot(&window, &snapshot);
        window.set_edit_ip("10.0.0.8".into());
        window.set_edit_dns("8.8.8.8".into());
        snapshot.network_editor.message = "请检查网关".into();
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_edit_ip().as_str(), "10.0.0.8");
        assert_eq!(window.get_edit_dns().as_str(), "8.8.8.8");
        snapshot.network_editor.dns = "9.9.9.9".into();
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_edit_ip().as_str(), "10.0.0.8");
        assert_eq!(window.get_edit_dns().as_str(), "9.9.9.9");
        snapshot.network_editor.visible = false;
        apply_snapshot(&window, &snapshot);
        snapshot.network_editor.visible = true;
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_edit_ip().as_str(), "10.0.0.2");
    }

    #[test]
    fn explicit_import_restores_an_unchanged_seed_without_overwriting_other_drafts() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.network_editor.visible = true;
        snapshot.network_editor.ip = "10.0.0.2".into();
        apply_snapshot(&window, &snapshot);
        window.set_edit_ip("10.0.0.8".into());
        window.set_edit_dns("8.8.8.8".into());
        apply_feedback(
            &window,
            &snapshot,
            CommandFeedback::SelfServiceImported {
                ip: true,
                mask: false,
                gateway: false,
                dns: false,
                save_error: Some("导入后保存失败".into()),
            },
        );
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_edit_ip(), "10.0.0.2");
        assert_eq!(window.get_edit_dns(), "8.8.8.8");
        assert_eq!(window.get_notice(), "导入后保存失败");
    }

    #[test]
    fn hidden_browser_results_are_delivered_once_and_shutdown_waits_for_cleanup() {
        i_slint_backend_testing::init_no_event_loop();
        let backend = Backend::new(None, Service::new(ServiceOptions::for_test()));
        backend.pending_results.lock().unwrap().username = Some("imported".into());
        backend.notify("打开失败");
        let window = AppWindow::new().unwrap();
        backend.bind(&window);
        assert_eq!(window.get_username(), "imported");
        assert_eq!(window.get_notice(), "打开失败");
        let next = AppWindow::new().unwrap();
        backend.bind(&next);
        assert!(next.get_notice().is_empty());
        next.invoke_open_portal_requested();
        assert_eq!(next.get_notice(), "请先连接校园网");
        let cancelled = backend.webview_cancel.clone();
        let worker = std::thread::spawn(move || {
            while !cancelled.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        });
        set_mutex(&backend.webview_worker, Some(worker));
        backend.finish_webview();
        assert!(backend.webview_worker.lock().unwrap().is_none());
    }

    #[test]
    fn online_account_does_not_replace_credentials_when_reopening_the_window() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        window.set_username("saved-user".into());
        window.set_password("saved-password".into());
        sync_session_username(&window, true, || "active-user".into());
        window.set_online(true);
        sync_session_username(&window, true, || panic!("duration tick re-read account"));
        assert_eq!(window.get_session_username().as_str(), "active-user");
        sync_session_username(&window, false, || panic!("offline account read"));
        assert!(window.get_session_username().is_empty());
        assert_eq!(window.get_username().as_str(), "saved-user");
        assert_eq!(window.get_password().as_str(), "saved-password");
    }

    #[test]
    fn state_pushes_leave_the_login_form_alone() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().expect("headless Slint component");
        window.set_username("typed-user".into());
        window.set_password("typed-pass".into());
        window.set_auto_login(true);
        window.set_auto_reconnect(false);
        window.set_minimize_to_tray(false);
        window.set_open_portal_on_login(true);

        // The skeleton snapshot has different defaults; they must not land on the
        // form the user is editing.
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.failure.arrears = true;
        apply_snapshot(&window, &snapshot);

        assert_eq!(window.get_username().as_str(), "typed-user");
        assert_eq!(window.get_password().as_str(), "typed-pass");
        assert!(window.get_auto_login());
        assert!(!window.get_auto_reconnect());
        assert!(!window.get_minimize_to_tray());
        assert!(window.get_open_portal_on_login());
        assert!(window.get_failure_arrears());
        assert_eq!(window.get_connection_state().as_str(), "未连接");
    }

    #[test]
    fn autostart_draft_survives_ticks_and_failed_saves_until_success() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.settings.start_with_windows = Some(false);
        window.set_start_with_windows(true);
        apply_snapshot(&window, &snapshot);
        assert!(window.get_start_with_windows());

        snapshot.connection.detail = "网络已就绪".into();
        apply_feedback(
            &window,
            &snapshot,
            CommandFeedback::Error("开机启动设置失败".into()),
        );
        apply_snapshot(&window, &snapshot);
        assert!(window.get_start_with_windows());
        assert_eq!(window.get_notice().as_str(), "开机启动设置失败");

        snapshot.connection.detail = "设置已保存".into();
        apply_feedback(&window, &snapshot, CommandFeedback::SettingsSaved);
        assert!(!window.get_start_with_windows());
        assert_eq!(window.get_notice().as_str(), "设置已保存");
    }

    #[test]
    fn password_and_login_draft_are_cleared_only_after_success() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        window.set_password("draft".into());
        window.set_auto_login(true);
        apply_feedback(
            &window,
            &snapshot,
            CommandFeedback::Error("密钥环已锁定".into()),
        );
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_notice().as_str(), "密钥环已锁定");
        assert_eq!(window.get_password().as_str(), "draft");
        assert!(window.get_auto_login());

        snapshot.settings.config_status = Some("清除完成".into());
        apply_feedback(&window, &snapshot, CommandFeedback::PasswordCleared);
        assert_eq!(window.get_notice().as_str(), "清除完成");
        assert!(window.get_password().is_empty());
        assert!(!window.get_auto_login());
    }

    #[test]
    fn import_errors_reach_the_current_page_without_replacing_connection_status() {
        i_slint_backend_testing::init_no_event_loop();
        let backend = Backend::new(None, Service::new(ServiceOptions::for_test()));
        let window = AppWindow::new().unwrap();
        backend.bind(&window);
        backend.import_self_service(String::new());
        let mut snapshot = backend.service.snapshot();
        assert!(!snapshot.connection.detail.is_empty());
        assert_eq!(window.get_notice().as_str(), snapshot.connection.detail);

        snapshot.connection.detail = "网络已就绪".into();
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_status_detail().as_str(), "网络已就绪");
        assert_eq!(
            window.get_notice().as_str(),
            snapshot.network_editor.message
        );
    }

    #[test]
    fn network_completion_notices_do_not_replay_on_the_next_tick() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.network_editor.visible = true;
        snapshot.network_editor.busy = true;
        apply_snapshot(&window, &snapshot);
        assert!(window.get_notice().is_empty());
        snapshot.network_editor.busy = false;
        snapshot.network_editor.message = "IPv4 设置已应用".into();
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_notice().as_str(), "IPv4 设置已应用");
        notify(&window, "诊断已复制");
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_notice().as_str(), "诊断已复制");
    }

    #[test]
    fn seed_form_populates_disable_ipv6_and_open_portal_on_login() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().expect("headless Slint component");
        let seed = FormSeed {
            username: "stu01".to_string(),
            password: Some("pw".to_string()),
            auto_login: true,
            auto_reconnect: false,
            minimize_to_tray: false,
            open_portal_on_login: true,
            disable_ipv6: true,
            start_with_windows: Some(true),
            config_status: Some("已加载".to_string()),
        };

        seed_form(&window, &seed);
        assert_eq!(window.get_username().as_str(), "stu01");
        assert_eq!(window.get_password().as_str(), "pw");
        assert!(window.get_open_portal_on_login());
        assert!(window.get_disable_ipv6());
        assert!(window.get_start_with_windows());
        assert_eq!(window.get_config_status().as_str(), "已加载");
    }

    #[test]
    fn apply_snapshot_syncs_probe_states_failure_source_and_ipv6_revert() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().expect("headless Slint component");
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.failure.source = "网卡配置".to_string();
        snapshot.probe.campus_state = 1;
        snapshot.probe.ipv4_state = 2;
        snapshot.probe.ipv6_state = 4;
        snapshot.probe.detail = "已禁用 IPv6；IPv4 被网关拦截".to_string();

        // While ipv6_busy is true, keep the optimistic toggle state in the UI.
        window.set_disable_ipv6(true);
        snapshot.settings.ipv6_busy = true;
        snapshot.settings.disable_ipv6 = false;
        apply_snapshot(&window, &snapshot);

        assert_eq!(window.get_last_failure_source().as_str(), "网卡配置");
        assert_eq!(window.get_campus_state(), 1);
        assert_eq!(window.get_ipv4_state(), 2);
        assert_eq!(window.get_ipv6_state(), 4);
        assert_eq!(
            window.get_probe_detail().as_str(),
            "已禁用 IPv6；IPv4 被网关拦截"
        );
        assert!(window.get_ipv6_busy());
        assert!(window.get_disable_ipv6());

        // When the elevated call cancels/fails, ipv6_busy clears and UI reverts.
        snapshot.settings.ipv6_busy = false;
        snapshot.settings.disable_ipv6 = false;
        snapshot.connection.detail = "禁用 IPv6 失败：已取消".into();
        apply_snapshot(&window, &snapshot);

        assert!(!window.get_ipv6_busy());
        assert!(!window.get_disable_ipv6());
        assert_eq!(window.get_notice().as_str(), "禁用 IPv6 失败：已取消");
        notify(&window, "诊断已复制");
        apply_snapshot(&window, &snapshot);
        assert_eq!(window.get_notice().as_str(), "诊断已复制");
    }

    #[test]
    fn disable_ipv6_callback_reverts_when_session_is_active() {
        i_slint_backend_testing::init_no_event_loop();
        let service = Service::new(ServiceOptions::for_test());
        let backend = Backend::new(None, service.clone());
        let window = AppWindow::new().expect("headless Slint component");
        backend.bind(&window);

        let _ = service.execute(Command::Login {
            username: "stu01".to_string(),
            password: "secret".to_string(),
            auto_reconnect: false,
        });
        window.set_disable_ipv6(true);
        window.invoke_disable_ipv6_toggled(true);

        assert!(!window.get_disable_ipv6());
        assert!(!window.get_ipv6_busy());
        assert!(!window.get_notice().is_empty());
        let _ = service.execute(Command::Shutdown);
    }

    #[test]
    fn arrears_dialog_helper_populates_and_shows_modal() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().expect("headless Slint component");
        assert!(!window.get_arrears_dialog_visible());

        apply_arrears_dialog(&window, "当前账号已欠费停机（错误码 5）。", PAY_URL);
        assert!(window.get_arrears_dialog_visible());
        assert_eq!(
            window.get_arrears_message().as_str(),
            "当前账号已欠费停机（错误码 5）。"
        );
        assert_eq!(window.get_arrears_pay_url().as_str(), PAY_URL);
    }

    #[test]
    fn apply_snapshot_syncs_balance_and_mac_mismatch_warning() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().expect("headless Slint component");
        let mut snapshot = Service::new(ServiceOptions::for_test()).snapshot();
        snapshot.balance.available = true;
        snapshot.balance.estimated_yuan = 80;
        snapshot.balance.display = "预计余额 80 元".to_string();
        snapshot.balance.note = "记录于 2026-10（100 元），按每月 20 元估算".to_string();
        snapshot.balance.status = 1;
        snapshot.adapter.mac_mismatch_warning =
            "当前网卡 MAC（AA:BB:CC:DD:EE:FF）与自助平台登记 MAC（11:22:33:44:55:66）不一致"
                .to_string();

        apply_snapshot(&window, &snapshot);

        assert!(window.get_balance_available());
        assert_eq!(window.get_balance_display().as_str(), "预计余额 80 元");
        assert_eq!(
            window.get_balance_note().as_str(),
            "记录于 2026-10（100 元），按每月 20 元估算"
        );
        assert_eq!(window.get_balance_status(), 1);
        assert_eq!(
            window.get_mac_mismatch_warning().as_str(),
            "当前网卡 MAC（AA:BB:CC:DD:EE:FF）与自助平台登记 MAC（11:22:33:44:55:66）不一致"
        );
    }

    #[test]
    fn fill_username_updates_username_without_touching_password() {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().expect("headless Slint component");
        window.set_username("old-user".into());
        window.set_password("existing-secret".into());

        apply_fill_username(&window, "synthetic-user");

        assert_eq!(window.get_username().as_str(), "synthetic-user");
        assert_eq!(window.get_password().as_str(), "existing-secret");
    }

    #[test]
    fn bind_syncs_self_service_busy_and_quit_sets_cancel() {
        i_slint_backend_testing::init_no_event_loop();
        let service = Service::new(ServiceOptions::for_test());
        let backend = Backend::new(None, service);
        let window = AppWindow::new().expect("headless Slint component");

        backend.import_busy.store(true, Ordering::Release);
        backend.bind(&window);
        assert!(window.get_self_service_busy());

        backend.import_busy.store(false, Ordering::Release);
        backend.bind(&window);
        assert!(!window.get_self_service_busy());

        window.invoke_quit_requested();
        assert!(backend.webview_cancel.load(Ordering::Acquire));
    }
}
