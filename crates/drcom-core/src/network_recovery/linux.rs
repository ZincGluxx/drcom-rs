//! NetworkManager persistent profiles, selected by UUID. Never consult
//! resolv.conf or the live DHCP lease when constructing an undo record.
use super::*;
#[cfg(target_os = "linux")]
use crate::static_ipv4::network_manager as nm;
use std::{collections::HashMap, str::FromStr};

#[cfg(target_os = "linux")]
pub(super) struct Platform;
#[cfg(target_os = "linux")]
fn device_identity(device: &str) -> Result<String, String> {
    if !crate::adapter::command::valid_interface_name(device)
        || device.chars().any(char::is_control)
    {
        return Err("无效的网络设备名".into());
    }
    let path = Path::new("/sys/class/net").join(device);
    if !path.join("device").exists() {
        return Err("目标物理网卡已移除".into());
    }
    fs::read_to_string(path.join("address"))
        .map(|s| s.trim().replace(':', ""))
        .map_err(|_| "无法确认网卡硬件地址".into())
}

#[cfg(target_os = "linux")]
pub(super) fn identify(adapter: &AdapterInfo) -> Result<Target, String> {
    let cli = nm::nmcli().ok_or("需要 NetworkManager")?;
    let device = adapter.stable_id.clone();
    let profile = nm::active_uuid_for_device(&cli, &device)?;
    Ok(Target {
        device,
        mac: adapter.mac,
        profile,
    })
}

#[cfg(target_os = "linux")]
fn cli(target: &Target) -> Result<PathBuf, String> {
    if !nm::valid_uuid(&target.profile)
        || !device_identity(&target.device)?.eq_ignore_ascii_case(&format!("{:012x}", target.mac))
    {
        return Err("物理网卡或 NetworkManager 配置已变化".into());
    }
    let cli = nm::nmcli().ok_or("未找到 nmcli")?;
    let current = nm::run_nmcli(
        &cli,
        &[
            "-g".into(),
            "GENERAL.CON-UUID".into(),
            "device".into(),
            "show".into(),
            target.device.clone(),
        ],
    )?;
    // Recovery is allowed for an inactive profile after a failed activation.
    if !matches!(current.trim(), "" | "--") && current.trim() != target.profile {
        return Err("该网卡已切换到另一个网络连接".into());
    }
    Ok(cli)
}

#[cfg(target_os = "linux")]
const FIELDS: &str = "ipv4.method,ipv4.addresses,ipv4.gateway,ipv4.ignore-auto-dns,ipv4.dns,ipv6.method,ipv6.addresses,ipv6.gateway,ipv6.ignore-auto-dns,ipv6.dns";
const INVALID: &str = "NetworkManager 持久配置不完整或不受支持，未继续修改";

fn list<T: FromStr>(text: &str) -> Result<Vec<T>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    text.split(',')
        .map(|v| v.trim().parse().map_err(|_| INVALID.into()))
        .collect()
}
fn addresses<T: FromStr>(text: &str) -> Result<Vec<(T, u8)>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    text.split(',')
        .map(|value| {
            let (ip, prefix) = value.trim().split_once('/').ok_or(INVALID)?;
            Ok((
                ip.parse().map_err(|_| INVALID)?,
                prefix.parse().map_err(|_| INVALID)?,
            ))
        })
        .collect()
}

