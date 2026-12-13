//! Windows network settings. netsh is always addressed by the *current*
//! interface index resolved from GUID + physical MAC inside the UAC process.
use super::*;
#[cfg(windows)]
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
pub(super) struct Platform;
#[cfg(windows)]
pub(super) fn identify(adapter: &AdapterInfo) -> Result<Target, String> {
    Ok(Target {
        device: adapter.stable_id.clone(),
        profile: adapter.stable_id.clone(),
        mac: adapter.mac,
    })
}

fn identity(target: &Target) -> Result<String, String> {
    let guid = &target.device;
    if target.profile != *guid
        || guid.len() != 38
        || !guid.starts_with('{')
        || !guid.ends_with('}')
        || !guid[1..37].bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("Windows 网卡 GUID 无效".into());
    }
    Ok(format!(
        r#"
$ErrorActionPreference='Stop'
$guid='{guid}'
function Get-DrcomAdapter {{
    $matchesList=@(Get-NetAdapter -Physical | Where-Object {{ ([guid]$_.InterfaceGuid) -eq ([guid]$guid) -and ($_.MacAddress -replace '[:-]','') -eq '{:012X}' }})
    if ($matchesList.Count -ne 1) {{ throw 'Adapter changed' }}
    return $matchesList[0]
}}
$nic=Get-DrcomAdapter
$index=$nic.ifIndex
$name=[WildcardPattern]::Escape($nic.Name)
"#,
        target.mac
    ))
}

