//! macOS network-service resolution and explicitly authorized network changes.
use super::Configuration;
#[cfg(target_os = "macos")]
use crate::adapter::command;

const SERVICE_LIST: &str = "-listnetworkserviceorder";
const MAX_SERVICE_LIST: usize = 16 * 1024;

// argv is data, never AppleScript source. The native authorization dialog
// encloses both IPv4 operations, and every shell word is independently quoted
// by AppleScript (including the command text, which is a fixed constant).
const AUTHORIZE: &str = r#"on run argv
    set cmd to "/bin/sh -c"
    repeat with argRef in argv
        set cmd to cmd & " " & quoted form of (contents of argRef)
    end repeat
    return do shell script cmd with administrator privileges without altering line endings
end run"#;

// Do not let an administrator prompt leave us acting on a stale name-to-device
// mapping. Recheck the original listing in the authorized process immediately
// before each write. No interpolated shell code; no PATH resolution or eval.
const CHANGE: &str = r#"
LC_ALL=C LANG=C
export LC_ALL LANG
expected=$1
service=$2
current_listing() {
    current=$(/usr/sbin/networksetup -listnetworkserviceorder 2>&1) && [ "$current" = "$expected" ]
}
change() {
    # networksetup can print an error even when it exits with status zero.
    details=$(/usr/sbin/networksetup "$@" 2>&1) && [ -z "$details" ]
}
result() {
    printf '%s\n%s' "$1" "$2"
    exit 0
}
current_listing || result changed ''
case "$3" in
    ipv4)
        change -setmanual "$service" "$4" "$5" "$6" || result address "$details"
        if [ "$#" -eq 7 ]; then
            current_listing || result partial_changed ''
            change -setdnsservers "$service" "$7" || result dns "$details"
        fi
        ;;
    ipv6_off)
        change -setv6off "$service" || result ipv6 "$details"
        ;;
    ipv6_auto)
        change -setv6automatic "$service" || result ipv6 "$details"
        ;;
    *) result invalid '' ;;
esac
result ok ''
"#;

pub(crate) enum AdapterSelector<'a> {
    // Service is not the same as its hardware-port label. Prefer the actual
    // BSD interface obtained when the editor captured the physical adapter.
    BsdDevice(&'a str),
    HardwarePortOrBsdDevice(&'a str),
}

struct Service<'a> {
    name: &'a str,
    disabled: bool,
    port: Option<(&'a str, &'a str)>,
}

fn resolve_service<'a>(listing: &'a str, selector: AdapterSelector<'_>) -> Result<&'a str, String> {
    let (adapter, allow_port_label) = match selector {
        AdapterSelector::BsdDevice(name) => (name, false),
        AdapterSelector::HardwarePortOrBsdDevice(name) => (name, true),
    };
    if listing.len() > MAX_SERVICE_LIST || listing.contains('\0') || !valid_name(adapter) {
        return Err("macOS 网卡名称或网络服务列表无效，未修改网络设置".into());
    }

    let mut services = Vec::new();
    let mut lines = listing.lines().map(str::trim_start).peekable();
    while let Some(line) = lines.next() {
        if let Some((number, name)) = line.strip_prefix('(').and_then(|s| s.split_once(") "))
            && (number == "*" || (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())))
        {
            // A device mapping must belong to this exact record; do not
            // associate a later, unrecognized service's mapping with it.
            let port = lines
                .next_if(|line| line.starts_with("(Hardware Port: "))
                .and_then(|line| line.strip_prefix("(Hardware Port: "))
                .and_then(|line| line.strip_suffix(')'))
                .and_then(|line| line.rsplit_once(", Device: "));
            services.push(Service {
                name: name.strip_prefix('*').unwrap_or(name),
                disabled: number == "*" || name.starts_with('*'),
                port,
            });
        } else if line.starts_with("(Hardware Port: ") {
            return Err("macOS 网络服务列表格式无效，未修改网络设置".into());
        }
    }

    let mut matches = services.iter().filter(|service| {
        !service.disabled
            && service.port.is_some_and(|(name, device)| {
                crate::adapter::command::valid_interface_name(device)
                    && (device == adapter || (allow_port_label && name == adapter))
            })
    });
    let matched = matches
        .next()
        .ok_or_else(|| format!("未找到与网卡「{adapter}」匹配的已启用 macOS 网络服务"))?;
    if matches.next().is_some() || services.iter().filter(|s| s.name == matched.name).count() != 1 {
        return Err(format!(
            "网卡「{adapter}」对应的 macOS 网络服务不唯一；请在系统网络设置中配置，未修改网络设置"
        ));
    }
    if !valid_name(matched.name) {
        return Err("macOS 网络服务名称无效，未修改网络设置".into());
    }
    Ok(matched.name)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name == name.trim()
        && !name.starts_with(['-', '*'])
        && !name.chars().any(char::is_control)
}