fn parse(text: &str) -> Result<Snapshot, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(INVALID)?;
        if map
            .insert(name, if value == "--" { "" } else { value.trim() })
            .is_some()
        {
            return Err(INVALID.into());
        }
    }
    let field = |key: &str| map.get(key).copied().ok_or(INVALID);
    let yes = |key| match field(key)? {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => Err(INVALID),
    };
    let dhcp = match field("ipv4.method")? {
        "auto" => true,
        "manual" => false,
        _ => return Err(INVALID.into()),
    };
    let v4 = V4 {
        dhcp,
        addresses: addresses(field("ipv4.addresses")?)?,
        gateways: list::<Ipv4Addr>(field("ipv4.gateway")?)?
            .into_iter()
            .map(|ip| (ip, 1))
            .collect(),
        manual_dns: yes("ipv4.ignore-auto-dns")?,
        dns: list(field("ipv4.dns")?)?,
    };
    let mode = match field("ipv6.method")? {
        "disabled" => V6Mode::Disabled,
        "auto" => V6Mode::Automatic,
        "manual" => V6Mode::Manual,
        "link-local" => V6Mode::LinkLocal,
        "dhcp" => V6Mode::Dhcp,
        "ignore" => V6Mode::Ignore,
        _ => return Err(INVALID.into()),
    };
    let gateway = match field("ipv6.gateway")? {
        "" => None,
        value => Some(value.parse().map_err(|_| INVALID)?),
    };
    let v6 = V6 {
        mode,
        addresses: addresses(field("ipv6.addresses")?)?,
        gateway,
        manual_dns: yes("ipv6.ignore-auto-dns")?,
        dns: list(field("ipv6.dns")?)?,
    };
    let snapshot = Snapshot { v4, v6 };
    snapshot.validate()?;
    Ok(snapshot)
}

fn address_text<T: std::fmt::Display>(values: &[(T, u8)]) -> String {
    values
        .iter()
        .map(|(ip, prefix)| format!("{ip}/{prefix}"))
        .collect::<Vec<_>>()
        .join(",")
}
fn text<T: ToString>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
fn yn(active: bool) -> String {
    if active { "yes" } else { "no" }.into()
}

fn arguments(old: &Snapshot, new: &Snapshot) -> Result<Vec<String>, String> {
    let mut args = vec![];
    if old.v4 != new.v4 {
        if new.v4.gateways.len() > 1 || !new.v4.dns.iter().all(IpAddr::is_ipv4) {
            return Err(INVALID.into());
        }
        args.extend([
            "ipv4.method".into(),
            if new.v4.dhcp { "auto" } else { "manual" }.into(),
            "ipv4.addresses".into(),
            address_text(&new.v4.addresses),
            "ipv4.gateway".into(),
            new.v4
                .gateways
                .first()
                .map(|(gw, _)| gw.to_string())
                .unwrap_or_default(),
            "ipv4.ignore-auto-dns".into(),
            yn(new.v4.manual_dns),
            "ipv4.dns".into(),
            text(&new.v4.dns),
        ]);
    }
    if old.v6 != new.v6 {
        let method = match new.v6.mode {
            V6Mode::Disabled => "disabled",
            V6Mode::Automatic => "auto",
            V6Mode::Dhcp => "dhcp",
            V6Mode::LinkLocal => "link-local",
            V6Mode::Manual => "manual",
            V6Mode::Ignore => "ignore",
            V6Mode::Enabled => return Err(INVALID.into()),
        };
        args.extend([
            "ipv6.method".into(),
            method.into(),
            "ipv6.addresses".into(),
            address_text(&new.v6.addresses),
            "ipv6.gateway".into(),
            new.v6.gateway.map(|gw| gw.to_string()).unwrap_or_default(),
            "ipv6.ignore-auto-dns".into(),
            yn(new.v6.manual_dns),
            "ipv6.dns".into(),
            text(&new.v6.dns),
        ]);
    }
    Ok(args)
}

// The shell program is constant. Every identifier and setting is passed as
// an argument and never interpolated into the program. Check again after
// polkit approval and before activation, including an inactive profile.
const WRITE: &str = r#"
set -eu
export LC_ALL=C
cli=$1
device=$2
mac=$3
uuid=$4
shift 4
check() {
    test -e "/sys/class/net/$device/device" || exit 20
    IFS= read -r current < "/sys/class/net/$device/address" || exit 20
    test "$current" = "$mac" || exit 20
    active=$("$cli" -g GENERAL.CON-UUID device show "$device") || exit 20
    case "$active" in ''|'--'|"$uuid") ;; *) exit 20 ;; esac
}
check
"$cli" --wait 20 connection modify uuid "$uuid" "$@" || exit 21
check
"$cli" --wait 20 connection up uuid "$uuid" ifname "$device" || exit 22
"#;

