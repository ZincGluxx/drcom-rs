//! Serialize disk transactions separately from the service state lock. Never
//! invoke a subscriber with either lock held.
use super::*;

impl Shared {
    pub(super) fn sync_profile(&mut self) {
        let account = if self.active_username.is_empty() {
            &self.editing
        } else {
            &self.active_username
        };
        let prefs = self.remembered.as_ref().filter(|p| p.owns_profile(account));
        self.balance = prefs.and_then(|p| p.balance.clone());
        self.registered_mac = prefs.and_then(|p| p.registered_mac.clone());
        self.last_check = None;
    }

    pub(super) fn balance_for_view(&self, y: u16, m: u8) -> crate::BalanceView {
        let mut view = text::balance_view(self.balance.as_ref(), y, m);
        if view.available {
            if let Some(stamp) = self
                .remembered
                .as_ref()
                .and_then(|p| p.imported_at.as_ref())
            {
                view.note = format!("上次同步 {stamp} · {}", view.note);
            }
        } else {
            view.display = "尚未同步余额".into();
            if self.remembered.as_ref().is_some_and(|p| {
                p.profile_owner.is_none() && (p.balance.is_some() || p.registered_mac.is_some())
            }) {
                view.note = "旧资料没有账号归属，请重新同步以启用提醒".into();
            }
        }
        if self.failure.arrears
            && self.failed_account.as_deref() == Some(&self.editing)
            && self.active_username.is_empty()
        {
            view.display = "账号欠费、停机或服务受限".into();
            view.note = "认证服务器返回费用异常，请到自助平台核实".into();
            view.source = "server".into();
            view.available = true;
            view.status = 4;
        }
        view
    }

    fn cancel_retries(&mut self) {
        self.reconnect_allowed.store(false, Ordering::Release);
        if let Some(control) = &self.control {
            control.wake();
        }
    }
}

impl Service {
    pub(super) fn write_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner.writes.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn persist_metadata(&self, update: MetadataUpdate) -> Result<(), String> {
        if self.is_isolated() {
            return Ok(());
        }
        preferences::path()
            .and_then(|p| preferences::update_metadata(&p, update))
            .map_err(|e| e.to_string())
    }

    pub(super) fn persist_reminder(&self, balance: BalanceRecord) {
        let _write = self.write_lock();
        let owner = self
            .state()
            .remembered
            .as_ref()
            .filter(|p| p.balance.as_ref() == Some(&balance))
            .and_then(|p| p.profile_owner.clone());
        if owner.is_some()
            && self
                .persist_metadata(MetadataUpdate {
                    balance: Some(balance),
                    profile_owner: owner,
                    ..Default::default()
                })
                .is_err()
        {
            self.with_state(|s| s.config_status = Some("本次余额提醒未能保存".into()));
        }
    }
    pub(super) fn feedback_error(&self, message: String) -> (Snapshot, CommandFeedback) {
        self.set_status(&message);
        (self.publish_snapshot(), CommandFeedback::Error(message))
    }

    pub(super) fn switch_account(&self, username: String) -> Snapshot {
        let guard = self.write_lock();
        self.with_state(|s| {
            if s.editing != username.trim() {
                s.editing = username.trim().to_owned();
                s.cancel_auto_login();
                s.import = None;
                s.failure = initial_failure();
                s.failed_account = None;
                s.sync_profile();
            }
        });
        drop(guard);
        self.publish_snapshot()
    }
    pub(super) fn save_account(
        &self,
        username: String,
        password: String,
    ) -> (Snapshot, CommandFeedback) {
        self.save_inner(Some((username, password)), None)
    }

