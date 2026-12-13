//! One transaction for browser, clipboard, file and legacy IPC imports.
use super::*;
use drcom_core::self_service::SelfServiceInfo;

pub(super) struct Task {
    pub view: ImportPreview,
    editing: String,
    epoch: u64,
    adapter: Option<(String, u64)>,
    data: Option<SelfServiceInfo>,
}

impl Task {
    fn valid(&self, s: &Shared) -> bool {
        !s.quitting && self.editing == s.editing && self.epoch == s.epoch && !s.network_busy()
    }
}

impl Service {
    fn import_target(&self) -> Option<(String, u64)> {
        self.selected_adapter()
            .map(|card| (card.stable_id, card.mac))
    }

    /// Reserve the operation before starting the external browser.
    pub fn begin_import(&self, source: &str) -> Result<u64, String> {
        let guard = self.write_lock();
        let adapter = self.import_target();
        let id = self.with_state(|s| {
            if s.quitting
                || s.import.is_some()
                || s.network_busy()
                || (s.stop.is_some() && s.connected_since.is_none())
            {
                return Err("当前有其他任务正在进行".to_string());
            }
            s.import_seq = s
                .import_seq
                .checked_add(1)
                .ok_or("导入次数超限，请重启客户端")?;
            let id = s.import_seq;
            s.import = Some(Task {
                editing: s.editing.clone(),
                epoch: s.epoch,
                adapter,
                data: None,
                view: ImportPreview {
                    task_id: id,
                    busy: true,
                    source: source.chars().take(32).collect(),
                    ..Default::default()
                },
            });
            Ok(id)
        })?;
        drop(guard);
        self.publish();
        Ok(id)
    }

    pub(super) fn cancel_import(&self, id: u64) -> Snapshot {
        let guard = self.write_lock();
        self.with_state(|s| {
            if s.import.as_ref().is_some_and(|t| t.view.task_id == id) {
                s.import = None;
            }
        });
        drop(guard);
        self.publish_snapshot()
    }

    pub fn preview_import(&self, id: u64, raw_text: String) -> (CommandOutcome, CommandFeedback) {
        let parsed = self_service::parse(&raw_text);
        let guard = self.write_lock();
        let adapter = self.import_target();
        let result = self.with_state(|s| {
            let Some(task) = s
                .import
                .as_ref()
                .filter(|t| t.view.task_id == id && t.view.busy)
            else {
                return Err("导入任务已取消或过期".to_string());
            };
            if !task.valid(s) || task.adapter != adapter {
                s.import = None;
                return Err("账号、会话或网卡已变化，请重新导入".into());
            }
            let data = match parsed {
                Ok(data) => data,
                Err(e) => {
                    s.import = None;
                    s.status_detail = e.clone();
                    s.editor.message = e.clone();
                    return Err(e);
                }
            };
            let task = s.import.as_mut().unwrap();
            let v = &mut task.view;
            v.busy = false;
            v.visible = true;
            v.username = data.username.as_deref().unwrap_or_default().trim().into();
            v.balance = data.balance.map(|v| v.to_string()).unwrap_or_default();
            v.mac = data.mac.clone().unwrap_or_default();
            v.ipv4 = data.ipv4.clone().unwrap_or_default();
            v.mask = data.mask.clone().unwrap_or_default();
            v.gateway = data.gateway.clone().unwrap_or_default();
            v.dns = data.primary_dns.clone().unwrap_or_default();
            v.account_confirmation_required = v.username.is_empty() || v.username != s.editing;
            v.message = if v.username.is_empty() {
                "未识别账号，使用余额或登记 MAC 前请确认资料归属"
            } else if !s.editing.is_empty() && v.username != s.editing {
                "账号不同，确认切换后将清空表单密码并关闭自动登录"
            } else {
                "请核对要导入的资料，网络参数需另行应用"
            }
            .into();
            task.data = Some(data);
            Ok(())
        });
        drop(guard);
        let feedback = match result {
            Ok(()) => CommandFeedback::None,
            Err(e) => CommandFeedback::Error(e),
        };
        (CommandOutcome::Snapshot(self.publish_snapshot()), feedback)
    }

    pub(super) fn import_self_service(
        &self,
        raw_text: String,
        open_editor: bool,
    ) -> (Snapshot, CommandFeedback) {
        let id = match self.begin_import("ipc") {
            Ok(id) => id,
            Err(e) => return self.feedback_error(e),
        };
        let (CommandOutcome::Snapshot(snapshot), feedback) = self.preview_import(id, raw_text)
        else {
            unreachable!()
        };
        let Some(view) = snapshot
            .import_preview
            .filter(|v| v.task_id == id && v.visible)
        else {
            return (self.snapshot(), feedback);
        };
        // IPC v1 cannot confirm ownership of unlabelled metadata.
        let identified = !view.username.is_empty();
        if !identified
            && (!view.balance.is_empty() || !view.mac.is_empty())
            && [view.ipv4.as_str(), &view.mask, &view.gateway, &view.dns]
                .iter()
                .all(|v| v.is_empty())
        {
            self.cancel_import(id);
            return self.feedback_error("资料中没有账号，请使用导入预览确认资料归属".into());
        }
        let result =
            self.confirm_import(id, view.username, identified, identified, true, open_editor);
        if matches!(result.1, CommandFeedback::Error(_)) {
            self.cancel_import(id);
        }
        result
    }

