//! Reports use a closed set of fields. In particular, neither protocol notes
//! nor free-form messages from a server are safe to copy to a public issue.
use super::*;
use std::net::IpAddr;

fn addresses(value: &str, full: bool) -> String {
    let known: Vec<_> = value
        .split([',', '，', ' '])
        .filter_map(|part| part.trim().parse::<IpAddr>().ok())
        .map(|ip| match ip {
            _ if full => ip.to_string(),
            IpAddr::V4(v4) => format!("{}.***.***.***", v4.octets()[0]),
            IpAddr::V6(v6) => format!("{:x}:****:****:…", v6.segments()[0]),
        })
        .collect();
    if known.is_empty() {
        "--".into()
    } else {
        known.join(", ")
    }
}

fn mac(value: &str, full: bool) -> String {
    let mut bytes = value.split([':', '-']);
    if bytes.clone().count() != 6
        || !bytes.all(|v| v.len() == 2 && v.bytes().all(|x| x.is_ascii_hexdigit()))
    {
        return "--".into();
    }
    if full {
        value.to_owned()
    } else {
        format!("{}:**:**:**:**:**", &value[..2])
    }
}

fn summary(log: &str) -> String {
    let safe = [
        "登录成功",
        "请求退出",
        "已发送下线报文",
        "已禁用当前网卡 IPv6",
        "已恢复当前网卡 IPv6",
    ];
    log.lines()
        .filter_map(|line| {
            let (at, event) = line.split_once("] ")?;
            if !safe.contains(&event)
                || !at.starts_with('[')
                || !at[1..]
                    .bytes()
                    .all(|c| c.is_ascii_digit() || b"- :".contains(&c))
            {
                return None;
            }
            Some(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Service {
    /// Only the local UI can explicitly request the fuller report. The v1
    /// diagnostics command always returns the shareable version.
    pub fn diagnostics_text(&self, full: bool) -> String {
        let view = self.snapshot();
        let a = &view.adapter;
        let f = &view.failure;
        let p = &view.probe;
        let code = if f.code.len() < 64
            && f.code
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            f.code.as_str()
        } else {
            "--"
        };
        let report = format!(
            "DrCom 校园网助手 {}  {} / {}\n检测结果生成时间：{}\n当前状态：{}\n错误阶段：{}\n错误码：{}\n问题来源：{}\nIPv4：{}\nMAC：{}\n网关：{}\nDNS：{}\nIPv6：{}\n校内 / 公网 IPv4 / IPv6：{} / {} / {}\n网络恢复待处理：{}\n本次运行的诊断摘要：{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            event_log::timestamp(),
            view.connection.state_text,
            f.stage,
            code,
            f.source,
            addresses(&a.ipv4, full),
            mac(&a.mac, full),
            addresses(&a.gateway, full),
            addresses(&a.dns, full),
            addresses(&a.ipv6, full),
            p.campus_state,
            p.ipv4_state,
            p.ipv6_state,
            view.recovery_pending,
            if full {
                summary(&event_log::tail(40))
            } else {
                "已隐藏自由文本、路径和日志".to_owned()
            }
        );
        if !full {
            return report;
        }
        let path = if self.is_isolated() {
            None
        } else {
            config::discover()
        };
        let mut report = format!(
            "{report}\n认证服务器：{:?}\n配置文件：{}",
            self.inner.settings.servers_or_env(),
            path.map(|p| p.display().to_string())
                .unwrap_or_else(|| "使用默认设置".to_owned())
        );
        let state = self.state();
        for sensitive in [
            state.active_username.as_str(),
            state.editing.as_str(),
            &self.inner.settings.account,
            &self.inner.settings.password,
        ]
        .into_iter()
        .chain(
            state
                .remembered
                .iter()
                .flat_map(|p| [p.username.as_str(), p.password.as_str()]),
        ) {
            if !sensitive.is_empty() {
                report = report.replace(sensitive, "***");
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_drop_unknown_text_and_mask_addresses() {
        let service = Service::new(ServiceOptions::for_test());
        service.with_state(|s| {
            s.adapter_view.ipv4 = "10.12.34.56".into();
            s.adapter_view.ipv6 = "2001:db8::1".into();
            s.adapter_view.mac = "AA:BB:CC:DD:EE:FF".into();
            s.failure.message = "http://login/?id=secret".into();
            s.probe.detail = "password=secret".into();
        });
        let safe = service.diagnostics_text(false);
        let full = service.diagnostics_text(true);
        for literal in ["10.12.34.56", "2001:db8::1", "AA:BB:CC:DD:EE:FF"] {
            assert!(!safe.contains(literal));
            assert!(full.contains(literal));
        }
        assert!(!safe.contains("secret") && !full.contains("secret"));
        assert_eq!(
            summary("[11:22] 登录成功\n[23:11] http://secret\n[bad] 请求退出"),
            "[11:22] 登录成功"
        );
    }
}
