//! networksetup reports the current DHCP lease alongside the configuration.
//! Keep only manual addresses, and only the explicitly configured DNS list.
use super::*;
#[cfg(target_os = "macos")]
use crate::{adapter::command, static_ipv4::macos};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "macos")]
pub(super) struct Platform;
const INVALID: &str = "无法完整读取 macOS 网络配置，未继续修改";
#[cfg(target_os = "macos")]
fn read(program: &str, args: &[&str]) -> Result<String, String> {
    let output = command::output(program, args, Duration::from_secs(5)).map_err(|_| INVALID)?;
    if !output.status.success() {
        return Err(INVALID.into());
    }
    String::from_utf8(output.stdout).map_err(|_| INVALID.into())
}
#[cfg(target_os = "macos")]
fn listing() -> Result<String, String> {
    read("networksetup", &["-listnetworkserviceorder"])
}
#[cfg(target_os = "macos")]
pub(super) fn identify(adapter: &AdapterInfo) -> Result<Target, String> {
    let listing = listing()?;
    let profile = macos::resolve_service(&listing, &adapter.stable_id)?;
    Ok(Target {
        device: adapter.stable_id.clone(),
        profile: profile.into(),
        mac: adapter.mac,
    })
}

#[cfg(target_os = "macos")]
fn validate(target: &Target) -> Result<(String, String), String> {
    let current = listing()?;
    let profile = macos::resolve_service(&current, &target.device)?;
    if profile != target.profile || !command::valid_interface_name(&target.device) {
        return Err("macOS 网络服务已变化".into());
    }
    let mac = target.mac.to_be_bytes()[2..]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":");
    if !read("ifconfig", &[&target.device])?.lines().any(|line| {
        line.trim()
            .strip_prefix("ether ")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case(&mac))
    }) {
        return Err("macOS 物理网卡已变化".into());
    }
    Ok((current, mac))
}

fn parse(info: &str, dns: &str) -> Result<Snapshot, String> {
    let value = |field: &str| {
        info.lines()
            .find_map(|line| line.strip_prefix(field))
            .map(str::trim)
            .ok_or(INVALID)
    };
    let mut v4 = V4::automatic();
    match info.lines().next().map(str::trim) {
        Some("DHCP Configuration") => {
            if !matches!(value("Client ID:"), Ok("" | "none") | Err(_)) {
                return Err("不支持覆盖自定义 DHCP 客户端标识".into());
            }
        }
        Some("Manual Configuration") => {
            v4.dhcp = false;
            let ip: Ipv4Addr = value("IP address:")?.parse().map_err(|_| INVALID)?;
            let mask: u32 = u32::from(
                value("Subnet mask:")?
                    .parse::<Ipv4Addr>()
                    .map_err(|_| INVALID)?,
            );
            let prefix = mask.leading_ones();
            if prefix == 0 || mask != u32::MAX << (32 - prefix) {
                return Err(INVALID.into());
            }
            v4.addresses.push((ip, prefix as u8));
            v4.gateways
                .push((value("Router:")?.parse().map_err(|_| INVALID)?, 1));
        }
        _ => return Err(INVALID.into()),
    }
    if !dns
        .trim()
        .starts_with("There aren't any DNS Servers set on ")
    {
        v4.dns = dns
            .lines()
            .map(|v| v.trim().parse().map_err(|_| INVALID))
            .collect::<Result<_, _>>()?;
        if v4.dns.is_empty() {
            return Err(INVALID.into());
        }
        v4.manual_dns = true;
    }
    let v6 = match value("IPv6:")? {
        "Off" => V6::bare(V6Mode::Disabled),
        "Automatic" => V6::bare(V6Mode::Automatic),
        "Link-local only" | "Link-local" => V6::bare(V6Mode::LinkLocal),
        "Manual" => {
            let mut v6 = V6::bare(V6Mode::Manual);
            let ip = value("IPv6 IP address:")?.parse().map_err(|_| INVALID)?;
            let prefix = value("IPv6 Prefix Length:")
                .or_else(|_| value("IPv6 Prefix length:"))?
                .parse()
                .map_err(|_| INVALID)?;
            v6.addresses.push((ip, prefix));
            v6.gateway = Some(value("IPv6 Router:")?.parse().map_err(|_| INVALID)?);
            v6
        }
        _ => return Err(INVALID.into()),
    };
    let state = Snapshot { v4, v6 };
    state.validate()?;
    Ok(state)
}

// AppleScript quotes each argv entry. The privileged script checks hardware
// and service mappings again before each write, including the DNS step.
const APPLY: &str = r#"
set -eu
export LC_ALL=C
listing=$1
device=$2
mac=$3
service=$4
shift 4
while [ "$#" -gt 0 ]; do
    test "$(/usr/sbin/networksetup -listnetworkserviceorder)" = "$listing" || exit 20
    test "$(/sbin/ifconfig "$device" | /usr/bin/awk '$1=="ether" {print $2}')" = "$mac" || exit 20
    op=$1
    shift
    case "$op" in
        -setdhcp|-setv6off|-setv6automatic|-setv6linklocal)
            details=$(/usr/sbin/networksetup "$op" "$service" 2>&1) ;;
        -setmanual|-setv6manual)
            details=$(/usr/sbin/networksetup "$op" "$service" "$1" "$2" "$3" 2>&1)
            shift 3 ;;
        -setdnsservers)
            details=$(/usr/sbin/networksetup "$op" "$service" "$@" 2>&1)
            shift "$#" ;;
        *) exit 21 ;;
    esac
    test -z "$details" || exit 22
