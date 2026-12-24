//! One controller survives window destruction. Only the event loop mutates the
//! view, and each accepted job owns a fresh cancellation token.
use crate::AppWindow;
use drcom_service::{Service, UpdateView};
use drcom_update::{Candidate, Download, InstallKind, Settings, UpdateClient};
use slint::ComponentHandle;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};

#[derive(Clone)]
pub struct Updater(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    window: slint::Weak<AppWindow>,
    service: Weak<Service>,
    dir: Option<PathBuf>,
    settings: Settings,
    kinds: Vec<InstallKind>,
    selected: Option<InstallKind>,
    prompted: String,
    online: bool,
    due: Option<Instant>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    automatic: bool,
    closing: bool,
    handoff: Option<(UpdateClient, Download)>,
    candidate: Option<Candidate>,
    package: Option<Download>,
    phase: i32,
    dialog: bool,
    progress: u8,
    message: String,
    details: String,
}

enum Job {
    Cache,
    Check(bool),
    Download(Box<Candidate>),
    Install(Box<Download>),
}

enum Outcome {
    Cache(Option<InstallKind>, Option<Download>),
    Release(Option<Candidate>),
    Ready(Download),
    Install(UpdateClient, Download),
}

impl State {
    fn client(&self) -> Result<UpdateClient, String> {
        UpdateClient::new(
            self.dir.clone().ok_or("无法访问更新目录")?,
            self.settings.clone(),
        )
    }

    fn schedule(&mut self) {
        self.due = if self.online && self.settings.auto_check {
            self.client()
                .ok()
                .and_then(|c| c.auto_delay())
                .map(|delay| Instant::now() + delay)
        } else {
            None
        };
    }

    fn publish(&self) {
        if let Some(w) = self.window.upgrade() {
            w.set_update_status(self.message.as_str().into());
            w.set_update_details(self.details.as_str().into());
            w.set_update_progress(self.progress.into());
            w.set_update_phase(self.phase);
            w.set_update_dialog_visible(self.dialog);
            if self.phase == 2 {
                let index = self
                    .selected
                    .and_then(|kind| self.kinds.iter().position(|k| *k == kind));
                w.set_update_kind(index.map_or(-1, |i| i as i32));
            }
        }
        if let Some(service) = self.service.upgrade() {
            let candidate = self.candidate.as_ref();
            service.set_update_view(UpdateView {
                phase: [
                    "idle",
                    "checking",
                    "available",
                    "downloading",
                    "verified",
                    "error",
                ][self.phase as usize]
                    .into(),
                current_version: env!("CARGO_PKG_VERSION").into(),
                available_version: candidate.map(|c| c.version.clone()).unwrap_or_default(),
                source: self
                    .package
                    .as_ref()
                    .map(|p| p.source.clone())
                    .or_else(|| candidate.map(|c| c.source.clone()))
                    .unwrap_or_default(),
                message: self.message.clone(),
                progress_percent: self.progress,
                package_verified: self.phase == 4,
                install_ready: self.phase == 4,
            });
        }
    }
    fn show_release(&mut self, c: Candidate, automatic: bool) {
        self.dialog = !automatic || self.prompted != c.version;
        self.prompted.clone_from(&c.version);
        self.phase = 2;
        self.message = format!(
            "v{} → v{}  ·  GitHub 稳定版",
            env!("CARGO_PKG_VERSION"),
            c.version
        );
        self.details = format!(
            "{}  ·  {:.1} MiB  ·  {}\n{}",
            c.kind.label(),
            c.size as f64 / 1048576.0,
            c.source,
            c.notes.chars().take(600).collect::<String>()
        );
        self.candidate = Some(c);
        self.package = None;
    }
    fn ready(&mut self, package: Download, dialog: bool) {
        self.phase = 4;
        self.progress = 100;
        self.dialog = dialog;
        self.message = format!("v{} 已通过大小和 SHA256 校验", package.candidate.version);
        self.details = format!(
            "SHA-256 · 已匹配\n{}\n\n{}  ·  {}\n{}  ·  {:.1} MiB",
            package.verified_sha256(),
            package.candidate.kind.label(),
            package.source,
            package.candidate.filename,
            package.candidate.size as f64 / 1048576.0,
        );
        if matches!(
            package.candidate.kind,
            InstallKind::Portable | InstallKind::TarGz | InstallKind::AppTarGz
        ) {
            self.details
                .push_str("\n退出后会打开下载目录，请解压到新目录并替换原应用。");
        }
        self.candidate = Some(package.candidate.clone());
        self.package = Some(package);
    }
}

