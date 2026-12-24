//! Snapshot-to-window presentation and drafts retained only while in the tray.
use super::*;

pub(super) struct Draft {
    username: String,
    password: String,
    use_saved: bool,
    preview: Option<(String, [bool; 4])>,
    editor: Option<(String, [String; 4], [String; 4])>,
}

impl Draft {
    pub(super) fn capture(w: &AppWindow) -> Self {
        let editor = w.get_network_editor_visible().then(|| {
            let seed = w.get_editor_seed();
            (
                w.get_edit_adapter_name().to_string(),
                [
                    seed.ip.to_string(),
                    seed.mask.to_string(),
                    seed.gateway.to_string(),
                    seed.dns.to_string(),
                ],
                [
                    w.get_edit_ip().to_string(),
                    w.get_edit_mask().to_string(),
                    w.get_edit_gateway().to_string(),
                    w.get_edit_dns().to_string(),
                ],
            )
        });
        Self {
            username: w.get_username().to_string(),
            password: w.get_password().to_string(),
            use_saved: w.get_use_saved(),
            preview: (!w.get_preview_summary().is_empty()).then(|| {
                (
                    w.get_import_task().to_string(),
                    [
                        w.get_import_account(),
                        w.get_import_balance(),
                        w.get_import_mac(),
                        w.get_import_network(),
                    ],
                )
            }),
            editor,
        }
    }

    pub(super) fn restore_account(&self, w: &AppWindow) {
        if w.get_username().trim() != self.username.trim() {
            w.set_auto_login(false);
        }
        w.set_username(self.username.as_str().into());
        w.set_password(self.password.as_str().into());
        w.set_use_saved(self.use_saved);
    }

    pub(super) fn restore_editor(self, w: &AppWindow) {
        if let Some((task, [account, balance, mac, network])) = self.preview
            && w.get_import_task() == task.as_str()
            && !w.get_preview_summary().is_empty()
        {
            w.set_import_account(account);
            w.set_import_balance(balance);
            w.set_import_mac(mac);
            w.set_import_network(network && !w.get_session_active());
        }
        if let Some((adapter, seed, [ip, mask, gateway, dns])) = self.editor
            && w.get_network_editor_visible()
            && w.get_edit_adapter_name() == adapter.as_str()
        {
            let current = w.get_editor_seed();
            if current.ip == seed[0].as_str() {
                w.set_edit_ip(ip.into());
            }
            if current.mask == seed[1].as_str() {
                w.set_edit_mask(mask.into());
            }
            if current.gateway == seed[2].as_str() {
                w.set_edit_gateway(gateway.into());
            }
            if current.dns == seed[3].as_str() {
                w.set_edit_dns(dns.into());
            }
        }
    }
}

pub(super) fn mask_account(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    let mut chars = value.chars();
    if chars.clone().count() <= 4 {
        return "••••".into();
    }
    format!(
        "{}••••{}",
        chars.next().unwrap(),
        chars.next_back().unwrap()
    )
}

fn mask_ip(ip: &str) -> String {
    if let Ok(ip) = ip.parse::<std::net::Ipv4Addr>() {
        let [a, b, _, _] = ip.octets();
        format!("{a}.{b}.*.*")
    } else {
        "--".into()
    }
}

pub(super) fn apply_theme(w: &AppWindow, s: &Snapshot) {
    let index = match s.settings.theme.as_str() {
        "light" => 1,
        "dark" => 2,
        _ => 0,
    };
    w.set_theme_index(index);
    crate::appearance::load(w, s.settings.appearance);
    w.set_hide_after_login(s.settings.hide_after_login);
    let scheme = match std::env::var("DRCOM_THEME").as_deref() {
        Ok("light") => 1,
        Ok("dark") => 2,
        _ if index != 0 => index,
        _ => platform::scheme_hint().unwrap_or(0),
    };
    w.global::<crate::Theme>().set_scheme_override(scheme);
}

