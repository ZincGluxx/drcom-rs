use super::*;
use drcom_core::network_recovery::RestoreMode;

/// One-shot desktop confirmation. No fields can be supplied through IPC.
pub struct NetworkConfirmation {
    command: Command,
    target: TargetIdentity,
    original_dns: String,
}

fn restore_mode(mode: RecoveryMode) -> RestoreMode {
    match mode {
        RecoveryMode::Previous => RestoreMode::Previous,
        RecoveryMode::Ipv6 => RestoreMode::Ipv6,
        RecoveryMode::Automatic => RestoreMode::Automatic,
    }
}

impl Service {
    pub(super) fn adapter_preference(&self) -> Option<String> {
        self.state()
            .remembered
            .as_ref()
            .and_then(|p| p.adapter_id.clone())
    }
    pub(super) fn selected_adapter(&self) -> Option<adapter::AdapterInfo> {
        if self.is_isolated() {
            return None;
        }
        if let Some(id) = self.adapter_preference() {
            return adapter::list().into_iter().find(|a| {
                a.stable_id == id && self.inner.settings.local_ip.is_none_or(|ip| ip == a.ipv4)
            });
        }
        if self.inner.settings.local_ip.is_some() {
            text::select_session_adapter(&self.inner.settings)
        } else {
            text::select_route_adapter(&self.inner.settings)
        }
    }
    pub fn adapter_choices(&self) -> Vec<(String, String)> {
        if self.is_isolated() {
            return vec![];
        }
        let mut choices = Vec::new();
        for card in adapter::list() {
            if !choices.iter().any(|(id, _)| id == &card.stable_id) {
                choices.push((card.stable_id, card.friendly_name));
            }
        }
        choices
    }

    pub fn network_changed(&self) {
        self.with_state(|s| {
            if !s.quitting {
                if s.network_change.is_none() {
                    s.invalidate_probe();
                }
                s.network_change.get_or_insert_with(Instant::now);
                s.next_auto_check = None;
            }
        });
    }
    pub(super) fn process_network_events(&self) {
        let (refresh, expired, generation) = self.with_state(|s| {
            let expired = s
                .last_probe
                .is_some_and(|then| then.elapsed() >= Duration::from_secs(300));
            if expired {
                s.last_probe = None;
                if let Some(t) = s.probe.checked_at.as_mut() {
                    t.push_str("（已过期）");
                }
            }
            if s.quitting
                || s.network_busy()
                || s.network_change
                    .is_none_or(|then| then.elapsed() < Duration::from_millis(350))
            {
                return (false, expired, s.probe_generation);
            }
            s.network_change = None;
            s.invalidate_probe();
            s.last_probe = None;
            if let Some(c) = &s.control {
                c.notify_network_change();
            }
            (s.stop.is_none(), true, s.probe_generation)
        });
        if refresh {
            let service = self.clone();
            thread::spawn(move || {
                let card = service.selected_adapter();
                service.with_state(|s| {
                    if s.probe_generation == generation && s.stop.is_none() && !s.network_busy() {
                        s.adapter_view = card
                            .as_ref()
                            .map(adapter_view)
                            .unwrap_or_else(unavailable_adapter_view);
                    }
                });
                service.publish();
            });
        } else if expired {
            self.publish();
        }
    }

    pub(super) fn refresh_after_write(&self) {
        let pending = network_recovery::has_pending();
        self.with_state(|s| {
            s.recovery_pending = pending;
            s.invalidate_probe();
        });
        self.refresh_adapter(None);
    }

    pub fn preview_network(
        &self,
        ip: &str,
        mask: &str,
        gateway: &str,
        dns: &str,
    ) -> Result<String, String> {
        self.prepare_network(Command::ApplyNetwork {
            ip: ip.into(),
            mask: mask.into(),
            gateway: gateway.into(),
            dns: dns.into(),
        })
        .map(|(text, _)| text)
    }

    fn restore_selection(
        &self,
        mode: RecoveryMode,
    ) -> (Option<adapter::AdapterInfo>, Option<String>) {
        let pinned_id = self.adapter_preference();
        let (editor, pending) = self.with_state(|s| (s.edit_adapter.clone(), s.recovery_pending));
        // Never substitute a new default route for a missing pinned interface.
        // A pending rollback belongs to its recorded target, even if offline.
        let card = editor.or_else(|| {
            if pending && mode == RecoveryMode::Previous {
                None
            } else {
                self.selected_adapter()
            }
        });
        (card, pinned_id)
    }