impl Updater {
    pub fn new() -> Self {
        let dir = drcom_core::preferences::data_directory().ok();
        let settings = dir
            .as_deref()
            .ok_or_else(|| "无法访问更新目录".to_string())
            .and_then(Settings::load);
        let message = settings.as_ref().err().cloned().unwrap_or_default();
        let settings = settings.unwrap_or_else(|_| Settings {
            auto_check: false,
            ..Settings::default()
        });
        let this = Self(Arc::new(Mutex::new(State {
            dir,
            settings,
            message,
            kinds: InstallKind::available(),
            ..Default::default()
        })));
        this.start(Job::Cache);
        this
    }

    pub fn bind(&self, window: &AppWindow, service: &Arc<Service>) {
        {
            let mut s = self.0.lock().unwrap();
            s.window = window.as_weak();
            s.service = Arc::downgrade(service);
            window.set_update_auto(s.settings.auto_check);
            window.set_update_fallback(s.settings.mirrors_enabled);
            window.set_update_mirror(s.settings.mirror.as_str().into());
            let labels = s
                .kinds
                .iter()
                .map(|k| slint::SharedString::from(k.label()))
                .collect::<Vec<_>>();
            window.set_update_kinds(slint::ModelRc::new(slint::VecModel::from(labels)));
            s.publish();
        }
        let this = self.clone();
        window.on_save_update_settings(move || this.save_settings());
        let this = self.clone();
        window.on_check_update(move || this.start(Job::Check(false)));
        let this = self.clone();
        window.on_download_update(move || {
            let candidate = {
                let mut s = this.0.lock().unwrap();
                let Some(w) = s.window.upgrade() else { return };
                let Some(kind) = s.kinds.get(w.get_update_kind() as usize).copied() else {
                    return;
                };
                s.selected = Some(kind);
                s.candidate.clone()
            };
            if let Some(c) = candidate {
                this.start(Job::Download(Box::new(c)));
            }
        });
        let this = self.clone();
        window.on_install_update(move || {
            let package = this.0.lock().unwrap().package.clone();
            if let Some(p) = package {
                this.start(Job::Install(Box::new(p)));
            }
        });
        let this = self.clone();
        window.on_cancel_update(move || this.cancel());
        let this = self.clone();
        window.on_dismiss_update(move || {
            let mut s = this.0.lock().unwrap();
            s.dialog = false;
            s.publish();
        });
    }

    fn save_settings(&self) {
        let mut s = self.0.lock().unwrap();
        let Some(w) = s.window.upgrade() else { return };
        let settings = Settings {
            auto_check: w.get_update_auto(),
            mirrors_enabled: w.get_update_fallback(),
            mirror: w.get_update_mirror().trim().into(),
        };
        let result = s
            .dir
            .as_deref()
            .ok_or_else(|| "无法访问更新目录".to_string())
            .and_then(|d| settings.save(d));
        if let Err(e) = result {
            w.set_update_auto(s.settings.auto_check);
            w.set_update_fallback(s.settings.mirrors_enabled);
            w.set_update_mirror(s.settings.mirror.as_str().into());
            w.invoke_notify(e.into());
            return;
        }
        if s.automatic && !settings.auto_check {
            s.cancel.store(true, Ordering::Release);
        }
        s.settings = settings;
        s.schedule();
        w.invoke_notify("更新设置已保存".into());
    }

    pub fn tick(&self, online: bool) {
        {
            let mut s = self.0.lock().unwrap();
            if s.online != online {
                s.online = online;
                s.schedule();
            }
            if s.closing
                || s.worker.is_some()
                || s.dialog
                || s.due.is_none_or(|due| Instant::now() < due)
            {
                return;
            }
        }
        self.start(Job::Check(true));
    }