    pub(super) fn save_preferences(
        &self,
        auto_login: bool,
        auto_reconnect: bool,
        autostart: bool,
        minimize_to_tray: bool,
        open_portal_on_login: bool,
    ) -> (Snapshot, CommandFeedback) {
        self.save_inner(
            None,
            Some(Options {
                auto_login,
                auto_reconnect,
                autostart,
                minimize_to_tray,
                open_portal_on_login,
            }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn save_settings(
        &self,
        username: String,
        password: String,
        auto_login: bool,
        auto_reconnect: bool,
        autostart: bool,
        minimize_to_tray: bool,
        open_portal_on_login: bool,
        _disable_ipv6: bool,
    ) -> (Snapshot, CommandFeedback) {
        self.save_inner(
            Some((username, password)),
            Some(Options {
                auto_login,
                auto_reconnect,
                autostart,
                minimize_to_tray,
                open_portal_on_login,
            }),
        )
    }

    fn save_inner(
        &self,
        account: Option<(String, String)>,
        options: Option<Options>,
    ) -> (Snapshot, CommandFeedback) {
        let guard = self.write_lock();
        let result = self.commit_settings(account, options);
        let feedback = match result {
            Ok(()) => CommandFeedback::SettingsSaved,
            Err(message) => {
                self.with_state(|s| {
                    s.config_status = Some(if s.credentials_unavailable {
                        message.clone()
                    } else {
                        "保存未完成".into()
                    });
                    s.status_detail = message.clone();
                });
                CommandFeedback::Error(message)
            }
        };
        drop(guard);
        (self.publish_snapshot(), feedback)
    }

    fn commit_settings(
        &self,
        account: Option<(String, String)>,
        options: Option<Options>,
    ) -> Result<(), String> {
        let (mut prefs, unavailable, old_autostart, editing) = {
            let s = self.state();
            if s.network_busy() || s.quitting || s.import.is_some() {
                return Err("请先完成正在进行的操作".into());
            }
            (
                s.remembered.clone().unwrap_or_default(),
                s.credentials_unavailable,
                s.autostart,
                s.editing.clone(),
            )
        };
        let previous = prefs.username.trim().to_owned();
        let is_account = account.is_some();
        let mut change_secret = false;
        if let Some((name, password)) = account {
            let name = name.trim();
            if unavailable && password.is_empty() {
                return Err("原凭据未读取，请输入密码后保存或明确选择清除密码".into());
            }
            if password.is_empty() {
                if name != previous && !name.is_empty() {
                    return Err("切换账号后请重新输入密码".into());
                }
                if !previous.is_empty() && name.is_empty() {
                    return Err("请明确选择清除已保存密码".into());
                }
            } else {
                prefs.username = name.into();
                prefs.password = password;
                prefs.password_cleared = false;
                change_secret = true;
                if name != previous {
                    prefs.auto_login = false;
                    if prefs.profile_owner.is_some() && !prefs.owns_profile(name) {
                        prefs.clear_profile_metadata();
                    }
                }
            }
        }
        if let Some(o) = &options {
            if !is_account && o.auto_login && editing != previous {
                return Err("请先保存当前账号和密码，再开启自动登录".into());
            }
            prefs.auto_login = o.auto_login;
            prefs.auto_reconnect = o.auto_reconnect;
            prefs.minimize_to_tray = o.minimize_to_tray;
            prefs.open_portal_on_login = o.open_portal_on_login && prefs.portal_consent;
        }
        if change_secret || prefs.auto_login {
            validate_preferences(&prefs, self.inner.settings.servers_or_env())?;
        }
        let new_autostart = options
            .as_ref()
            .map(|o| o.autostart)
            .filter(|v| old_autostart != Some(*v));
        if let Some(value) = new_autostart
            && !self.is_isolated()
        {
            preferences::autostart::set(value).map_err(|e| format!("开机启动设置失败：{e}"))?;
        }
        let saved = if change_secret {
            if self.is_isolated() {
                Ok(())
            } else {
                preferences::path()
                    .and_then(|path| preferences::save(&path, &prefs))
                    .map_err(|e| e.to_string())
            }
        } else {
            self.persist_metadata(MetadataUpdate {
                auto_login: Some(prefs.auto_login),
                auto_reconnect: Some(prefs.auto_reconnect),
                minimize_to_tray: Some(prefs.minimize_to_tray),
                open_portal_on_login: Some(prefs.open_portal_on_login),
                ..Default::default()
            })
        };
        if let Err(error) = saved {
            if change_secret {
                self.with_state(|s| {
                    s.cancel_auto_login();
                    s.cancel_retries();
                    if error.contains("无法恢复凭据") {
                        s.credentials_unavailable = true;
                        if let Some(p) = s.remembered.as_mut() {
                            p.password.clear();
                            p.auto_login = false;
                        }
                    }
                });
            }
            if new_autostart.is_some() && !self.is_isolated() {
                let restored =
                    old_autostart.is_some_and(|v| preferences::autostart::set(v).is_ok());
                if !restored {
                    let actual = preferences::autostart::enabled().ok();
                    self.with_state(|s| s.autostart = actual);
                    return Err(format!("保存失败：{error}，自启动设置未能恢复，请核对"));
                }
            }
            return Err(format!("保存失败：{error}"));
        }
        self.with_state(|s| {
            if is_account {
                if change_secret {
                    s.credentials_unavailable = false;
                }
                s.editing.clone_from(&prefs.username);
                s.cancel_auto_login();
                if previous != prefs.username {
                    s.cancel_retries();
                }
            }
            if !prefs.auto_login {
                s.cancel_auto_login();
            }
            if !prefs.auto_reconnect {
                s.cancel_retries();
            }
            if let Some(value) = new_autostart {
                s.autostart = Some(value);
            }
            s.minimize_to_tray = prefs.minimize_to_tray;
            s.open_portal_on_login = prefs.open_portal_on_login;
            if !prefs.hide_after_login.unwrap_or(s.minimize_to_tray) {
                s.hide_at = None;
            }
            s.remembered = Some(prefs);
            s.sync_profile();
            s.config_status = Some("设置已保存".into());
            s.status_detail = "设置已保存".into();
        });
        Ok(())
    }

    pub(super) fn clear_saved_password(
        &self,
        username: String,
        auto_reconnect: bool,
        minimize_to_tray: bool,
        open_portal_on_login: bool,
        _disable_ipv6: bool,
    ) -> (Snapshot, CommandFeedback) {
        let guard = self.write_lock();
        let old = self.state().remembered.clone().unwrap_or_default();
        if !old.username.is_empty() && old.username.trim() != username.trim() {
            drop(guard);
            return self.feedback_error("当前账号与已保存账号不同，请核对后清除".into());
        }
        let mut prefs = text::cleared_password_preferences(
            username.trim().into(),
            auto_reconnect,
            minimize_to_tray,
            open_portal_on_login && old.portal_consent,
            old.disable_ipv6,
            old.balance,
            old.registered_mac,
        );
        prefs.profile_owner = old.profile_owner;
        prefs.imported_at = old.imported_at;
        prefs.portal_consent = old.portal_consent;
        prefs.hide_after_login = old.hide_after_login;
        prefs.theme = old.theme;
        prefs.appearance = old.appearance;
        prefs.adapter_id = old.adapter_id;
        self.with_state(|s| {
            s.cancel_retries();
            s.cancel_auto_login();
            s.import = None;
        });
        let result = if self.is_isolated() {
            Ok(())
        } else {
            preferences::path().and_then(|p| preferences::save(&p, &prefs))
        };
        self.finish_password_clear_locked(prefs, result, guard)
    }

    pub fn set_portal_consent(&self, agreed: bool) -> Result<(), String> {
        let guard = self.write_lock();
        self.persist_metadata(MetadataUpdate {
            portal_consent: Some(agreed),
            open_portal_on_login: (!agreed).then_some(false),
            ..Default::default()
        })?;
        self.with_state(|s| {
            let prefs = s.remembered.get_or_insert_default();
            prefs.portal_consent = agreed;
            if !agreed {
                prefs.open_portal_on_login = false;
                s.open_portal_on_login = false;
            }
        });
        drop(guard);
        self.publish();
        Ok(())
    }

    pub fn save_appearance(
        &self,
        theme: &str,
        hide_after_login: bool,
        adapter_id: Option<String>,
        appearance: Option<drcom_core::preferences::Appearance>,
    ) -> Result<(), String> {
        if !matches!(theme, "auto" | "light" | "dark") {
            return Err("未知主题".into());
        }
        let guard = self.write_lock();
        let changed = self.adapter_preference() != adapter_id;
        if changed {
            let mut s = self.state();
            if !s.can_start() {
                return Err("请先结束连接或当前操作再切换网卡".into());
            }
            s.editor.busy = true;
        }
        let saved = self.persist_metadata(MetadataUpdate {
            hide_after_login: Some(hide_after_login),
            theme: Some(theme.into()),
            appearance,
            adapter_id: Some(adapter_id.clone()),
            ..Default::default()
        });
        if let Err(e) = saved {
            if changed {
                self.with_state(|s| s.editor.busy = false);
            }
            drop(guard);
            self.maybe_emit_exit_ready();
            return Err(e);
        }
        self.with_state(|s| {
            let p = s.remembered.get_or_insert_default();
            p.theme = theme.into();
            if let Some(value) = appearance {
                p.appearance = value;
            }
            p.adapter_id = adapter_id;
            p.hide_after_login = Some(hide_after_login);
            if !hide_after_login {
                s.hide_at = None;
            }
            if changed {
                s.edit_adapter = None;
                s.editor = initial_network_editor();
                s.invalidate_probe();
            }
        });
        drop(guard);
        if changed {
            self.refresh_adapter(None);
        }
        self.publish();
        self.maybe_emit_exit_ready();
        Ok(())
    }
}

struct Options {
    auto_login: bool,
    auto_reconnect: bool,
    autostart: bool,
    minimize_to_tray: bool,
    open_portal_on_login: bool,
}