pub(crate) enum Operation<'a> {
    Ipv4(&'a Configuration),
    Ipv6 { disable: bool },
}

fn authorization_arguments(listing: &str, service: &str, operation: Operation<'_>) -> Vec<String> {
    let mut args: Vec<String> = [
        "-e",
        AUTHORIZE,
        "--",
        CHANGE,
        "drcom-networksetup",
        listing.trim_end_matches('\n'),
        service,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    match operation {
        Operation::Ipv4(config) => {
            args.extend([
                "ipv4".into(),
                config.address.to_string(),
                config.mask.to_string(),
                config.gateway.to_string(),
            ]);
            if let Some(dns) = config.dns {
                args.push(dns.to_string());
            }
        }
        Operation::Ipv6 { disable } => {
            args.push(if disable { "ipv6_off" } else { "ipv6_auto" }.into())
        }
    }
    args
}

fn authorized_result(
    success: bool,
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<(), String> {
    if !success {
        let details = String::from_utf8_lossy(stderr);
        if details.trim_end().ends_with("(-128)") {
            return Err("已取消 macOS 管理员授权，未修改网络设置".into());
        }
        return Err(format!(
            "macOS 授权或网络配置未完成（退出码 {code:?}），无法确认是否修改；请检查系统网络设置：{}",
            details.trim()
        ));
    }
    let output = String::from_utf8_lossy(stdout);
    let (stage, details) = output
        .trim_end()
        .split_once('\n')
        .unwrap_or((output.trim_end(), ""));
    let message = match stage.trim_end_matches('\r') {
        "ok" if details.is_empty() => return Ok(()),
        "changed" => "macOS 网络服务在授权期间发生变化，未修改网络设置；请重新打开后再试",
        "address" => "设置 IPv4 地址未完成，未继续修改 DNS；请检查系统网络设置",
        "partial_changed" => {
            "IPv4 地址已应用，但网络服务发生变化，未继续修改 DNS；请检查系统网络设置"
        }
        "dns" => "IPv4 地址已应用，但 DNS 设置未完成；请检查系统网络设置",
        "ipv6" => "macOS IPv6 配置未完成，请检查网络服务或管理员权限",
        _ => "无法确认 macOS 网络配置是否完成；请检查系统网络设置",
    };
    if details.trim().is_empty() {
        Err(message.into())
    } else {
        Err(format!("{message}：{}", details.trim()))
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn unavailable_reason() -> Option<&'static str> {
    if !std::path::Path::new("/usr/sbin/networksetup").is_file() {
        Some("未找到系统 networksetup；请在系统网络设置中配置")
    } else if command::system_program("osascript").is_err() {
        Some("无法使用 macOS 系统授权；请在系统网络设置中配置")
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn apply(selector: AdapterSelector<'_>, operation: Operation<'_>) -> Result<(), String> {
    use std::time::Duration;
    if let Some(reason) = unavailable_reason() {
        return Err(reason.into());
    }
    let listing = command::output("networksetup", &[SERVICE_LIST], Duration::from_secs(3))
        .map_err(|error| format!("无法读取 macOS 网络服务列表：{error}"))?;
    if !listing.status.success() {
        return Err(format!(
            "无法读取 macOS 网络服务列表：{}",
            String::from_utf8_lossy(&listing.stderr).trim()
        ));
    }
    let listing = std::str::from_utf8(&listing.stdout)
        .map_err(|_| "macOS 网络服务列表不是有效 UTF-8，未修改网络设置")?;
    let service = resolve_service(listing, selector)?;
    let args = authorization_arguments(listing, service, operation);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // Allow time for native authorization; on an I/O error or timeout the
    // commands could already have run. Never report a rollback we cannot prove.
    let output =
        command::output("osascript", &args, Duration::from_secs(180)).map_err(|error| {
            format!("无法确认 macOS 授权或网络配置是否完成，请检查系统网络设置：{error}")
        })?;
    authorized_result(
        output.status.success(),
        output.status.code(),
        &output.stdout,
        &output.stderr,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICES: &str = "An asterisk (*) denotes that a network service is disabled.\n(1) Campus Office\n(Hardware Port: Wi-Fi, Device: en0)\n\n(2) Ethernet\n(Hardware Port: USB 10/100/1000 LAN, Device: en5)\n\n(*) Disabled Duplicate\n(Hardware Port: Wi-Fi, Device: en0)\n";

    #[test]
    fn selects_renamed_service_by_physical_device_not_other_service_name() {
        assert_eq!(
            resolve_service(SERVICES, AdapterSelector::BsdDevice("en0")),
            Ok("Campus Office")
        );
        assert_eq!(
            resolve_service(SERVICES, AdapterSelector::HardwarePortOrBsdDevice("Wi-Fi")),
            Ok("Campus Office")
        );
        let other = format!("{SERVICES}(3) en0\n(Hardware Port: USB, Device: en8)\n");
        assert_eq!(
            resolve_service(&other, AdapterSelector::BsdDevice("en0")),
            Ok("Campus Office")
        );
        assert!(resolve_service(SERVICES, AdapterSelector::BsdDevice("en1")).is_err());
        assert!(
            resolve_service(
                "(*) Disabled\n(Hardware Port: Wi-Fi, Device: en0)\n",
                AdapterSelector::BsdDevice("en0")
            )
            .is_err()
        );
        assert!(
            resolve_service(
                "(1) Unmapped\n(unknown) Other\n(Hardware Port: Wi-Fi, Device: en0)\n",
                AdapterSelector::BsdDevice("en0")
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_ambiguous_mappings_and_unsafe_service_names() {
        for additional in [
            "(3) Second enabled service\n(Hardware Port: Wi-Fi, Device: en0)\n",
            "(3) Campus Office\n(Hardware Port: Other, Device: en2)\n",
            "(*) Campus Office\n(Hardware Port: Other, Device: en2)\n",
        ] {
            let listing = format!("{SERVICES}{additional}");
            assert!(resolve_service(&listing, AdapterSelector::BsdDevice("en0")).is_err());
        }
        for name in [
            "-help",
            " Campus Office",
            "Campus Office ",
            "Bad\tName",
            "*Disabled",
        ] {
            let listing = format!("(1) {name}\n(Hardware Port: Wi-Fi, Device: en0)\n");
            assert!(resolve_service(&listing, AdapterSelector::BsdDevice("en0")).is_err());
        }
    }

    #[test]
    fn authorization_uses_static_code_and_passes_user_values_as_data() {
        let service = "O'Brien; $(echo ignored) 校园网";
        let config =
            Configuration::parse("10.0.0.8", "255.255.255.0", "10.0.0.1", "1.1.1.1").unwrap();
        let args = authorization_arguments(SERVICES, service, Operation::Ipv4(&config));
        assert_eq!(
            &args[..7],
            [
                "-e",
                AUTHORIZE,
                "--",
                CHANGE,
                "drcom-networksetup",
                SERVICES.trim_end_matches('\n'),
                service
            ]
        );
        assert_eq!(
            &args[7..],
            ["ipv4", "10.0.0.8", "255.255.255.0", "10.0.0.1", "1.1.1.1"]
        );
        assert!(
            args[1].contains("quoted form of") && args[1].contains("with administrator privileges")
        );
        assert!(!args[1].contains(service) && !args[3].contains(service));
        assert!(args[3].contains(SERVICE_LIST));
        assert_eq!(
            authorization_arguments(SERVICES, service, Operation::Ipv6 { disable: true })[7],
            "ipv6_off"
        );
        assert_eq!(
            authorization_arguments(SERVICES, service, Operation::Ipv6 { disable: false })[7],
            "ipv6_auto"
        );
    }

    #[test]
    fn unchanged_dns_omits_the_seventh_shell_argument() {
        let config = Configuration::parse_edit(
            "10.0.0.8",
            "255.255.255.0",
            "10.0.0.1",
            "1.1.1.1",
            "1.1.1.1",
        )
        .unwrap();
        let args = authorization_arguments(SERVICES, "Wi-Fi", Operation::Ipv4(&config));
        assert_eq!(
            &args[7..],
            ["ipv4", "10.0.0.8", "255.255.255.0", "10.0.0.1"]
        );
    }

    #[test]
    fn differentiates_authorization_cancellation_stale_mapping_and_partial_writes() {
        assert!(authorized_result(true, Some(0), b"ok\n", b"").is_ok());
        assert!(
            authorized_result(
                false,
                Some(1),
                b"",
                b"execution error: User canceled. (-128)\n"
            )
            .unwrap_err()
            .contains("取消")
        );
        assert!(
            authorized_result(true, Some(0), b"changed\n", b"")
                .unwrap_err()
                .contains("未修改")
        );
        let partial = authorized_result(true, Some(0), b"dns\ndetails", b"").unwrap_err();
        assert!(
            partial.contains("IPv4 地址已应用")
                && partial.contains("DNS")
                && partial.contains("details")
        );
        assert!(
            authorized_result(true, Some(0), b"partial_changed\n", b"")
                .unwrap_err()
                .contains("未继续修改 DNS")
        );
        assert!(
            authorized_result(false, None, b"", b"")
                .unwrap_err()
                .contains("无法确认")
        );
    }
}
