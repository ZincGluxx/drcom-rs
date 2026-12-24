use super::*;

pub(super) enum PendingAction {
    Portal { automatic: bool },
    ExportDiagnostics,
    Network(Box<drcom_service::NetworkConfirmation>),
}

impl Backend {
    pub(super) fn attach_actions(&self, window: &AppWindow) {
        let b = self.clone();
        window.on_save_requested(move |u, p| {
            b.save(Command::SaveAccount {
                username: u.to_string(),
                password: p.to_string(),
            });
        });
        let b = self.clone();
        window.on_save_preferences(move || b.save_preferences());
        let b = self.clone();
        window.on_minimize_to_tray_toggled(move |_| b.save_preferences());
        let b = self.clone();
        window.on_save_appearance(move || {
            let Some(w) = b.ui() else { return };
            let appearance = crate::appearance::selection(&w);
            let index = if appearance.is_some() {
                w.global::<crate::Theme>().get_draft_scheme()
            } else {
                w.get_theme_index()
            };
            let theme = match index {
                1 => "light",
                2 => "dark",
                _ => "auto",
            };
            let ids = clone_mutex(&b.adapter_ids);
            let adapter_id = usize::try_from(w.get_adapter_index() - 1)
                .ok()
                .and_then(|i| ids.get(i))
                .cloned();
            b.save(Command::SaveAppearance {
                theme: theme.into(),
                appearance,
                hide_after_login: w.get_hide_after_login(),
                adapter_id,
            });
        });
        let b = self.clone();
        window.on_refresh_adapters(move || b.refresh_adapters());
        let b = self.clone();
        window.on_username_edited(move || {
            let Some(w) = b.ui() else { return };
            let name = w.get_username().trim().to_owned();
            if clone_mutex(&b.editing) != name {
                set_mutex(&b.editing, name.clone());
                clear_account_draft(&w);
                b.cancel_reader();
                b.service.execute(Command::SwitchAccount { username: name });
            }
        });
        let b = self.clone();
        window.on_cancel_switch(move || {
            let Some(w) = b.ui() else { return };
            let username = b.service.snapshot().settings.username;
            if username.is_empty() || b.saving.load(Ordering::Acquire) {
                return;
            }
            b.service.execute(Command::SwitchAccount {
                username: username.clone(),
            });
            set_mutex(&b.editing, username.trim().to_owned());
            clear_account_draft(&w);
            seed_form(&w, &b.service.form_seed());
            w.set_use_saved(!w.get_password().is_empty());
            notify(&w, "已恢复原账号");
        });
        let b = self.clone();
        window.on_clear_password_requested(move || {
            let Some(w) = b.ui() else { return };
            b.save(Command::ClearSavedPassword {
                username: b.service.snapshot().settings.username,
                auto_reconnect: w.get_auto_reconnect(),
                minimize_to_tray: w.get_minimize_to_tray(),
                open_portal_on_login: w.get_open_portal_on_login(),
                disable_ipv6: w.get_disable_ipv6(),
            });
        });
        let b = self.clone();
        window.on_copy_requested(move || b.diagnostics(false));
        let b = self.clone();
        window.on_export_requested(move || {
            b.ask(
                PendingAction::ExportDiagnostics,
                "导出完整诊断报告",
                "完整报告包含局域网地址、网卡信息和最近的诊断记录。请只提供给可信任的技术人员。",
                "导出",
                false,
            );
        });
        let b = self.clone();
        window.on_confirm_action_requested(move || b.confirm());
        let b = self.clone();
        window.on_cancel_action_requested(move || {
            set_mutex(&b.confirmation, None);
            if let Some(w) = b.ui() {
                w.set_confirm_title("".into());
            }
        });
        let b = self.clone();
        window.on_accept_import(move || b.accept_import());
        let b = self.clone();
        window.on_cancel_import(move || b.cancel_import_ui());
        let b = self.clone();
        window.on_restore_requested(move |k| {
            let (mode, title) = match k {
                0 => (RecoveryMode::Previous, "恢复上次网络配置"),
                1 => (RecoveryMode::Automatic, "恢复自动获取 IP 和 DNS"),
                2 => (RecoveryMode::Ipv6, "恢复 IPv6"),
                _ => return,
            };
            b.ask_network(Command::RestoreNetwork { mode }, title, "确认恢复");
        });
        let b = self.clone();
        window.on_revoke_portal_consent(move || {
            b.save(Command::SetPortalConsent { agreed: false });
        });
        let b = self.clone();
        window.on_open_portal_on_login_toggled(move |enabled| {
            if enabled && !b.service.snapshot().settings.portal_consent {
                if let Some(w) = b.ui() {
                    w.set_open_portal_on_login(false);
                }
                b.ask_portal(true);
            } else {
                b.save_preferences();
            }
        });
        let b = self.clone();
        window.on_open_portal_requested(move || {
            if b.service.active_portal_url().is_none() {
                b.notify("请先连接校园网");
            } else if !b.service.snapshot().settings.portal_consent {
                b.ask_portal(false);
            } else {
                b.open_active_portal();
            }
        });
        let b = self.clone();
        window.on_disable_ipv6_toggled(move |enabled| {
            let s = b.service.snapshot();
            if let Some(w) = b.ui() {
                w.set_disable_ipv6(s.settings.disable_ipv6);
            }
            if s.connection.session_active || s.network_editor.busy || s.settings.ipv6_busy {
                b.notify(network_error(&s, "请等待网络设置完成"));
                return;
            }
            if !s.adapter.available {
                b.notify("未找到可用网卡，请刷新网络信息");
                return;
            }
            let title = if enabled {
                "禁用 IPv6"
            } else {
                "启用 IPv6"
            };
            b.ask_network(Command::SetDisableIpv6 { enabled }, title, "确认修改");
        });
        let b = self.clone();
        window.on_apply_network_requested(move |ip, mask, gw, dns| {
            let Some(w) = b.ui() else { return };
            if w.get_is_previewing() {
                return;
            }
            w.set_is_previewing(true);
            let original = w.as_weak();
            let adapter = w.get_edit_adapter_name().to_string();
            let b = b.clone();
            let (ip, mask, gateway, dns) = (
                ip.to_string(),
                mask.to_string(),
                gw.to_string(),
                dns.to_string(),
            );
            std::thread::spawn(move || {
                let result = b.service.prepare_network(Command::ApplyNetwork {
                    ip: ip.clone(),
                    mask: mask.clone(),
                    gateway: gateway.clone(),
                    dns: dns.clone(),
                });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = original.upgrade() else { return };
                    w.set_is_previewing(false);
                    if !w.get_network_editor_visible()
                        || w.get_edit_adapter_name() != adapter.as_str()
                        || w.get_edit_ip() != ip.as_str()
                        || w.get_edit_mask() != mask.as_str()
                        || w.get_edit_gateway() != gateway.as_str()
                        || w.get_edit_dns() != dns.as_str()
                    {
                        return;
                    }
                    match result {
                        Err(e) => b.notify(&e),
                        Ok((summary, preview)) if w.get_confirm_title().is_empty() => b.ask(
                            PendingAction::Network(Box::new(preview)),
                            "应用 IPv4 设置",
                            &summary,
                            "确认修改",
                            true,
                        ),
                        Ok(_) => (),
                    }
                });
            });
        });
    }

    fn ask_network(&self, command: Command, title: &'static str, label: &'static str) {
        let Some(w) = self.ui() else { return };
        if w.get_is_previewing() {
            return;
        }
        w.set_is_previewing(true);
        let original = w.as_weak();
        let b = self.clone();
        std::thread::spawn(move || {
            let result = b.service.prepare_network(command);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = original.upgrade() else { return };
                w.set_is_previewing(false);
                if !w.get_confirm_title().is_empty() {
                    return;
                }
                match result {
                    Err(e) => b.notify(&e),
                    Ok((description, preview)) => b.ask(
                        PendingAction::Network(Box::new(preview)),
                        title,
                        &format!(
                            "目标网卡「{description}」。系统可能请求管理员权限，网络可能短暂中断。"
                        ),
                        label,
                        true,
                    ),
                }
            });
        });
    }

    fn save_preferences(&self) {
        if let Some(w) = self.ui() {
            self.save(Command::SavePreferences {
                auto_login: w.get_auto_login(),
                auto_reconnect: w.get_auto_reconnect(),
                autostart: w.get_start_with_windows(),
                minimize_to_tray: w.get_minimize_to_tray(),
                open_portal_on_login: w.get_open_portal_on_login(),
                disable_ipv6: w.get_disable_ipv6(),
            });
        }
    }

    pub(super) fn save(&self, command: Command) {
        if self.saving.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(w) = self.ui() {
            w.set_saving(true);
        }
        let b = self.clone();
        std::thread::spawn(move || {
            let revoke = matches!(command, Command::SetPortalConsent { agreed: false });
            let prefs = matches!(command, Command::SavePreferences { .. });
            let appearance = matches!(command, Command::SaveAppearance { .. });
            let account = matches!(command, Command::SaveAccount { .. });
            let (out, fb) = b.service.execute_with_feedback(command);
            let _ = slint::invoke_from_event_loop(move || {
                b.saving.store(false, Ordering::Release);
                let CommandOutcome::Snapshot(s) = out else {
                    return;
                };
                let Some(w) = b.ui() else {
                    if matches!(fb, CommandFeedback::PasswordCleared) {
                        set_mutex(&b.draft, None);
                    }
                    if let CommandFeedback::Error(message) = fb {
                        b.notify(&message);
                    }
                    return;
                };
                w.set_saving(false);
                if revoke {
                    w.set_open_portal_on_login(s.settings.open_portal_on_login);
                }
                if prefs || account {
                    w.set_auto_login(
                        s.settings.auto_login && w.get_username().trim() == s.settings.username,
                    );
                    if prefs {
                        w.set_auto_reconnect(s.settings.auto_reconnect);
                        w.set_minimize_to_tray(s.settings.minimize_to_tray);
                        w.set_open_portal_on_login(s.settings.open_portal_on_login);
                        w.set_start_with_windows(s.settings.start_with_windows.unwrap_or(false));
                    } else if matches!(fb, CommandFeedback::SettingsSaved)
                        && w.get_username().trim() == s.settings.username
                        && !w.get_password().is_empty()
                    {
                        w.set_use_saved(true);
                    }
                }
                if appearance {
                    apply_theme(&w, &s);
                    b.refresh_adapters();
                    if matches!(fb, CommandFeedback::SettingsSaved) {
                        w.global::<crate::Theme>().invoke_close_editor();
                        notify(&w, "设置已保存");
                        return;
                    }
                }
                apply_feedback(&w, &s, fb);
            });
        });
    }

    fn ask(&self, action: PendingAction, title: &str, message: &str, label: &str, danger: bool) {
        if let Some(w) = self.ui() {
            w.set_confirm_portal(matches!(action, PendingAction::Portal { .. }));
            w.set_confirm_network(matches!(action, PendingAction::Network(_)));
            set_mutex(&self.confirmation, Some(action));
            w.set_confirm_title(title.into());
            w.set_confirm_message(message.into());
            w.set_confirm_action(label.into());
            w.set_confirm_danger(danger);
        }
    }

    fn ask_portal(&self, automatic: bool) {
        self.ask(
            PendingAction::Portal { automatic },
            "校园网之窗隐私提示",
            concat!(
                "校园网之窗使用 HTTP。打开时会通过未加密的链接发送当前登录账号，",
                "网络中的其他人可能看到该账号。是否同意并记住此选择？"
            ),
            if automatic {
                "同意并开启"
            } else {
                "同意并打开"
            },
            false,
        );
    }

    fn confirm(&self) {
        let Some(w) = self.ui() else { return };
        let Some(action) = self.confirmation.lock().unwrap().take() else {
            return;
        };
        w.set_confirm_title("".into());
        match action {
            PendingAction::Portal { automatic } => {
                if let Err(e) = self.service.set_portal_consent(true) {
                    self.notify(&e);
                    return;
                }
                if automatic {
                    w.set_open_portal_on_login(true);
                    self.save_preferences();
                } else {
                    self.open_active_portal();
                }
            }
            PendingAction::ExportDiagnostics => self.diagnostics(true),
            PendingAction::Network(preview) => {
                let s = self.service.confirm_network(*preview);
                apply_snapshot(&w, &s);
                if !s.network_editor.busy && !s.settings.ipv6_busy {
                    self.notify(network_error(&s, &s.connection.detail));
                }
            }
        }
    }

    fn diagnostics(&self, full: bool) {
        let b = self.clone();
        std::thread::spawn(move || {
            let report = b.service.diagnostics_text(full);
            let message = if full {
                match platform::export(&report) {
                    Ok(path) => format!("诊断已导出：{}", path.display()),
                    Err(e) => format!("导出诊断失败：{e}"),
                }
            } else {
                match platform::copy(&report) {
                    Ok(()) => "已复制脱敏诊断报告".into(),
                    Err(e) => format!("复制失败：{e}"),
                }
            };
            let _ = slint::invoke_from_event_loop(move || b.notify(&message));
        });
    }

    fn open_active_portal(&self) {
        if let Some(url) = self.service.active_portal_url() {
            open_portal(url, self.ui.clone(), self.pending_results.clone());
        } else {
            self.notify("请先连接校园网");
        }
    }

    fn refresh_adapters(&self) {
        let b = self.clone();
        std::thread::spawn(move || {
            let choices = b.service.adapter_choices();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = b.ui() {
                    b.set_adapters(
                        &w,
                        choices,
                        b.service.snapshot().settings.adapter_id.as_deref(),
                    );
                }
            });
        });
    }

    pub(super) fn set_adapters(
        &self,
        w: &AppWindow,
        mut choices: Vec<(String, String)>,
        selected: Option<&str>,
    ) {
        if let Some(id) = selected
            && !choices.iter().any(|(key, _)| key == id)
        {
            choices.push((id.into(), "已指定网卡（未连接）".into()));
        }
        let (ids, names): (Vec<_>, Vec<_>) = choices.into_iter().unzip();
        let index = selected
            .and_then(|id| ids.iter().position(|v| v == id))
            .map(|i| i as i32 + 1)
            .unwrap_or(0);
        set_mutex(&self.adapter_ids, ids);
        let labels = std::iter::once("自动选择".into())
            .chain(names)
            .map(slint::SharedString::from)
            .collect::<Vec<_>>();
        w.set_adapter_names(slint::ModelRc::new(slint::VecModel::from(labels)));
        w.set_adapter_index(index);
    }
}
