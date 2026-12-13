//! macOS network-service resolution and explicitly authorized network changes.

#[cfg(target_os = "macos")]
use crate::adapter::command;

const MAX_SERVICE_LIST: usize = 16 * 1024;

// argv is data, never AppleScript source. The native authorization dialog
// encloses both IPv4 operations, and every shell word is independently quoted
// by AppleScript (including the command text, which is a fixed constant).
pub(crate) const AUTHORIZE: &str = r#"on run argv
    set cmd to "/bin/sh -c"
    repeat with argRef in argv
        set cmd to cmd & " " & quoted form of (contents of argRef)
    end repeat
    return do shell script cmd with administrator privileges without altering line endings
end run"#;

struct Service<'a> {
    name: &'a str,
    disabled: bool,
    port: Option<(&'a str, &'a str)>,
}

pub(crate) fn resolve_service<'a>(listing: &'a str, adapter: &str) -> Result<&'a str, String> {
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
            && service.port.is_some_and(|(_, device)| {
                crate::adapter::command::valid_interface_name(device) && device == adapter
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

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICES: &str = "An asterisk (*) denotes that a network service is disabled.\n(1) Campus Office\n(Hardware Port: Wi-Fi, Device: en0)\n\n(2) Ethernet\n(Hardware Port: USB 10/100/1000 LAN, Device: en5)\n\n(*) Disabled Duplicate\n(Hardware Port: Wi-Fi, Device: en0)\n";

    #[test]
    fn selects_renamed_service_by_physical_device_not_other_service_name() {
        assert_eq!(resolve_service(SERVICES, "en0"), Ok("Campus Office"));
        let other = format!("{SERVICES}(3) en0\n(Hardware Port: USB, Device: en8)\n");
        assert_eq!(resolve_service(&other, "en0"), Ok("Campus Office"));
        assert!(resolve_service(SERVICES, "en1").is_err());
        assert!(
            resolve_service("(*) Disabled\n(Hardware Port: Wi-Fi, Device: en0)\n", "en0").is_err()
        );
        assert!(
            resolve_service(
                "(1) Unmapped\n(unknown) Other\n(Hardware Port: Wi-Fi, Device: en0)\n",
                "en0"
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
            assert!(resolve_service(&listing, "en0").is_err());
        }
        for name in [
            "-help",
            " Campus Office",
            "Campus Office ",
            "Bad\tName",
            "*Disabled",
        ] {
            let listing = format!("(1) {name}\n(Hardware Port: Wi-Fi, Device: en0)\n");
            assert!(resolve_service(&listing, "en0").is_err());
        }
    }
}