    pub(super) fn confirm_import(
        &self,
        id: u64,
        bind: String,
        balance: bool,
        mac: bool,
        network: bool,
        open_editor: bool,
    ) -> (Snapshot, CommandFeedback) {
        let guard = self.write_lock();
        let target = self.selected_adapter();
        let owner = bind.trim();
        let result = (|| {
            let data = {
                let mut s = self.state();
                let task = s
                    .import
                    .as_ref()
                    .filter(|t| t.view.task_id == id && t.view.visible)
                    .ok_or("导入任务已取消或过期")?;
                if !task.valid(&s)
                    || task.adapter != target.as_ref().map(|a| (a.stable_id.clone(), a.mac))
                {
                    s.import = None;
                    return Err("账号、会话或网卡已变化，请重新导入".to_string());
                }
                let data = task.data.clone().ok_or("请等待导入完成")?;
                let username = data.username.as_deref().unwrap_or_default().trim();
                if !owner.is_empty()
                    && ((!username.is_empty() && username != owner)
                        || (username.is_empty() && owner != s.editing))
                {
                    return Err("资料所属账号与所选账号不一致".into());
                }
                if !owner.is_empty() {
                    diagnosis::validate_settings_input(owner, "")?;
                }
                data
            };
            let (y, m) = event_log::local_year_month();
            let mut record = data
                .balance
                .filter(|_| balance)
                .map(|base_balance| BalanceRecord {
                    base_balance,
                    recorded_year: y,
                    recorded_month: m,
                    zero_reminded: false,
                });
            let registered = data.mac.filter(|_| mac);
            let metadata = record.is_some() || registered.is_some();
            if metadata && owner.is_empty() {
                return Err("请明确确认余额和登记 MAC 所属的账号".into());
            }
            let active = self.active_username();
            let mut alert = None;
            if let Some(r) = &mut record
                && (active.is_empty() || active == owner)
            {
                let (amount, reminder) = self_service::evaluate_reminder(r, y, m, true);
                if reminder == BalanceReminder::ZeroOnce {
                    r.zero_reminded = true;
                }
                alert = text::balance_reminder_message(reminder, amount);
            }
            let timestamp = event_log::timestamp();
            if metadata {
                self.persist_metadata(MetadataUpdate {
                    balance: record.clone(),
                    registered_mac: registered.clone(),
                    profile_owner: Some(owner.into()),
                    imported_at: Some(timestamp.clone()),
                    ..Default::default()
                })?;
            }
            let feedback = self.with_state(|s| {
                s.import = None;
                if !owner.is_empty() {
                    if s.editing != owner {
                        s.cancel_auto_login();
                        s.failure = initial_failure();
                        s.failed_account = None;
                        s.editor = initial_network_editor();
                        s.edit_adapter = None;
                        s.original_dns.clear();
                    }
                    s.editing = owner.into();
                }
                if metadata {
                    let prefs = s.remembered.get_or_insert_default();
                    if !prefs.owns_profile(owner) {
                        prefs.clear_profile_metadata();
                    }
                    prefs.profile_owner = Some(owner.into());
                    if record.is_some() {
                        prefs.imported_at = Some(timestamp);
                        prefs.balance = record;
                    }
                    if registered.is_some() {
                        prefs.registered_mac = registered;
                    }
                }
                if !owner.is_empty() {
                    s.sync_profile();
                }
                let fill = network
                    && s.can_start()
                    && (data.ipv4.is_some()
                        || data.mask.is_some()
                        || data.gateway.is_some()
                        || data.primary_dns.is_some());
                if fill {
                    if open_editor {
                        if let Some(found) = target {
                            s.select_editor_adapter(found);
                        } else {
                            s.edit_adapter = None;
                            s.original_dns.clear();
                        }
                    }
                    if let Some(value) = &data.ipv4 {
                        s.editor.ip.clone_from(value);
                    }
                    if let Some(value) = &data.mask {
                        s.editor.mask.clone_from(value);
                    }
                    if let Some(value) = &data.gateway {
                        s.editor.gateway.clone_from(value);
                    }
                    if let Some(value) = &data.primary_dns {
                        s.editor.dns.clone_from(value);
                    }
                    if open_editor {
                        s.editor.visible = true;
                        s.cancel_auto_login();
                    }
                }
                s.status_detail = if fill && s.edit_adapter.is_none() {
                    "已导入资料，未发现物理网卡，仅预览网络参数"
                } else if fill {
                    "已填入网络参数，请核对后再应用 IPv4 设置"
                } else if network && s.stop.is_some() {
                    "已导入账号资料，在线期间未修改网络设置"
                } else {
                    "已导入所选资料"
                }
                .into();
                s.editor.message.clone_from(&s.status_detail);
                CommandFeedback::SelfServiceImported {
                    ip: fill && data.ipv4.is_some(),
                    mask: fill && data.mask.is_some(),
                    gateway: fill && data.gateway.is_some(),
                    dns: fill && data.primary_dns.is_some(),
                    save_error: None,
                }
            });
            Ok((feedback, alert))
        })();
        drop(guard);
        match result {
            Ok((feedback, alert)) => {
                let snap = self.publish_snapshot();
                if !owner.is_empty() {
                    self.emit(Notification::FillUsername {
                        username: owner.into(),
                    });
                }
                if let Some(message) = alert {
                    self.emit(Notification::ArrearsAlert {
                        message,
                        pay_url: PAY_URL.into(),
                    });
                }
                (snap, feedback)
            }
            Err(e) => {
                self.with_state(|s| {
                    if let Some(t) = s.import.as_mut().filter(|t| t.view.task_id == id) {
                        t.view.message = e.clone()
                    }
                });
                (self.publish_snapshot(), CommandFeedback::Error(e))
            }
        }
    }
}