    fn start(&self, job: Job) {
        let mut s = self.0.lock().unwrap();
        let automatic = matches!(job, Job::Check(true));
        if s.closing || s.worker.is_some() || (automatic && !s.settings.auto_check) {
            return;
        }
        let cache = matches!(job, Job::Cache);
        let check = matches!(job, Job::Check(_));
        let kinds = s.kinds.clone();
        let selected = s.selected;
        let client = s.client();
        let cancel = Arc::new(AtomicBool::new(false));
        s.cancel = cancel.clone();
        s.automatic = automatic;
        if !cache {
            s.dialog = !automatic;
            s.progress = 0;
            s.phase = if matches!(job, Job::Download(_)) {
                3
            } else {
                1
            };
            s.message = match job {
                Job::Install(_) => "正在重新校验安装包",
                Job::Download(_) => "正在下载更新",
                _ => "正在检查更新",
            }
            .into();
            s.details.clear();
            s.publish();
        }
        let this = self.clone();
        s.worker = Some(std::thread::spawn(move || {
            let result = client.and_then(|client| {
                let kind = selected
                    .or_else(|| kinds.first().copied())
                    .ok_or("当前平台无可用更新包")?;
                match job {
                    Job::Cache => {
                        let detected = InstallKind::detect();
                        for k in detected.map_or(kinds, |k| vec![k]) {
                            if let Some(p) = client.cached(k)? {
                                return Ok(Outcome::Cache(Some(k), Some(p)));
                            }
                        }
                        Ok(Outcome::Cache(detected, None))
                    }
                    Job::Check(_) => {
                        let result = client.check(kind, &cancel);
                        if !cancel.load(Ordering::Acquire) {
                            client.record_attempt(result.is_ok())?;
                        }
                        // A pending package must not suppress future version checks.
                        // Reuse it only after a fresh check and local verification.
                        if let Ok(Some(candidate)) = &result
                            && let Ok(Some(mut p)) = client.cached(kind)
                            && p.candidate.filename == candidate.filename
                        {
                            p.candidate = candidate.clone();
                            client.verify_download(&p)?;
                            return Ok(Outcome::Ready(p));
                        }
                        result.map(Outcome::Release)
                    }
                    Job::Download(c) => {
                        // A different package needs its own verified size and consent.
                        if c.kind != kind {
                            return client.check(kind, &cancel).map(Outcome::Release);
                        }
                        let mut last = None;
                        client
                            .download(&c, &cancel, |done, total, source| {
                                let percent = done
                                    .saturating_mul(100)
                                    .checked_div(total)
                                    .unwrap_or(0)
                                    .min(100) as u8;
                                if last == Some(percent) && done != 0 {
                                    return;
                                }
                                last = Some(percent);
                                let ui = this.clone();
                                let source = source.to_owned();
                                let _ = slint::invoke_from_event_loop(move || {
                                    let mut s = ui.0.lock().unwrap();
                                    if s.phase == 3 && !s.cancel.load(Ordering::Acquire) {
                                        s.progress = percent;
                                        s.message = format!("正在下载 {percent}%  ·  {source}");
                                        if let Some(w) = s.window.upgrade() {
                                            w.set_update_progress(percent.into());
                                            w.set_update_status(s.message.as_str().into());
                                        }
                                    }
                                });
                            })
                            .map(Outcome::Ready)
                    }
                    Job::Install(p) => {
                        let verified = client.prepare_install(*p, &cancel)?;
                        Ok(Outcome::Install(client, verified))
                    }
                }
            });
            let _ = slint::invoke_from_event_loop(move || this.complete(result, check, cache));
        }));
    }