#[cfg(target_os = "linux")]
impl Backend for Platform {
    fn read(&self, target: &Target) -> Result<Snapshot, String> {
        let executable = cli(target)?;
        let output = nm::run_nmcli(
            &executable,
            &[
                "--terse".into(),
                "--escape".into(),
                "no".into(),
                "--fields".into(),
                FIELDS.into(),
                "connection".into(),
                "show".into(),
                "uuid".into(),
                target.profile.clone(),
            ],
        )?;
        parse(&output)
    }
    fn write(&self, target: &Target, old: &Snapshot, new: &Snapshot) -> Result<(), String> {
        let args = arguments(old, new)?;
        let mac = target.mac.to_be_bytes()[2..]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(":");
        let exe = cli(target)?;
        let output = std::process::Command::new(nm::pkexec().ok_or("需要 pkexec 以确认网络变更")?)
            .args(["/bin/sh", "-c", WRITE, "drcom-nmcli"])
            .arg(exe)
            .args([&target.device, &mac, &target.profile])
            .args(args)
            .output()
            .map_err(|_| "无法请求 polkit 授权")?;
        match output.status.code() {
            Some(0) => Ok(()),
            Some(20) => Err("授权期间网卡或活动连接已变化".into()),
            Some(21) => Err("NetworkManager 配置写入失败".into()),
            Some(22) => Err("NetworkManager 配置已写入，激活失败".into()),
            _ => Err("polkit 授权已取消或未完成".into()),
        }
    }
    fn verify_active(&self, target: &Target, new: &Snapshot) -> Result<(), String> {
        if nm::active_uuid_for_device(&cli(target)?, &target.device)? != target.profile {
            return Err("活动连接未匹配预期配置".into());
        }
        verify_address(target, new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_uses_separate_argument_values_and_checks_active_profile_before_activation() {
        let before = Snapshot {
            v4: V4::automatic(),
            v6: V6::bare(V6Mode::Automatic),
        };
        let mut after = before.clone();
        let config =
            Configuration::parse("10.0.0.9", "255.255.255.0", "10.0.0.1", "1.1.1.1").unwrap();
        after.v4 = before.v4.edit(&config);
        let args = arguments(&before, &after).unwrap();
        assert_eq!(
            args,
            [
                "ipv4.method",
                "manual",
                "ipv4.addresses",
                "10.0.0.9/24",
                "ipv4.gateway",
                "10.0.0.1",
                "ipv4.ignore-auto-dns",
                "yes",
                "ipv4.dns",
                "1.1.1.1"
            ]
        );
        assert!(WRITE.contains(r#"connection modify uuid "$uuid" "$@""#));
        assert!(WRITE.contains(r#"connection up uuid "$uuid" ifname "$device""#));
        assert_eq!(WRITE.lines().filter(|line| *line == "check").count(), 2);
    }
    #[test]
    fn remembers_ipv6_prefix_dns_and_gateway() {
        let profile = "ipv4.method:auto\nipv4.addresses:\nipv4.gateway:\nipv4.ignore-auto-dns:no\nipv4.dns:\nipv6.method:manual\nipv6.addresses:2001:db8::4/64,2001:db8::5/64\nipv6.gateway:2001:db8::1\nipv6.ignore-auto-dns:yes\nipv6.dns:2001:db8::2";
        let before = parse(profile).unwrap();
        assert!(before.v4.dhcp);
        assert_eq!(before.v6.addresses.len(), 2);
        let mut disabled = before.clone();
        disabled.v6 = V6::bare(V6Mode::Disabled);
        let restore = arguments(&disabled, &before).unwrap();
        assert!(
            restore
                .iter()
                .any(|arg| arg == "2001:db8::4/64,2001:db8::5/64")
        );
        assert!(restore.iter().any(|arg| arg == "2001:db8::1"));
        assert!(parse(&profile.replace("ipv6.dns:", "unknown:")).is_err());
    }
}
