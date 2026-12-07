//! Cross-platform IPv6 toggle for the active campus physical adapter.
//!
//! Default-OFF in application preferences; applied only on explicit user action.

#[cfg(any(windows, test))]
use base64::{Engine, engine::general_purpose::STANDARD};

/// Whether this platform supports toggling IPv6 in-app.
pub fn is_supported() -> bool {
    unsupported_reason().is_none()
}

/// Human-readable reason when the current platform cannot toggle IPv6 in-app.
pub fn unsupported_reason() -> Option<&'static str> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(reason) = crate::static_ipv4::network_manager::unavailable_reason() {
            return Some(reason);
        }
        if crate::static_ipv4::network_manager::pkexec().is_none() {
            return Some("未找到系统 pkexec；请在系统网络设置中调整 IPv6");
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        if crate::adapter::command::system_program("networksetup").is_ok() {
            None
        } else {
            Some("未找到系统 networksetup；请在系统网络设置中调整 IPv6")
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Some("当前平台不支持应用内 IPv6 开关；请在系统网络设置中调整")
    }
}

/// Enables or disables IPv6 on `adapter_name` using native platform elevation.
pub fn apply(adapter_name: &str, disable: bool) -> Result<(), String> {
    validate_adapter_name(adapter_name)?;

    #[cfg(windows)]
    {
        let script = windows_script(adapter_name, disable);
        match crate::system::run_elevated_powershell(&script)? {
            Some(0) => Ok(()),
            Some(10) => Err(if disable {
                "禁用网卡 IPv6 绑定失败，请检查网卡状态或权限".into()
            } else {
                "恢复网卡 IPv6 绑定失败，请检查网卡状态或权限".into()
            }),
            Some(11) => {
                Err("已恢复 IPv6 绑定，但启用路由发现失败；请重试或检查 Windows 网络设置".into())
            }
            _ => Err("IPv6 设置未完成，管理员授权可能已取消".into()),
        }
    }

    #[cfg(target_os = "linux")]
    {
        use crate::static_ipv4::network_manager;
        let nmcli = network_manager::nmcli()
            .ok_or_else(|| unsupported_reason().unwrap_or("nmcli 不可用").to_string())?;
        let pkexec = network_manager::pkexec()
            .ok_or_else(|| unsupported_reason().unwrap_or("pkexec 不可用").to_string())?;
        let uuid = network_manager::active_uuid_for_device(&nmcli, adapter_name)?;
        network_manager::run_pkexec_nmcli(&pkexec, &nmcli, &linux_modify_arguments(&uuid, disable))
            .map_err(|error| format!("IPv6 连接配置未完成：{error}"))?;
        network_manager::run_pkexec_nmcli(
            &pkexec,
            &nmcli,
            &network_manager::activate_arguments(&uuid),
        )
        .map_err(|error| format!("IPv6 配置已保存，但重新激活连接失败：{error}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        use std::time::Duration;
        let services = crate::adapter::command::read("networksetup", &["-listallnetworkservices"])
            .ok_or_else(|| "无法读取 macOS 网络服务列表".to_string())?;
        let hardware = crate::adapter::command::read("networksetup", &["-listallhardwareports"])
            .unwrap_or_default();
        let service = resolve_macos_service(&services, &hardware, adapter_name)?;
        let args = macos_arguments(&service, disable);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let output =
            crate::adapter::command::output("networksetup", &arg_refs, Duration::from_secs(10))
                .map_err(|error| format!("执行 networksetup 失败：{error}"))?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if stderr.is_empty() {
                format!("networksetup 退出码 {:?}", output.status.code())
            } else {
                format!("networksetup 失败：{stderr}")
            })
        }
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = disable;
        Err(unsupported_reason()
            .unwrap_or("当前平台不支持 IPv6 开关")
            .into())
    }
}