done
"#;
fn arguments(old: &Snapshot, new: &Snapshot) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    if (old.v4.dhcp, &old.v4.addresses, &old.v4.gateways)
        != (new.v4.dhcp, &new.v4.addresses, &new.v4.gateways)
    {
        if new.v4.dhcp {
            args.push("-setdhcp".into());
        } else if let ([(ip, prefix)], [(gateway, _)]) =
            (new.v4.addresses.as_slice(), new.v4.gateways.as_slice())
        {
            args.extend([
                "-setmanual".into(),
                ip.to_string(),
                Ipv4Addr::from(u32::MAX << (32 - prefix)).to_string(),
                gateway.to_string(),
            ]);
        } else {
            return Err(INVALID.into());
        }
    }
    if old.v6 != new.v6 {
        match new.v6.mode {
            V6Mode::Disabled => args.push("-setv6off".into()),
            V6Mode::Automatic => args.push("-setv6automatic".into()),
            V6Mode::LinkLocal => args.push("-setv6linklocal".into()),
            V6Mode::Manual => {
                let [(ip, prefix)] = new.v6.addresses.as_slice() else {
                    return Err(INVALID.into());
                };
                args.extend([
                    "-setv6manual".into(),
                    ip.to_string(),
                    prefix.to_string(),
                    new.v6.gateway.ok_or(INVALID)?.to_string(),
                ]);
            }
            _ => return Err(INVALID.into()),
        }
    }
    if old.v4.dns != new.v4.dns {
        args.push("-setdnsservers".into());
        if new.v4.dns.is_empty() {
            args.push("Empty".into());
        } else {
            args.extend(new.v4.dns.iter().map(ToString::to_string));
        }
    }
    Ok(args)
}
#[cfg(target_os = "macos")]
impl Backend for Platform {
    fn read(&self, target: &Target) -> Result<Snapshot, String> {
        validate(target)?;
        parse(
            &read("networksetup", &["-getinfo", &target.profile])?,
            &read("networksetup", &["-getdnsservers", &target.profile])?,
        )
    }
    fn write(&self, target: &Target, old: &Snapshot, new: &Snapshot) -> Result<(), String> {
        let (listing, mac) = validate(target)?;
        let extra = arguments(old, new)?;
        let mut argv = vec![
            "-e",
            macos::AUTHORIZE,
            "--",
            APPLY,
            "drcom-network",
            listing.trim_end_matches('\n'),
            &target.device,
            &mac,
            &target.profile,
        ];
        argv.extend(extra.iter().map(String::as_str));
        let output = command::output("osascript", &argv, Duration::from_secs(180))
            .map_err(|_| "无法确认 macOS 授权及网络写入结果")?;
        if output.status.success() {
            Ok(())
        } else {
            Err("管理员已取消授权、网卡状态变化或 networksetup 执行失败".into())
        }
    }
    fn verify_active(&self, target: &Target, new: &Snapshot) -> Result<(), String> {
        verify_address(target, new)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authorization_quotes_each_argument_and_rechecks_the_service_before_writes() {
        let auth = crate::static_ipv4::macos::AUTHORIZE;
        assert!(auth.contains("quoted form of") && auth.contains("with administrator privileges"));
        assert!(APPLY.contains("-listnetworkserviceorder"));
        assert!(APPLY.contains("/sbin/ifconfig"));
        assert!(APPLY.contains("test -z \"$details\""));
    }
    #[test]
    fn dns_is_last_and_only_changed_when_requested() {
        let before = Snapshot {
            v4: V4::automatic(),
            v6: V6::bare(V6Mode::Automatic),
        };
        let mut after = before.clone();
        let config = Configuration::parse_edit(
            "10.0.0.9",
            "255.255.255.0",
            "10.0.0.1",
            "1.1.1.1",
            "1.1.1.1",
        )
        .unwrap();
        after.v4 = before.v4.edit(&config);
        assert_eq!(
            arguments(&before, &after).unwrap(),
            ["-setmanual", "10.0.0.9", "255.255.255.0", "10.0.0.1"]
        );
        after.v4.dns = vec!["192.0.2.1".parse().unwrap(), "2001:db8::1".parse().unwrap()];
        after.v4.manual_dns = true;
        assert_eq!(
            &arguments(&before, &after).unwrap()[4..],
            ["-setdnsservers", "192.0.2.1", "2001:db8::1"]
        );
        assert_eq!(
            arguments(&after, &before).unwrap(),
            ["-setdhcp", "-setdnsservers", "Empty"]
        );
    }
    #[test]
    fn ignores_leases_and_preserves_manual_v6() {
        let info = "DHCP Configuration\nIP address: 10.0.0.9\nRouter: 10.0.0.1\nIPv6: Manual\nIPv6 IP address: 2001:db8::4\nIPv6 Prefix Length: 64\nIPv6 Router: 2001:db8::1";
        let first = parse(info, "There aren't any DNS Servers set on Wi-Fi.").unwrap();
        assert_eq!(first.v4, V4::automatic());
        let mut second = first.clone();
        second.v6 = V6::bare(V6Mode::Disabled);
        assert_eq!(
            arguments(&second, &first).unwrap(),
            ["-setv6manual", "2001:db8::4", "64", "2001:db8::1"]
        );
        assert!(parse(info, "malformed response").is_err());
        assert!(parse(&info.replace("IPv6 Prefix Length:", ""), "8.8.8.8").is_err());
    }
}