#[cfg(windows)]
const READ: &str = r#"
$registry=Get-ItemProperty -LiteralPath ("HKLM:\SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\"+$guid)
if($registry.EnableDHCP -notin @(0,1)){throw 'Unknown address mode'}
$dhcp=[bool]$registry.EnableDHCP
$addresses=@()
$gateways=@()
if(!$dhcp){
    $ips=@($registry.IPAddress)
    $masks=@($registry.SubnetMask)
    if(!$ips.Count -or ($ips.Count -ne $masks.Count)){throw 'Incomplete addresses'}
    for($i=0;$i -lt $ips.Count;$i++){
        $bits=([IPAddress]::Parse($masks[$i]).GetAddressBytes() | ForEach-Object {[Convert]::ToString($_,2).PadLeft(8,'0')}) -join ''
        if($bits -notmatch '^1+0*$'){throw 'Invalid mask'}
        $addresses+=,@($ips[$i],$bits.TrimEnd('0').Length)
    }
    $i=0
    foreach($gw in $registry.DefaultGateway){
        if($gw){
            $metric=1
            if($registry.DefaultGatewayMetric -and $registry.DefaultGatewayMetric[$i]){$metric=[uint32]$registry.DefaultGatewayMetric[$i]}
            $gateways+=,@($gw,$metric)
        }
        $i++
    }
}
$dns=@($registry.NameServer -split '[,\s]+' | Where-Object {$_})
$binding=@(Get-NetAdapterBinding -Name $name -ComponentID ms_tcpip6)
if($binding.Count -ne 1){throw 'IPv6 status unavailable'}
$mode=if($binding[0].Enabled){'Enabled'}else{'Disabled'}
@{v4=@{dhcp=$dhcp;addresses=$addresses;gateways=$gateways;manual_dns=($dns.Count -gt 0);dns=$dns};v6=@{mode=$mode;addresses=@();gateway=$null;dns=@();manual_dns=$false}} | ConvertTo-Json -Depth 6 -Compress
"#;

fn command(target: &Target, old: &Snapshot, new: &Snapshot) -> Result<String, String> {
    use std::fmt::Write;
    let mut script = identity(target)?;
    script.push_str(
        r#"
function Set-DrcomIpv4 {
    if((Get-DrcomAdapter).ifIndex -ne $index){throw 'Interface changed'}
    & "$env:SystemRoot\System32\netsh.exe" interface ipv4 @args | Out-Null
    if($LASTEXITCODE -ne 0){throw 'Network write failed'}
}
"#,
    );
    if old.v4 != new.v4 {
        let next = &new.v4;
        if next.dhcp {
            script.push_str("Set-DrcomIpv4 set address name=$index source=dhcp\n");
        } else {
            for (i, (ip, prefix)) in next.addresses.iter().enumerate() {
                let mask = Ipv4Addr::from(u32::MAX << (32 - prefix));
                if i == 0 {
                    let gateway = next
                        .gateways
                        .first()
                        .map(|(gw, m)| format!("gateway={gw} gwmetric={m}"))
                        .unwrap_or_else(|| "gateway=none".into());
                    writeln!(script,"Set-DrcomIpv4 set address name=$index source=static address={ip} mask={mask} {gateway}").unwrap();
                } else {
                    writeln!(
                        script,
                        "Set-DrcomIpv4 add address name=$index address={ip} mask={mask}"
                    )
                    .unwrap();
                }
            }
            for (gw, metric) in next.gateways.iter().skip(1) {
                writeln!(
                    script,
                    "Set-DrcomIpv4 add address name=$index gateway={gw} gwmetric={metric}"
                )
                .unwrap();
            }
        }
        if old.v4.manual_dns != next.manual_dns || old.v4.dns != next.dns {
            if next.manual_dns {
                if next.dns.is_empty() || !next.dns.iter().all(IpAddr::is_ipv4) {
                    return Err("不能完整还原 IPv4 DNS 列表".into());
                }
                for (i, ip) in next.dns.iter().enumerate() {
                    if i == 0 {
                        writeln!(script,"Set-DrcomIpv4 set dnsservers name=$index source=static address={ip} validate=no").unwrap();
                    } else {
                        writeln!(script,"Set-DrcomIpv4 add dnsservers name=$index address={ip} index={} validate=no",i+1).unwrap();
                    }
                }
            } else {
                script.push_str("Set-DrcomIpv4 set dnsservers name=$index source=dhcp\n");
            }
        }
    }
    if old.v6 != new.v6 {
        // Leave router discovery and manual addresses untouched. Only the
        // binding is changed, so a re-enable preserves all other settings.
        let action = match new.v6.mode {
            V6Mode::Enabled => "Enable",
            V6Mode::Disabled => "Disable",
            _ => return Err("无效的 IPv6 绑定配置".into()),
        };
        writeln!(
            script,
            r#"$name=[WildcardPattern]::Escape((Get-DrcomAdapter).Name)
{action}-NetAdapterBinding -Name $name -ComponentID ms_tcpip6 -Confirm:$false"#
        )
        .unwrap();
    }
    script.push_str("exit 0");
    Ok(script)
}
#[cfg(windows)]
impl Backend for Platform {
    fn read(&self, target: &Target) -> Result<Snapshot, String> {
        let script = identity(target)? + READ;
        let encoded = STANDARD.encode(
            script
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        let exe = PathBuf::from(std::env::var_os("SystemRoot").ok_or("无法定位 Windows")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let output = std::process::Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .creation_flags(0x08000000)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("无法核对 Windows 物理网卡或读取配置，未继续修改".into());
        }
        let state: Snapshot = serde_json::from_slice(&output.stdout)
            .map_err(|_| "Windows 持久网络设置不完整，未继续修改")?;
        if !state.v4.dns.iter().all(IpAddr::is_ipv4) {
            return Err("无法完整恢复混合 DNS 配置".into());
        }
        Ok(state)
    }
    fn write(&self, target: &Target, old: &Snapshot, new: &Snapshot) -> Result<(), String> {
        let script = command(target, old, new)?;
        match crate::system::run_elevated_powershell(&script)? {
            Some(0) => Ok(()),
            Some(12) => Err("已取消管理员授权".into()),
            _ => Err("Windows 网卡身份已变化或配置操作失败".into()),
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
    fn ipv6_changes_only_the_adapter_binding() {
        let guid = "{01234567-89ab-cdef-0123-456789abcdef}";
        let target = Target {
            device: guid.into(),
            profile: guid.into(),
            mac: 0x102030405060,
        };
        let before = Snapshot {
            v4: V4::automatic(),
            v6: V6::bare(V6Mode::Enabled),
        };
        let mut after = before.clone();
        after.v6 = V6::bare(V6Mode::Disabled);
        let disable = command(&target, &before, &after).unwrap();
        assert!(disable.contains("Disable-NetAdapterBinding") && disable.contains("ms_tcpip6"));
        assert!(!disable.contains("routerdiscovery") && !disable.contains("managedaddress"));
        let enable = command(&target, &after, &before).unwrap();
        assert!(enable.contains("Enable-NetAdapterBinding") && !enable.contains("routerdiscovery"));
    }
    #[test]
    fn guards_identity_and_restores_all_static_addresses_and_resolvers() {
        let mut target = Target {
            device: "{01234567-89ab-cdef-0123-456789abcdef}".into(),
            profile: "{01234567-89ab-cdef-0123-456789abcdef}".into(),
            mac: 0x102030405060,
        };
        let old = Snapshot {
            v4: V4::automatic(),
            v6: V6::bare(V6Mode::Enabled),
        };
        let mut new = old.clone();
        new.v4 = V4 {
            dhcp: false,
            addresses: vec![
                (Ipv4Addr::new(10, 2, 3, 4), 24),
                (Ipv4Addr::new(10, 2, 3, 5), 24),
            ],
            gateways: vec![(Ipv4Addr::new(10, 2, 3, 1), 3)],
            manual_dns: true,
            dns: vec!["1.1.1.1".parse().unwrap(), "8.8.8.8".parse().unwrap()],
        };
        let cmd = command(&target, &old, &new).unwrap();
        assert!(cmd.contains("Get-DrcomAdapter") && cmd.contains("102030405060"));
        assert!(cmd.contains("add address name=$index address=10.2.3.5"));
        assert!(cmd.contains("add dnsservers name=$index address=8.8.8.8 index=2"));
        assert!(
            command(&target, &new, &old)
                .unwrap()
                .contains("source=dhcp")
        );
        target.device = "';exit 0".into();
        target.profile.clone_from(&target.device);
        assert!(command(&target, &old, &new).is_err());
    }
}
