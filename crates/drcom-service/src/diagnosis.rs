//! Pre-flight diagnosis for user input, `drcom.ini` config, and physical
//! network adapters before any authentication packet is sent.

use std::net::Ipv4Addr;

use drcom_core::adapter::{AdapterInfo, PhysicalAdapterStatus};
use drcom_core::config::ClientConfig;
use drcom_core::reference_login::{ACCOUNT_FIELD_LEN, MAX_PASSWORD_LEN};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiagnosisIssue {
    pub source: &'static str,
    pub stage: &'static str,
    pub code: &'static str,
    pub message: String,
    pub status_detail: String,
}

impl DiagnosisIssue {
    fn new(
        source: &'static str,
        stage: &'static str,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        let message = message.into();
        Self {
            source,
            stage,
            code,
            status_detail: message.clone(),
            message,
        }
    }

    fn with_status(mut self, status_detail: impl Into<String>) -> Self {
        self.status_detail = status_detail.into();
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreflightReport {
    pub adapter: AdapterInfo,
    pub servers: Vec<Ipv4Addr>,
    pub warnings: Vec<String>,
}

/// Validates user credentials in settings (only non-empty fields are checked so
/// users can clear fields when saving without auto-login).
pub(crate) fn validate_settings_input(username: &str, password: &str) -> Result<(), String> {
    if !username.is_empty() {
        check_username_syntax(username).map_err(|issue| issue.message)?;
    }
    if !password.is_empty() {
        check_password_syntax(password).map_err(|issue| issue.message)?;
    }
    Ok(())
}

/// Runs deterministic pre-flight diagnosis across user input, configuration,
/// and physical adapter state before starting a `LoginSession`.
pub(crate) fn diagnose_login_preflight(
    username: &str,
    password: &str,
    settings: &ClientConfig,
    startup_config_error: Option<&str>,
    env_server_raw: Option<&str>,
    adapters: &[AdapterInfo],
    physical_statuses: &[PhysicalAdapterStatus],
) -> Result<PreflightReport, DiagnosisIssue> {
    // 1. User input checks (never include raw password in errors/logs).
    if username.chars().any(char::is_control) {
        return Err(DiagnosisIssue::new(
            "用户输入",
            "账号检查",
            "INPUT-USERNAME-CONTROL",
            "账号包含换行或制表符等控制字符｜请删除不可见控制字符后重新输入",
        ));
    }
    let trimmed_username = username.trim();
    if trimmed_username.is_empty() || password.is_empty() {
        return Err(DiagnosisIssue::new(
            "用户输入",
            "输入检查",
            "INPUT-EMPTY",
            "请先填写账号和密码",
        )
        .with_status("请先填写账号和密码"));
    }
    if username != trimmed_username {
        return Err(DiagnosisIssue::new(
            "用户输入",
            "账号检查",
            "INPUT-USERNAME-WHITESPACE",
            "账号首尾包含多余空格｜请删除账号前后的空格后重试",
        ));
    }
    check_username_syntax(trimmed_username)?;
    check_password_syntax(password)?;

    // 2. Configuration (`drcom.ini` / env / ports / servers).
    if let Some(complaint) = startup_config_error {
        return Err(DiagnosisIssue::new(
            "配置文件",
            "配置加载",
            "CONFIG-INI",
            format!("{complaint}｜请修正或移除错误的 drcom.ini 后重启客户端"),
        ));
    }
    if settings.server_port == Some(0) {
        return Err(DiagnosisIssue::new(
            "配置文件",
            "端口配置",
            "CONFIG-PORT",
            "配置文件中的 svr_port 不能为 0｜请修改为 61440 或删除该行使用默认端口",
        ));
    }
    if settings.servers.is_empty()
        && let Some(raw) = env_server_raw
        && !raw.trim().is_empty()
        && parse_env_servers(raw).is_err()
    {
        return Err(DiagnosisIssue::new(
            "配置文件",
            "环境变量配置",
            "CONFIG-ENV-SERVER",
            format!("环境变量 DRCOM_SERVER「{raw}」不是有效的 IPv4 地址｜请修正后重试"),
        ));
    }
    let servers = resolve_servers(settings, env_server_raw);
    if servers.is_empty() {
        return Err(DiagnosisIssue::new(
            "配置文件",
            "服务器配置",
            "CONFIG-AUTH-SERVER",
            "没有可用的认证服务器地址｜请在 drcom.ini 中配置有效的 auth_server",
        ));
    }
    if let Some(bad_server) = servers
        .iter()
        .find(|ip| ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
    {
        return Err(DiagnosisIssue::new(
            "配置文件",
            "服务器配置",
            "CONFIG-AUTH-SERVER",
            format!("认证服务器地址「{bad_server}」无效｜请修正 drcom.ini 中的 auth_server"),
        ));
    }

    // 3. Adapter & local_ip match.
    let selected = if let Some(configured_ip) = settings.local_ip {
        if let Some(found) = adapters.iter().find(|item| item.ipv4 == configured_ip) {
            found.clone()
        } else if !adapters.is_empty() {
            let detected = adapters
                .iter()
                .map(|a| format!("{} ({})", a.friendly_name, a.ipv4))
                .collect::<Vec<_>>()
                .join("、");
            return Err(DiagnosisIssue::new(
                "配置文件",
                "网卡配置",
                "CONFIG-LOCAL-IP",
                format!(
                    "drcom.ini 中的 local_ip（{configured_ip}）未匹配到任何已连接物理网卡（当前检测到：{detected}）｜请修正或删除 local_ip"
                ),
            ));
        } else {
            return Err(no_usable_adapter_issue(physical_statuses));
        }
    } else if let Some(first) = adapters.first() {
        first.clone()
    } else {
        return Err(no_usable_adapter_issue(physical_statuses));
    };

    // 4. Gateway & DNS checks.
    let has_ipv4_gateway = selected.details.gateways.iter().any(|ip| ip.is_ipv4());
    let server_same_subnet = servers
        .iter()
        .any(|server| same_subnet(selected.ipv4, selected.details.subnet_mask, *server));
    let mut warnings = Vec::new();
    if !has_ipv4_gateway {
        if !server_same_subnet {
            return Err(DiagnosisIssue::new(
                "网卡配置",
                "网关检查",
                "NET-NO-GATEWAY",
                format!(
                    "网卡「{}」（{}）缺少默认网关，无法路由至校园认证服务器或外网｜请打开「网络 -> 静态 IP」填写网关，或检查 DHCP 是否正常",
                    selected.friendly_name, selected.ipv4
                ),
            ));
        }
        warnings.push(format!(
            "网卡「{}」缺少默认网关，认证后可能无法访问跨网段资源",
            selected.friendly_name
        ));
    }
    if selected.details.dns.is_empty() {
        warnings.push(format!(
            "网卡「{}」未配置 DNS 服务器，认证成功后可能无法解析域名，可在「网络 -> 静态 IP」中设置 DNS",
            selected.friendly_name
        ));
    }

    Ok(PreflightReport {
        adapter: selected,
        servers,
        warnings,
    })
}

fn check_username_syntax(username: &str) -> Result<(), DiagnosisIssue> {
    if username.chars().any(char::is_control) {
        return Err(DiagnosisIssue::new(
            "用户输入",
            "账号检查",
            "INPUT-USERNAME-CONTROL",
            "账号包含换行或制表符等控制字符｜请删除不可见控制字符后重新输入",
        ));
    }
    if username.len() > ACCOUNT_FIELD_LEN {
        let cjk_hint = if !username.is_ascii() {
            "（含中文或全角字符，UTF-8 每个中文占 3 字节）"
        } else {
            ""
        };
        return Err(DiagnosisIssue::new(
            "用户输入",
            "账号检查",
            "INPUT-USERNAME-TOO-LONG",
            format!(
                "账号长度超出上限：当前 {} 字节，协议最多支持 {} 字节{cjk_hint}｜请核对是否误填了其他内容",
                username.len(),
                ACCOUNT_FIELD_LEN
            ),
        ));
    }
    Ok(())
}

fn check_password_syntax(password: &str) -> Result<(), DiagnosisIssue> {
    if password.chars().any(char::is_control) {
        return Err(DiagnosisIssue::new(
            "用户输入",
            "密码检查",
            "INPUT-PASSWORD-CONTROL",
            "密码包含换行、制表符等控制字符｜请重新输入密码（勿带入回车或制表符）",
        ));
    }
    if password.len() > MAX_PASSWORD_LEN {
        let non_ascii_hint = if !password.is_ascii() {
            "（包含非 ASCII 字符，按 UTF-8 字节计算）"
        } else {
            ""
        };
        return Err(DiagnosisIssue::new(
            "用户输入",
            "密码检查",
            "INPUT-PASSWORD-TOO-LONG",
            format!(
                "密码长度超出上限：当前 {} 字节，协议最多支持 {} 字节{non_ascii_hint}｜请检查是否误填了其他密码",
                password.len(),
                MAX_PASSWORD_LEN
            ),
        ));
    }
    Ok(())
}

fn no_usable_adapter_issue(physical_statuses: &[PhysicalAdapterStatus]) -> DiagnosisIssue {
    if let Some(apipa) = physical_statuses.iter().find(|s| s.is_apipa) {
        let addr = apipa
            .ipv4
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "169.254.x.x".into());
        return DiagnosisIssue::new(
            "网卡配置",
            "网卡地址",
            "NET-APIPA",
            format!(
                "网卡「{}」仅获取到自动保留地址 {addr}（169.254.x.x），DHCP 未分配有效 IP｜请检查网线/Wi-Fi，或在「网络 -> 静态 IP」中配置固定地址",
                apipa.friendly_name
            ),
        );
    }
    if let Some(no_ip) = physical_statuses.iter().find(|s| s.ipv4.is_none()) {
        return DiagnosisIssue::new(
            "网卡配置",
            "网卡地址",
            "NET-NO-IPV4",
            format!(
                "网卡「{}」已连接但尚未获取到 IPv4 地址｜请稍候重试，或在「网络 -> 静态 IP」中手动设置",
                no_ip.friendly_name
            ),
        );
    }
    DiagnosisIssue::new(
        "网卡配置",
        "网卡检测",
        "NET-NO-ADAPTER",
        "没有找到可用的校园网物理网卡｜请插好网线或连接校园 Wi-Fi 后点击“刷新”",
    )
}

fn parse_env_servers(raw: &str) -> Result<Vec<Ipv4Addr>, ()> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        out.push(part.parse::<Ipv4Addr>().map_err(|_| ())?);
    }
    if out.is_empty() { Err(()) } else { Ok(out) }
}

