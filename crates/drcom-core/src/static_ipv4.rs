//! Validated static IPv4 edits, executed only after the user presses Apply.
//! Linux reuses origin/linux's NetworkManager argument-vector approach, selecting
//! active profiles by UUID rather than ambiguous connection names. No shell/sudo.
#[cfg(any(windows, test))]
use base64::{Engine, engine::general_purpose::STANDARD};
use std::net::Ipv4Addr;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod network_manager;

/// Whether this platform implements static IPv4 editing and has the required
/// system utilities. This does not grant permission to change network settings.
pub fn is_supported() -> bool {
    unsupported_reason().is_none()
}

pub fn unsupported_reason() -> Option<&'static str> {
    #[cfg(windows)]
    return None;
    #[cfg(target_os = "linux")]
    return network_manager::unavailable_reason();
    #[cfg(target_os = "macos")]
    return macos::unavailable_reason();
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    Some("当前平台不支持应用内静态 IPv4 设置；请在系统网络设置中配置")
}

#[derive(Debug)]
pub struct Configuration {
    address: Ipv4Addr,
    mask: Ipv4Addr,
    gateway: Ipv4Addr,
    dns: Option<Ipv4Addr>,
}

impl Configuration {
    pub fn parse(address: &str, mask: &str, gateway: &str, dns: &str) -> Result<Self, String> {
        Self::parse_fields(address, mask, gateway, Some(dns))
    }

    /// Only a changed, nonempty DNS field requests replacement of the resolver list.
    /// An existing resolver may be a local stub or there may be no IPv4 resolver.
    pub fn parse_edit(
        address: &str,
        mask: &str,
        gateway: &str,
        dns: &str,
        original_dns: &str,
    ) -> Result<Self, String> {
        let dns = dns.trim();
        Self::parse_fields(
            address,
            mask,
            gateway,
            (!dns.is_empty() && dns != original_dns).then_some(dns),
        )
    }