    /// Run on a worker because resolving a profile can involve system commands.
    pub fn prepare_network(
        &self,
        command: Command,
    ) -> Result<(String, NetworkConfirmation), String> {
        if self.is_isolated() || !self.state().can_start() {
            return Err("请先结束连接或其他操作".into());
        }
        let mut original_dns = String::new();
        let (summary, target) = match &command {
            Command::ApplyNetwork {
                ip,
                mask,
                gateway,
                dns,
            } => {
                let card = {
                    let s = self.state();
                    original_dns.clone_from(&s.original_dns);
                    s.edit_adapter.clone().ok_or("请先选择物理网卡")?
                };
                let config =
                    static_ipv4::Configuration::parse_edit(ip, mask, gateway, dns, &original_dns)?;
                network_recovery::preview_with_target(&card, &config)?
            }
            Command::SetDisableIpv6 { .. } => {
                let card = self
                    .selected_adapter()
                    .ok_or("未找到可用网卡，请刷新网络信息")?;
                let target = network_recovery::target_for(&card)?;
                (
                    format!("{} · {}", card.friendly_name, target.description()),
                    target,
                )
            }
            Command::RestoreNetwork { mode } => {
                let (card, pinned) = self.restore_selection(*mode);
                let target = network_recovery::restore_target(
                    card.as_ref(),
                    pinned.as_deref(),
                    restore_mode(*mode),
                )?;
                let name = card
                    .as_ref()
                    .map_or("备份网卡", |c| c.friendly_name.as_str());
                (format!("{} · {}", name, target.description()), target)
            }
            _ => return Err("不支持此网络操作".into()),
        };
        Ok((
            summary,
            NetworkConfirmation {
                command,
                target,
                original_dns,
            },
        ))
    }

    pub fn confirm_network(&self, preview: NetworkConfirmation) -> Snapshot {
        let NetworkConfirmation {
            command,
            target,
            original_dns,
        } = preview;
        match command {
            Command::ApplyNetwork {
                ip,
                mask,
                gateway,
                dns,
            } => self.apply_network(&ip, &mask, &gateway, &dns, Some((target, original_dns))),
            Command::SetDisableIpv6 { enabled } => self.set_disable_ipv6(enabled, Some(target)),
            Command::RestoreNetwork { mode } => self.restore_network(mode, Some(target)),
            _ => unreachable!("prepare_network accepts only network edits"),
        }
    }

    pub(super) fn restore_network(
        &self,
        mode: RecoveryMode,
        preview: Option<TargetIdentity>,
    ) -> Snapshot {
        let started = self.with_state(|s| {
            if !s.can_start() || self.is_isolated() {
                s.status_detail = "请先结束连接或当前操作，再恢复网络".into();
                return false;
            }
            s.cancel_auto_login();
            s.editor.busy = true;
            s.editor.message = "正在恢复并核验网络设置…".into();
            s.status_detail.clone_from(&s.editor.message);
            true
        });
        let snap = self.publish_snapshot();
        if !started {
            return snap;
        }
        let backend = self.clone();
        thread::spawn(move || {
            let (card, pinned_id) = backend.restore_selection(mode);
            let mode = restore_mode(mode);
            let result = match preview {
                Some(target) => network_recovery::restore_for_target(
                    card.as_ref(),
                    pinned_id.as_deref(),
                    mode,
                    &target,
                ),
                None => network_recovery::restore_for(card.as_ref(), pinned_id.as_deref(), mode),
            };
            backend.refresh_after_write();
            let save_error = result
                .as_ref()
                .ok()
                .and_then(|&v| backend.persist_disable_ipv6(v).err());
            backend.with_state(|s| {
                s.editor.busy = false;
                s.status_detail = match result {
                    Ok(disabled) => {
                        s.disable_ipv6 = disabled;
                        s.editor.visible = false;
                        s.edit_adapter = None;
                        save_error.map_or_else(
                            || "已核验并恢复网络设置".into(),
                            |e| format!("网络已恢复，但保存 IPv6 偏好失败，{e}"),
                        )
                    }
                    Err(e) => format!("恢复未完成，{e}"),
                };
                s.editor.message.clone_from(&s.status_detail);
            });
            backend.publish();
            backend.maybe_emit_exit_ready();
        });
        snap
    }
}