fn validate_adapter_name(adapter_name: &str) -> Result<(), String> {
    if adapter_name.trim().is_empty()
        || adapter_name.chars().any(char::is_control)
        || adapter_name.starts_with('-')
    {
        return Err("网卡名称无效，未修改任何 IPv6 设置".into());
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn windows_script(adapter_name: &str, disable: bool) -> String {
    let adapter = STANDARD.encode(adapter_name.as_bytes());
    if disable {
        format!(
            r#"$ErrorActionPreference = 'Stop'
$adapter = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{adapter}'))
try {{ & "$env:SystemRoot\System32\netsh.exe" interface ipv6 set interface "interface=$adapter" routerdiscovery=disabled managedaddress=disabled otherstateful=disabled | Out-Null }} catch {{}}
try {{ Disable-NetAdapterBinding -Name $adapter -ComponentID ms_tcpip6 -Confirm:$false }} catch {{ exit 10 }}
exit 0"#
        )
    } else {
        format!(
            r#"$ErrorActionPreference = 'Stop'
$adapter = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{adapter}'))
try {{ Enable-NetAdapterBinding -Name $adapter -ComponentID ms_tcpip6 -Confirm:$false }} catch {{ exit 10 }}
& "$env:SystemRoot\System32\netsh.exe" interface ipv6 set interface "interface=$adapter" routerdiscovery=enabled | Out-Null
if ($LASTEXITCODE -ne 0) {{ exit 11 }}
exit 0"#
        )
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_modify_arguments(uuid: &str, disable: bool) -> Vec<String> {
    vec![
        "connection".into(),
        "modify".into(),
        "uuid".into(),
        uuid.into(),
        "ipv6.method".into(),
        if disable { "disabled" } else { "auto" }.into(),
    ]
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_macos_service(
    services_output: &str,
    hardware_ports_output: &str,
    adapter_name: &str,
) -> Result<String, String> {
    let services: Vec<&str> = services_output
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("An asterisk") && !line.starts_with('*')
        })
        .collect();

    if let Some(matched) = services.iter().find(|s| **s == adapter_name) {
        return Ok((*matched).to_string());
    }

    // Also allow matching by BSD device name (e.g. "en0") via hardware ports.
    let mut current_port: Option<&str> = None;
    for line in hardware_ports_output.lines().map(str::trim) {
        if let Some(port) = line.strip_prefix("Hardware Port: ") {
            current_port = Some(port.trim());
        } else if let Some(device) = line.strip_prefix("Device: ") {
            if device.trim() == adapter_name
                && let Some(port) = current_port.take()
                && let Some(matched) = services.iter().find(|s| **s == port)
            {
                return Ok((*matched).to_string());
            }
            current_port = None;
        }
    }

    Err(format!(
        "未找到与网卡「{adapter_name}」匹配的 macOS 网络服务"
    ))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_arguments(service: &str, disable: bool) -> Vec<String> {
    vec![
        if disable {
            "-setv6off"
        } else {
            "-setv6automatic"
        }
        .into(),
        service.into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_scripts_base64_encode_adapter_and_block_injection() {
        let evil = "Ethernet'; exit 99; #";
        let disable_script = windows_script(evil, true);
        assert!(!disable_script.contains("exit 99"));
        assert!(disable_script.contains("FromBase64String"));
        assert!(disable_script.contains("Disable-NetAdapterBinding"));
        assert!(disable_script.contains("ms_tcpip6"));
        assert!(disable_script.contains("routerdiscovery=disabled"));
        assert!(disable_script.contains("managedaddress=disabled"));
        assert!(disable_script.contains("otherstateful=disabled"));

        let enable_script = windows_script("以太网", false);
        assert!(!enable_script.contains("以太网"));
        assert!(enable_script.contains("Enable-NetAdapterBinding"));
        assert!(enable_script.contains("routerdiscovery=enabled"));
    }

    #[test]
    fn adapter_name_validation_rejects_empty_control_and_option_prefix() {
        for bad in ["", "   ", "-adapter", "eth0\n", "eth0\r", "eth0\0"] {
            assert!(validate_adapter_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_adapter_name("以太网").is_ok());
        assert!(validate_adapter_name("Wi-Fi").is_ok());
    }

    #[test]
    fn linux_arguments_use_uuid_and_ipv6_method() {
        let uuid = "01234567-89ab-cdef-0123-456789abcdef";
        assert_eq!(
            linux_modify_arguments(uuid, true),
            vec![
                "connection",
                "modify",
                "uuid",
                uuid,
                "ipv6.method",
                "disabled"
            ]
        );
        assert_eq!(
            linux_modify_arguments(uuid, false),
            vec!["connection", "modify", "uuid", uuid, "ipv6.method", "auto"]
        );
    }

    #[test]
    fn macos_service_resolution_and_arguments() {
        let services = "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\nUSB 10/100/1000 LAN\n*Disabled Service\n";
        let hardware = "Hardware Port: Wi-Fi\nDevice: en0\nEthernet Address: aa:bb:cc:dd:ee:ff\n\nHardware Port: USB 10/100/1000 LAN\nDevice: en5\n";

        assert_eq!(
            resolve_macos_service(services, hardware, "Wi-Fi").unwrap(),
            "Wi-Fi"
        );
        assert_eq!(
            resolve_macos_service(services, hardware, "en0").unwrap(),
            "Wi-Fi"
        );
        assert_eq!(
            resolve_macos_service(services, hardware, "en5").unwrap(),
            "USB 10/100/1000 LAN"
        );
        assert!(resolve_macos_service(services, hardware, "Disabled Service").is_err());
        assert!(resolve_macos_service(services, hardware, "unknown").is_err());

        assert_eq!(macos_arguments("Wi-Fi", true), vec!["-setv6off", "Wi-Fi"]);
        assert_eq!(
            macos_arguments("Wi-Fi", false),
            vec!["-setv6automatic", "Wi-Fi"]
        );
    }
}