    fn parse_fields(
        address: &str,
        mask: &str,
        gateway: &str,
        dns: Option<&str>,
    ) -> Result<Self, String> {
        fn parse(value: &str, label: &str) -> Result<Ipv4Addr, String> {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(format!("{label} 不能为空"));
            }
            trimmed
                .parse()
                .map_err(|_| format!("{label}「{trimmed}」不是有效的 IPv4 地址"))
        }
        fn unicast(ip: Ipv4Addr) -> bool {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && ip.octets()[0] != 0
                && ip.octets()[0] < 224
        }
        let config = Self {
            address: parse(address, "IPv4 地址")?,
            mask: parse(mask, "子网掩码")?,
            gateway: parse(gateway, "网关")?,
            dns: dns.map(|value| parse(value, "DNS")).transpose()?,
        };
        let mask = u32::from(config.mask);
        let prefix = mask.leading_ones();
        if prefix == 0 || prefix > 30 || mask != u32::MAX << (32 - prefix) {
            return Err(format!(
                "子网掩码「{}」必须连续，支持 /1 到 /30",
                config.mask
            ));
        }
        for (ip, label) in [(config.address, "IPv4 地址"), (config.gateway, "网关")]
            .into_iter()
            .chain(config.dns.map(|ip| (ip, "DNS")))
        {
            if !unicast(ip) {
                return Err(format!("{label}「{ip}」必须是有效单播 IPv4 地址"));
            }
        }
        let host = u32::from(config.address) & !mask;
        let gateway_host = u32::from(config.gateway) & !mask;
        if host == 0 || host == !mask {
            return Err(format!(
                "IPv4 地址「{}」不能是子网（{}）的网络地址或广播地址",
                config.address, config.mask
            ));
        }
        if gateway_host == 0 || gateway_host == !mask {
            return Err(format!(
                "网关「{}」不能是子网（{}）的网络地址或广播地址",
                config.gateway, config.mask
            ));
        }
        if config.address == config.gateway {
            return Err(format!(
                "网关「{}」不能与 IPv4 地址「{}」相同",
                config.gateway, config.address
            ));
        }
        if u32::from(config.address) & mask != u32::from(config.gateway) & mask {
            return Err(format!(
                "网关「{}」必须与 IPv4 地址「{}」（掩码 {}）处于同一子网",
                config.gateway, config.address, config.mask
            ));
        }
        Ok(config)
    }

    #[cfg(any(windows, test))]
    fn script(&self, adapter_name: &str) -> String {
        let adapter = STANDARD.encode(adapter_name.as_bytes());
        let mut script = format!(
            r#"$ErrorActionPreference = 'Stop'
$adapter = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{adapter}'))
& "$env:SystemRoot\System32\netsh.exe" interface ipv4 set address "name=$adapter" static {} {} {} 1
if ($LASTEXITCODE -ne 0) {{ exit 10 }}"#,
            self.address, self.mask, self.gateway
        );
        if let Some(dns) = self.dns {
            script.push_str(&format!(r#"
& "$env:SystemRoot\System32\netsh.exe" interface ipv4 set dnsservers "name=$adapter" static {dns} primary validate=no
if ($LASTEXITCODE -ne 0) {{ exit 11 }}"#));
        }
        script.push_str("\nexit 0");
        script
    }

    /// Apply only in response to an explicit action, using the captured physical adapter.
    pub fn apply_to_adapter(&self, adapter: &crate::adapter::AdapterInfo) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        return macos::apply(
            macos::AdapterSelector::BsdDevice(&adapter.stable_id),
            macos::Operation::Ipv4(self),
        );
        #[cfg(not(target_os = "macos"))]
        self.apply(&adapter.friendly_name)
    }

    /// Apply by name. Prefer `apply_to_adapter` when the physical adapter is available.
    pub fn apply(&self, adapter_name: &str) -> Result<(), String> {
        if adapter_name.trim().is_empty() || adapter_name.chars().any(char::is_control) {
            return Err("网卡名称无效，未修改任何 IPv4 设置".into());
        }
        #[cfg(windows)]
        {
            match crate::system::run_elevated_powershell(&self.script(adapter_name))? {
                Some(0) => Ok(()),
                Some(10) => Err("IPv4 地址设置失败，请检查地址和网卡状态".into()),
                Some(11) => Err(
                    "IPv4 地址已修改，但 DNS 设置失败；请重试或打开 Windows 网络设置检查".into(),
                ),
                _ => Err("网络设置未完成，管理员授权可能已取消".into()),
            }
        }
        #[cfg(target_os = "linux")]
        {
            network_manager::apply(self, adapter_name)
        }
        #[cfg(target_os = "macos")]
        {
            macos::apply(
                macos::AdapterSelector::HardwarePortOrBsdDevice(adapter_name),
                macos::Operation::Ipv4(self),
            )
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            Err(unsupported_reason()
                .unwrap_or("当前平台不支持静态 IPv4 设置")
                .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_subnets_and_command_text() {
        assert!(Configuration::parse("10.0.0.8", "255.255.255.0", "10.0.0.1", "1.1.1.1").is_ok());
        let bad_ip = Configuration::parse("10.0.0.8; exit", "255.255.255.0", "10.0.0.1", "1.1.1.1")
            .unwrap_err();
        assert!(bad_ip.contains("IPv4 地址") && bad_ip.contains("10.0.0.8; exit"));
        let bad_mask =
            Configuration::parse("10.0.0.8", "255.0.255.0", "10.0.0.1", "1.1.1.1").unwrap_err();
        assert!(bad_mask.contains("子网掩码") && bad_mask.contains("255.0.255.0"));
        let bad_gw =
            Configuration::parse("10.0.0.8", "255.255.255.0", "10.1.0.1", "1.1.1.1").unwrap_err();
        assert!(bad_gw.contains("网关") && bad_gw.contains("10.1.0.1"));
        let bad_broadcast =
            Configuration::parse("10.0.0.255", "255.255.255.0", "10.0.0.1", "1.1.1.1").unwrap_err();
        assert!(bad_broadcast.contains("IPv4 地址") && bad_broadcast.contains("10.0.0.255"));
        let bad_dns =
            Configuration::parse("10.0.0.8", "255.255.255.0", "10.0.0.1", "127.0.0.1").unwrap_err();
        assert!(bad_dns.contains("DNS") && bad_dns.contains("127.0.0.1"));
        let empty = Configuration::parse("", "255.255.255.0", "10.0.0.1", "1.1.1.1").unwrap_err();
        assert!(empty.contains("IPv4 地址") && empty.contains("不能为空"));
    }
    #[test]
    fn editing_an_address_leaves_unchanged_resolvers_alone() {
        let edit = |value, original| {
            Configuration::parse_edit("10.0.0.8", "255.255.255.0", "10.0.0.1", value, original)
        };
        for (value, original) in [
            ("", ""),
            ("", "1.1.1.1"),
            (" 1.1.1.1 ", "1.1.1.1"),
            ("127.0.0.53", "127.0.0.53"),
        ] {
            let config = edit(value, original).unwrap();
            assert!(config.dns.is_none());
            assert!(!config.script("Ethernet").contains("set dnsservers"));
        }
        assert!(edit("bad", "1.1.1.1").is_err());
        assert!(
            edit("8.8.8.8", "1.1.1.1")
                .unwrap()
                .script("Ethernet")
                .contains("static 8.8.8.8 primary")
        );
        assert!(Configuration::parse("10.0.0.8", "255.255.255.0", "10.0.0.1", "").is_err());
    }

    #[test]
    fn adapter_names_cannot_inject_powershell() {
        let config =
            Configuration::parse("10.0.0.8", "255.255.255.0", "10.0.0.1", "1.1.1.1").unwrap();
        let script = config.script("Ethernet'; exit 99; #");
        assert!(!script.contains("exit 99"));
        assert!(script.contains("static 10.0.0.8 255.255.255.0 10.0.0.1"));
    }
}