pub(super) fn apply_details(w: &AppWindow, s: &Snapshot) {
    let p = &s.probe;
    set_str_if_changed(w.get_balance_source(), &s.balance.source, |v| {
        w.set_balance_source(v)
    });
    let details = if s.recovery_pending {
        "上次网络修改未完成，请检查并恢复配置"
    } else if s.balance.source == "server" {
        "账号费用异常，请在自助平台确认服务状态"
    } else if p.busy {
        "正在检测网络…"
    } else if !s.adapter.available {
        "未找到可用网卡，请检查网络连接"
    } else if !s.adapter.mac_mismatch_warning.is_empty() {
        "登记 MAC 不匹配，请核对网卡及自助平台资料"
    } else if p.checked_at.as_ref().is_some_and(|v| v.contains("已过期")) {
        "检测结果已过期，请重新运行网络诊断"
    } else if p.campus_state == 3 {
        "校园网不可达，请核对网络参数"
    } else if p.ipv4_state == 1 || p.ipv6_state == 1 {
        "外网可用"
    } else if p.campus_state == 1 && p.ipv4_state == 3 {
        "校园网可用，外网连接失败"
    } else if p.campus_state == 1 {
        "校园网可用"
    } else {
        "尚未确认连通性，建议运行检测"
    };
    set_str_if_changed(
        w.get_checked_at(),
        p.checked_at.as_deref().unwrap_or("尚未检测"),
        |v| w.set_checked_at(v),
    );
    set_str_if_changed(w.get_conclusion(), details, |v| w.set_conclusion(v));
    let status = |state| match state {
        1 => "可用",
        2 => "异常",
        3 => "失败",
        4 => "关闭",
        _ => "未测",
    };
    let summary = if let Some(stamp) = p.checked_at.as_deref()
        && !stamp.contains("已过期")
    {
        format!(
            "校内 {}  ·  IPv4 {}  ·  IPv6 {}",
            status(p.campus_state),
            status(p.ipv4_state),
            status(p.ipv6_state)
        )
    } else {
        details.to_owned()
    };
    set_str_if_changed(w.get_connection_summary(), &summary, |v| {
        w.set_connection_summary(v)
    });
    set_str_if_changed(w.get_masked_ip(), &mask_ip(&s.adapter.ipv4), |v| {
        w.set_masked_ip(v)
    });
    set_str_if_changed(
        w.get_saved_account(),
        &mask_account(&s.settings.username),
        |v| w.set_saved_account(v),
    );
    set_str_if_changed(
        w.get_masked_session(),
        &mask_account(w.get_session_username().as_str()),
        |v| w.set_masked_session(v),
    );
    set_bool_if_changed(w.get_portal_consent(), s.settings.portal_consent, |v| {
        w.set_portal_consent(v)
    });
    set_bool_if_changed(w.get_recovery_pending(), s.recovery_pending, |v| {
        w.set_recovery_pending(v)
    });
    if let Some(v) = &s.import_preview {
        let task = v.task_id.to_string();
        if w.get_import_task() != task.as_str() {
            w.set_import_task(task.into());
            clear_preview(w);
        }
        if v.visible && w.get_preview_summary().is_empty() {
            let has_user = !v.username.is_empty();
            let has_network = [&v.ipv4, &v.mask, &v.gateway, &v.dns]
                .iter()
                .any(|f| !f.is_empty());
            let owner = if has_user {
                v.username.clone()
            } else {
                w.get_username().trim().into()
            };
            w.set_preview_owner(mask_account(&owner).into());
            w.set_preview_switch(
                has_user && !w.get_username().is_empty() && owner != w.get_username().trim(),
            );
            w.set_preview_has_user(has_user);
            w.set_preview_has_balance(!v.balance.is_empty());
            w.set_preview_has_mac(!v.mac.is_empty());
            w.set_preview_has_network(has_network);
            w.set_import_account(has_user);
            w.set_import_balance(has_user && !v.balance.is_empty());
            w.set_import_mac(has_user && !v.mac.is_empty());
            w.set_import_network(has_network && !s.connection.session_active);
            let mut fields = vec![v.message.clone()];
            if !v.balance.is_empty() {
                fields.push(format!("余额 {} 元", v.balance));
            }
            if !v.mac.is_empty() {
                fields.push(format!("登记 MAC {}", mask_account(&v.mac)));
            }
            for (label, field) in [
                ("IPv4", &v.ipv4),
                ("子网掩码", &v.mask),
                ("网关", &v.gateway),
                ("DNS", &v.dns),
            ] {
                if !field.is_empty() {
                    fields.push(format!("{label} {}", mask_ip(field)));
                }
            }
            w.set_preview_summary(fields.join("\n").into());
        }
        w.set_import_visible(v.busy || v.visible);
    } else if w.get_import_visible() {
        w.set_import_visible(false);
        w.set_import_task("".into());
        clear_preview(w);
    }
}

fn clear_preview(w: &AppWindow) {
    w.set_preview_summary("".into());
    w.set_preview_owner("".into());
    w.set_preview_switch(false);
    w.set_preview_has_balance(false);
    w.set_preview_has_mac(false);
    w.set_preview_has_network(false);
    w.set_preview_has_user(false);
    w.set_import_account(false);
    w.set_import_network(false);
    w.set_import_mac(false);
    w.set_import_balance(false);
}
