//! A reader may outlive the window. Service task IDs guard its writes, and a
//! separate cancellation flag prevents old browser results from reaching the UI.
use super::*;

impl Backend {
    pub(super) fn start_import(&self, source: ImportSource) {
        if self.service.is_isolated() && matches!(source, ImportSource::Browser) {
            self.notify("离线模式请使用文件或剪贴板导入");
            return;
        }
        if self.webview_cancel.load(Ordering::Acquire)
            || self.saving.load(Ordering::Acquire)
            || self.import_busy.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let source_name = match source {
            ImportSource::Browser => "浏览器",
            ImportSource::Clipboard => "剪贴板",
            ImportSource::File => "文件",
        };
        let task_id = match self.service.begin_import(source_name) {
            Ok(id) => id,
            Err(error) => {
                self.import_busy.store(false, Ordering::Release);
                self.notify(&error);
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        set_mutex(&self.current_cancel, Some(cancel.clone()));
        if let Some(w) = self.ui() {
            w.set_self_service_busy(true);
            w.set_import_visible(true);
            w.set_import_task(task_id.to_string().into());
            w.set_preview_summary("".into());
        }
        let b = self.clone();
        let worker = std::thread::spawn(move || {
            let result = b.read_preview(task_id, source, &cancel);
            let _ = slint::invoke_from_event_loop(move || {
                if cancel.load(Ordering::Acquire) || b.webview_cancel.load(Ordering::Acquire) {
                    return;
                }
                let mut active = b.current_cancel.lock().unwrap();
                if active.as_ref().is_none_or(|c| !Arc::ptr_eq(c, &cancel)) {
                    return;
                }
                *active = None;
                drop(active);
                b.import_busy.store(false, Ordering::Release);
                if let Some(w) = b.ui() {
                    w.set_self_service_busy(false);
                }
                if let Err(e) = result {
                    b.notify(&e);
                }
            });
        });
        // A dismissed native file picker can finish later without holding up
        // shutdown. Browser workers must always finish deleting their profiles.
        if matches!(source, ImportSource::Browser) {
            let mut workers = self.webview_workers.lock().unwrap();
            workers.retain(|worker| !worker.is_finished());
            workers.push(worker);
        }
    }

    fn read_preview(
        &self,
        task_id: u64,
        source: ImportSource,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let cancel_task = || {
            self.service
                .execute(Command::CancelSelfServiceImport { task_id });
        };
        if cancel.load(Ordering::Acquire) {
            cancel_task();
            return Ok(());
        }
        let data = match source {
            ImportSource::Browser => {
                crate::self_service_webview::fetch_via_webview(SELF_SERVICE_INFO_URL, cancel)
            }
            ImportSource::Clipboard => platform::paste().map(Some),
            ImportSource::File => platform::pick_self_service_file()
                .map(|bytes| bytes.map(|v| drcom_core::self_service::decode_bytes(&v))),
        };
        if cancel.load(Ordering::Acquire) {
            cancel_task();
            return Ok(());
        }
        match data {
            Ok(Some(raw)) => match self.service.preview_import(task_id, raw).1 {
                CommandFeedback::Error(e) => Err(e),
                _ => Ok(()),
            },
            Ok(None) => {
                cancel_task();
                Err("已取消导入".into())
            }
            Err(e) => {
                cancel_task();
                Err(if matches!(source, ImportSource::Browser) {
                    format!("自助导入失败：{e}。可改用「剪贴板导入」或「文件导入」。")
                } else {
                    let label = match source {
                        ImportSource::Clipboard => "剪贴板",
                        ImportSource::File => "文件",
                        ImportSource::Browser => "浏览器",
                    };
                    format!("读取{label}失败：{e}")
                })
            }
        }
    }

    pub(super) fn cancel_reader(&self) {
        if let Some(cancel) = self.current_cancel.lock().unwrap().take() {
            cancel.store(true, Ordering::Release);
            self.import_busy.store(false, Ordering::Release);
            if let Some(w) = self.ui() {
                w.set_self_service_busy(false);
            }
        }
    }

    pub(super) fn cancel_import_ui(&self) {
        if self.saving.load(Ordering::Acquire) {
            return;
        }
        self.cancel_reader();
        if let Some(w) = self.ui()
            && let Ok(task_id) = w.get_import_task().parse()
            && let CommandOutcome::Snapshot(s) = self
                .service
                .execute(Command::CancelSelfServiceImport { task_id })
        {
            apply_snapshot(&w, &s);
        }
    }

    pub(super) fn accept_import(&self) {
        let Some(w) = self.ui() else { return };
        if let Some(c) = confirmation(&w, &self.service.snapshot()) {
            self.save(c);
        } else {
            self.notify("导入任务已过期，请重新导入");
        }
    }
}

fn confirmation(w: &AppWindow, s: &Snapshot) -> Option<Command> {
    let task_id = w.get_import_task().parse().ok()?;
    let v = s
        .import_preview
        .as_ref()
        .filter(|v| v.task_id == task_id && v.visible)?;
    let bind_to_username = if !w.get_import_account() {
        String::new()
    } else if v.username.is_empty() {
        w.get_username().trim().into()
    } else {
        v.username.clone()
    };
    Some(Command::ConfirmSelfServiceImport {
        task_id,
        bind_to_username,
        update_balance: w.get_import_account() && w.get_import_balance(),
        update_registered_mac: w.get_import_account() && w.get_import_mac(),
        fill_network: w.get_import_network(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use drcom_service::ServiceOptions;

    #[test]
    fn private_preview_binds_real_account_and_preserves_choices_across_updates() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let service = Service::new(ServiceOptions::for_test());
        let mut s = service.snapshot();
        let mut v = drcom_service::ImportPreview {
            task_id: 42,
            visible: true,
            username: "student-one".into(),
            balance: "24".into(),
            mac: "11:22:33:44:55:66".into(),
            ipv4: "10.10.23.27".into(),
            ..Default::default()
        };
        w.set_username("student-two".into());
        s.import_preview = Some(v.clone());
        apply_snapshot(&w, &s);
        assert!(w.get_preview_switch());
        assert!(!w.get_preview_summary().contains(&v.ipv4));
        assert!(!w.get_preview_summary().contains(&v.mac));
        assert_ne!(w.get_preview_owner().as_str(), v.username);
        w.set_import_balance(false);
        apply_snapshot(&w, &s);
        assert!(
            matches!(confirmation(&w,&s),Some(Command::ConfirmSelfServiceImport{
            bind_to_username,update_balance:false,update_registered_mac:true,..}) if bind_to_username==v.username)
        );
        v.username.clear();
        v.task_id += 1;
        s.import_preview = Some(v);
        assert!(confirmation(&w, &s).is_none());
        apply_snapshot(&w, &s);
        assert!(!w.get_import_account() && !w.get_import_balance() && !w.get_import_mac());
        w.set_import_account(true);
        assert!(
            matches!(confirmation(&w,&s),Some(Command::ConfirmSelfServiceImport{bind_to_username,..}) if bind_to_username=="student-two")
        );
    }
}