    fn complete(&self, result: Result<Outcome, String>, check: bool, cache: bool) {
        let mut s = self.0.lock().unwrap();
        s.worker.take();
        let automatic = std::mem::take(&mut s.automatic);
        if s.closing {
            return;
        }
        if check {
            s.schedule();
        }
        if s.cancel.load(Ordering::Acquire) {
            s.dialog = false;
            if let Some(p) = s.package.clone() {
                s.ready(p, false);
            } else {
                s.phase = 0;
                s.message = "更新已取消".into();
            }
        } else {
            match result {
                Ok(Outcome::Cache(selected, package)) => {
                    s.selected = selected;
                    if let Some(p) = package {
                        s.ready(p, false);
                    }
                }
                Ok(Outcome::Release(Some(c))) => s.show_release(c, automatic),
                Ok(Outcome::Release(None)) => {
                    s.phase = 0;
                    s.message = "当前已是最新稳定版本".into();
                    s.candidate = None;
                    s.package = None;
                }
                Ok(Outcome::Ready(p)) => s.ready(p, !automatic),
                Ok(Outcome::Install(client, p)) => {
                    if let Some(window) = s.window.upgrade() {
                        s.handoff = Some((client, p));
                        drop(s);
                        window.invoke_quit_requested();
                        return;
                    }
                    s.ready(p, false);
                }
                Err(_) if automatic && s.package.is_some() => {
                    if let Some(p) = s.package.clone() {
                        s.ready(p, false);
                    }
                }
                Err(e) => {
                    s.phase = 5;
                    s.package = None;
                    s.candidate = None;
                    s.message = e;
                    s.dialog = !automatic && !cache;
                    s.details = if check {
                        "检查更新未完成。请确认可以访问 GitHub，再点击「重试」。"
                    } else {
                        "未通过校验的文件不会启动。可稍后重试。"
                    }
                    .into();
                }
            }
        }
        s.publish();
    }

    pub fn cancel(&self) {
        let mut s = self.0.lock().unwrap();
        s.cancel.store(true, Ordering::Release);
        s.dialog = false;
        s.message = "正在取消更新".into();
        s.publish();
    }

    pub fn cancel_for_shutdown(&self) {
        let mut s = self.0.lock().unwrap();
        s.closing = true;
        s.cancel.store(true, Ordering::Release);
    }

    pub fn finish(&self) {
        self.cancel_for_shutdown();
        let (worker, handoff) = {
            let mut s = self.0.lock().unwrap();
            (s.worker.take(), s.handoff.take())
        };
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        if let Some((client, p)) = handoff
            && let Err(error) = client.launch(&p)
        {
            eprintln!("启动安装程序失败，{error}");
            drcom_core::event_log::record("更新安装未启动，请重新打开客户端检查更新");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_check_only_runs_after_a_connected_delay_and_respects_opt_out() {
        let dir = tempfile::tempdir().unwrap();
        let updater = Updater(Arc::new(Mutex::new(State {
            dir: Some(dir.path().to_owned()),
            ..Default::default()
        })));
        updater.tick(false);
        assert!(updater.0.lock().unwrap().due.is_none());
        let connected = Instant::now();
        updater.tick(true);
        let due = updater.0.lock().unwrap().due.unwrap();
        assert!(due >= connected + std::time::Duration::from_secs(30));
        updater.tick(true);
        assert_eq!(updater.0.lock().unwrap().due, Some(due));
        updater.tick(false);
        updater.0.lock().unwrap().settings.auto_check = false;
        updater.tick(true);
        let s = updater.0.lock().unwrap();
        assert!(s.due.is_none() && s.worker.is_none());
    }

    #[test]
    fn dismissal_and_cancellation_never_request_logout_or_install() {
        i_slint_backend_testing::init_no_event_loop();
        let service = Arc::new(Service::new(drcom_service::ServiceOptions::for_test()));
        let updater = Updater(Arc::new(Mutex::new(State {
            phase: 2,
            dialog: true,
            ..Default::default()
        })));
        let w = AppWindow::new().unwrap();
        updater.bind(&w, &service);
        w.on_quit_requested(|| panic!("unexpected logout"));
        w.invoke_dismiss_update();
        assert!(!w.get_update_dialog_visible());
        w.invoke_cancel_update();
        updater.complete(Err("late".into()), false, false);
        assert!(!w.get_update_dialog_visible());
        assert_eq!(w.get_update_phase(), 0);
        updater.finish();
        assert!(updater.0.lock().unwrap().handoff.is_none());
    }
}