fn resolve_servers(settings: &ClientConfig, env_server_raw: Option<&str>) -> Vec<Ipv4Addr> {
    if !settings.servers.is_empty() {
        return settings.servers.clone();
    }
    if let Some(raw) = env_server_raw
        && let Ok(parsed) = parse_env_servers(raw)
    {
        return parsed;
    }
    drcom_core::config::BUILTIN_SERVERS.to_vec()
}

fn same_subnet(local: Ipv4Addr, mask: Option<Ipv4Addr>, target: Ipv4Addr) -> bool {
    let Some(mask) = mask else {
        return false;
    };
    let mask_bits = u32::from(mask);
    (u32::from(local) & mask_bits) == (u32::from(target) & mask_bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use drcom_core::adapter::NetworkDetails;
    use std::net::IpAddr;

    fn adapter_with(
        name: &str,
        ip: Ipv4Addr,
        gateways: Vec<IpAddr>,
        dns: Vec<IpAddr>,
    ) -> AdapterInfo {
        AdapterInfo {
            stable_id: name.into(),
            friendly_name: name.into(),
            description: "Test Adapter".into(),
            ipv4: ip,
            mac: 0x1122_3344_5566,
            is_wireless: false,
            has_gateway: !gateways.is_empty(),
            interface_index: 7,
            details: NetworkDetails {
                subnet_mask: Some(Ipv4Addr::new(255, 255, 255, 0)),
                ipv6: vec![],
                gateways,
                dns,
            },
        }
    }

    fn good_adapter() -> AdapterInfo {
        adapter_with(
            "以太网",
            Ipv4Addr::new(10, 100, 61, 20),
            vec![IpAddr::V4(Ipv4Addr::new(10, 100, 61, 1))],
            vec![IpAddr::V4(Ipv4Addr::new(10, 10, 10, 10))],
        )
    }

    #[test]
    fn diagnoses_username_and_password_errors_precisely() {
        let cfg = ClientConfig::default();
        let adapters = [good_adapter()];

        let empty =
            diagnose_login_preflight("  ", "secret", &cfg, None, None, &adapters, &[]).unwrap_err();
        assert_eq!(empty.source, "用户输入");
        assert_eq!(empty.status_detail, "请先填写账号和密码");

        let ws = diagnose_login_preflight(" 20230001 ", "secret", &cfg, None, None, &adapters, &[])
            .unwrap_err();
        assert_eq!(ws.source, "用户输入");
        assert_eq!(ws.code, "INPUT-USERNAME-WHITESPACE");

        let ctrl_u =
            diagnose_login_preflight("2023\n0001", "secret", &cfg, None, None, &adapters, &[])
                .unwrap_err();
        assert_eq!(ctrl_u.code, "INPUT-USERNAME-CONTROL");

        let cjk_long = "张三".repeat(7); // 42 UTF-8 bytes > 36
        let long_u =
            diagnose_login_preflight(&cjk_long, "secret", &cfg, None, None, &adapters, &[])
                .unwrap_err();
        assert_eq!(long_u.source, "用户输入");
        assert!(long_u.message.contains("42 字节"));
        assert!(long_u.message.contains("36 字节"));
        assert!(long_u.message.contains("中文"));

        let ctrl_p =
            diagnose_login_preflight("20230001", "sec\tret", &cfg, None, None, &adapters, &[])
                .unwrap_err();
        assert_eq!(ctrl_p.code, "INPUT-PASSWORD-CONTROL");

        let long_p = diagnose_login_preflight(
            "20230001",
            &"x".repeat(20),
            &cfg,
            None,
            None,
            &adapters,
            &[],
        )
        .unwrap_err();
        assert_eq!(long_p.source, "用户输入");
        assert!(long_p.message.contains("20 字节"));
        assert!(long_p.message.contains("16 字节"));
    }

    #[test]
    fn diagnoses_config_local_ip_port_and_env_errors() {
        let adapters = [good_adapter()];

        let ini_err = diagnose_login_preflight(
            "20230001",
            "secret",
            &ClientConfig::default(),
            Some("配置文件 drcom.ini 无效"),
            None,
            &adapters,
            &[],
        )
        .unwrap_err();
        assert_eq!(ini_err.source, "配置文件");
        assert_eq!(ini_err.code, "CONFIG-INI");

        let bad_port = ClientConfig {
            server_port: Some(0),
            ..Default::default()
        };
        assert_eq!(
            diagnose_login_preflight("20230001", "secret", &bad_port, None, None, &adapters, &[])
                .unwrap_err()
                .code,
            "CONFIG-PORT"
        );

        let bad_env = diagnose_login_preflight(
            "20230001",
            "secret",
            &ClientConfig::default(),
            None,
            Some("not-an-ip"),
            &adapters,
            &[],
        )
        .unwrap_err();
        assert_eq!(bad_env.source, "配置文件");
        assert_eq!(bad_env.code, "CONFIG-ENV-SERVER");

        let mismatch = ClientConfig {
            local_ip: Some(Ipv4Addr::new(192, 168, 99, 99)),
            ..Default::default()
        };
        let err =
            diagnose_login_preflight("20230001", "secret", &mismatch, None, None, &adapters, &[])
                .unwrap_err();
        assert_eq!(err.source, "配置文件");
        assert_eq!(err.code, "CONFIG-LOCAL-IP");
        assert!(err.message.contains("192.168.99.99"));
        assert!(err.message.contains("10.100.61.20"));
    }

    #[test]
    fn diagnoses_apipa_missing_adapter_missing_gateway_and_dns_warning() {
        let cfg = ClientConfig::default();

        let no_nic =
            diagnose_login_preflight("20230001", "secret", &cfg, None, None, &[], &[]).unwrap_err();
        assert_eq!(no_nic.source, "网卡配置");
        assert_eq!(no_nic.code, "NET-NO-ADAPTER");

        let apipa = diagnose_login_preflight(
            "20230001",
            "secret",
            &cfg,
            None,
            None,
            &[],
            &[PhysicalAdapterStatus {
                friendly_name: "WLAN".into(),
                ipv4: Some(Ipv4Addr::new(169, 254, 12, 34)),
                is_apipa: true,
            }],
        )
        .unwrap_err();
        assert_eq!(apipa.source, "网卡配置");
        assert_eq!(apipa.code, "NET-APIPA");
        assert!(apipa.message.contains("169.254.12.34"));
        assert!(apipa.message.contains("静态 IP"));

        let no_gw = adapter_with(
            "以太网",
            Ipv4Addr::new(49, 140, 1, 10),
            vec![],
            vec![IpAddr::V4(Ipv4Addr::new(10, 10, 10, 10))],
        );
        let gw_err =
            diagnose_login_preflight("20230001", "secret", &cfg, None, None, &[no_gw], &[])
                .unwrap_err();
        assert_eq!(gw_err.source, "网卡配置");
        assert_eq!(gw_err.code, "NET-NO-GATEWAY");
        assert!(gw_err.message.contains("静态 IP"));

        let no_dns = adapter_with(
            "以太网",
            Ipv4Addr::new(10, 100, 61, 20),
            vec![IpAddr::V4(Ipv4Addr::new(10, 100, 61, 1))],
            vec![],
        );
        let report =
            diagnose_login_preflight("20230001", "secret", &cfg, None, None, &[no_dns], &[])
                .unwrap();
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("DNS"));
    }
}
