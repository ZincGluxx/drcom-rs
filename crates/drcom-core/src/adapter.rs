//! Physical adapter selection for the authentication socket.
//!
//! The login frame carries the adapter's IPv4 address and MAC, and the socket
//! binds both that address and the outbound interface. Hyper-V, VMware, WSL,
//! VPN, TAP and loopback adapters all
//! appear in the Windows adapter list, so they are filtered out by description
//! and by requiring an operational status, a usable IPv4 address and a real MAC.
//!
//! The last successfully authenticated adapter GUID is tried first. Remaining
//! candidates follow the OS route, gateway and media scores. Ranking only sets
//! the probe order: the session validates a challenge on each candidate before
//! sending credentials. Every preferred IPv4 address is a separate candidate.
//!
//! The preferred-route lookup itself lives in [`crate::route`], because that is
//! also where the original installs its `/32` route for the same server.

use std::net::{IpAddr, Ipv4Addr};

use crate::route;

/// MAC used when no adapter can be queried, matching the C# client's default.
pub const DEFAULT_MAC: u64 = 0x8888_8888_8888;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    /// Windows GUID or Unix OS interface name (Linux predictable / macOS BSD).
    /// Independent of DHCP, transient indices and randomized Wi-Fi MACs; an
    /// interface rename/replacement intentionally invalidates remembered state.
    pub stable_id: String,
    pub friendly_name: String,
    pub description: String,
    pub ipv4: Ipv4Addr,
    pub mac: u64,
    pub is_wireless: bool,
    pub has_gateway: bool,
    /// IPv4 interface index, comparable with [`route::best_interface_index`].
    pub interface_index: u32,
    pub details: NetworkDetails,
}

impl AdapterInfo {
    /// Stable identity comparison used by network backups and reconnects.
    /// Address changes are expected during DHCP, while a stable id, physical
    /// MAC and interface index changing means the captured adapter is gone.
    pub fn same_physical_adapter(&self, other: &Self) -> bool {
        let stable = if cfg!(windows) {
            self.stable_id.eq_ignore_ascii_case(&other.stable_id)
        } else {
            self.stable_id == other.stable_id
        };
        stable && self.interface_index == other.interface_index && self.mac == other.mac
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkDetails {
    pub subnet_mask: Option<Ipv4Addr>,
    pub ipv6: Vec<IpAddr>,
    pub gateways: Vec<IpAddr>,
    pub dns: Vec<IpAddr>,
}

/// Is this the `fe80::/10` link-local range?
///
/// A link-local address is how IPv6 looks when it is running but not routable.
/// Everything that reports IPv6 state has to separate it from a global address,
/// otherwise "IPv6 is up" and "IPv6 can reach nothing" read identically — and
/// the second is what users describe as "IPv6 does not work".
pub fn is_link_local(address: &IpAddr) -> bool {
    match address {
        IpAddr::V6(value) => {
            let octets = value.octets();
            octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80
        }
        IpAddr::V4(_) => false,
    }
}

/// How many routable IPv6 addresses the given adapters hold between them.
pub fn global_ipv6_count(adapters: &[AdapterInfo]) -> usize {
    adapters
        .iter()
        .flat_map(|adapter| adapter.details.ipv6.iter())
        .filter(|address| !is_link_local(address))
        .count()
}

/// Weights from the reference C# `ScoreCandidate`. Reaching the authentication
/// server is worth more than every other signal combined, so an adapter on the
/// real authentication path always wins over a better-looking idle one.
const SCORE_PREFERRED_ROUTE: u32 = 1000;
const SCORE_HAS_GATEWAY: u32 = 300;
const SCORE_REAL_MEDIA: u32 = 200;

fn score(adapter: &AdapterInfo, preferred_route: Option<u32>) -> u32 {
    let mut score = 0;
    if preferred_route.is_some_and(|index| index == adapter.interface_index) {
        score += SCORE_PREFERRED_ROUTE;
    }
    if adapter.has_gateway {
        score += SCORE_HAS_GATEWAY;
    }
    if !adapter.is_wireless {
        score += SCORE_REAL_MEDIA;
    }
    score
}

/// The adapter that should carry authentication traffic, best first. When
/// `destination` is given, the interface the OS would use to reach it is
/// preferred, which is the signal the original gets from its own route work.
pub fn select_for(destination: Option<Ipv4Addr>) -> Option<AdapterInfo> {
    candidates_for(destination).into_iter().next()
}

/// Ranking is only a probe order; the session must verify a challenge before login.
pub fn candidates_for(destination: Option<Ipv4Addr>) -> Vec<AdapterInfo> {
    let preferred_route = destination.and_then(route::best_interface_index);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let preferred_route = preferred_route.or_else(route::default_interface_index);
    let mut adapters = list();
    rank_candidates(
        &mut adapters,
        preferred_route,
        remembered_adapter().as_deref(),
    );
    adapters
}

fn rank_candidates(adapters: &mut [AdapterInfo], route: Option<u32>, remembered: Option<&str>) {
    let is_remembered = |adapter: &AdapterInfo| {
        remembered.is_some_and(|id| {
            if cfg!(windows) {
                id.eq_ignore_ascii_case(&adapter.stable_id)
            } else {
                id == adapter.stable_id
            }
        })
    };
    adapters.sort_by(|a, b| {
        is_remembered(b)
            .cmp(&is_remembered(a))
            .then_with(|| score(b, route).cmp(&score(a, route)))
            .then_with(|| a.stable_id.cmp(&b.stable_id))
            .then_with(|| a.ipv4.cmp(&b.ipv4))
    });
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RememberedAdapter {
    stable_id: String,
}

/// Contains only the successful interface GUID, never addresses or credentials.
pub fn remembered_adapter() -> Option<String> {
    let path = crate::preferences::data_directory()
        .ok()?
        .join("adapter.json");
    let value: RememberedAdapter = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (!value.stable_id.is_empty()).then_some(value.stable_id)
}

pub(crate) fn remember_adapter(adapter: &AdapterInfo) -> std::io::Result<()> {
    if adapter.stable_id.is_empty() {
        return Err(std::io::Error::other("网卡缺少稳定标识"));
    }
    let directory = crate::preferences::data_directory()?;
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("adapter.json");
    let temporary = directory.join(format!("adapter.{}.tmp", std::process::id()));
    let value = RememberedAdapter {
        stable_id: adapter.stable_id.clone(),
    };
    std::fs::write(&temporary, serde_json::to_vec(&value)?)?;
    let result = crate::preferences::replace(&temporary, &path);
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Adapters that can carry the campus authentication traffic, best first.
pub fn select() -> Option<AdapterInfo> {
    select_for(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalAdapterStatus {
    pub friendly_name: String,
    pub ipv4: Option<Ipv4Addr>,
    pub is_apipa: bool,
}

/// Every adapter that looks physically present and usable.
pub fn list() -> Vec<AdapterInfo> {
    platform::list()
}

/// Legacy by-name settings APIs may only act on an unambiguous physical
/// interface. Multiple addresses on the same card are expected.
pub(crate) fn named_physical_adapter(name: &str) -> Result<AdapterInfo, String> {
    if name.trim().is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
        return Err("网卡名称无效，未修改网络设置".into());
    }
    resolve_physical_adapter(name, list())
}

fn resolve_physical_adapter(name: &str, cards: Vec<AdapterInfo>) -> Result<AdapterInfo, String> {
    let matches =
        |value: &str| value == name || (cfg!(windows) && value.eq_ignore_ascii_case(name));
    let mut candidates = cards
        .into_iter()
        .filter(|a| matches(&a.stable_id) || matches(&a.friendly_name));
    let selected = candidates.next().ok_or("未找到目标物理网卡")?;
    if candidates.any(|a| !a.same_physical_adapter(&selected)) {
        return Err("网卡名称对应多个物理设备，请明确选择目标网卡".into());
    }
    Ok(selected)
}

/// Inspects connected physical adapters even when they only hold an APIPA
/// (`169.254.x.x`) or missing IPv4 address, for pre-flight diagnosis.
pub fn physical_adapter_statuses() -> Vec<PhysicalAdapterStatus> {
    platform::physical_statuses()
}

/// Descriptions that never carry campus authentication traffic.
#[cfg(any(windows, test))]
const VIRTUAL_KEYWORDS: [&str; 24] = [
    "hyper-v",
    "vethernet",
    "vmware",
    "virtualbox",
    "vbox",
    "wsl",
    "loopback",
    "tap-",
    "tap ",
    "tun",
    "vpn",
    "bluetooth",
    "npcap",
    "winpcap",
    "tailscale",
    "zerotier",
    "wan miniport",
    "wi-fi direct",
    "wifi direct",
    "teredo",
    "isatap",
    "docker",
    "forticlient",
    "wireguard",
];

#[cfg(any(windows, test))]
fn contains_ignore_ascii_case(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

#[cfg(any(windows, test))]
fn looks_virtual(friendly_name: &str, description: &str) -> bool {
    VIRTUAL_KEYWORDS.iter().any(|keyword| {
        let needle = keyword.as_bytes();
        contains_ignore_ascii_case(friendly_name, needle)
            || contains_ignore_ascii_case(description, needle)
    })
}

fn mac_from_bytes(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 6 || bytes[..6].iter().all(|byte| *byte == 0) {
        return None;
    }
    let mut value = 0u64;
    for byte in &bytes[..6] {
        value = (value << 8) | u64::from(*byte);
    }
    Some(value)
}

/// Addresses that mean "no usable address yet".
fn usable_ipv4(address: Ipv4Addr) -> bool {
    !address.is_unspecified() && !address.is_loopback() && !address.is_link_local()
}

#[cfg(windows)]
mod platform {
    use super::{AdapterInfo, looks_virtual, mac_from_bytes, usable_ipv4};
    use std::net::Ipv4Addr;
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};

    /// `IfType` values from `iptypes.h`.
    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;
    /// `IfOperStatusUp`.
    const IF_OPER_STATUS_UP: i32 = 1;
    /// `MAX_ADAPTER_ADDRESS_LENGTH`.
    const MAX_ADAPTER_ADDRESS_LENGTH: usize = 8;

    pub fn list() -> Vec<AdapterInfo> {
        let mut size = 16 * 1024u32;
        // The API returns aligned structs with pointers, not a byte-aligned payload.
        let mut buffer: Vec<u64> = Vec::new();
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_INCLUDE_GATEWAYS;
        let mut succeeded = false;
        for _ in 0..3 {
            buffer.resize((size as usize).div_ceil(8), 0);
            let result = unsafe {
                GetAdaptersAddresses(
                    AF_UNSPEC as u32,
                    flags,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut size,
                )
            };
            if result == 0 {
                succeeded = true;
                break;
            }
            if result != ERROR_BUFFER_OVERFLOW {
                // Any other failure means enumeration is unavailable; the
                // caller then falls back to the default MAC and bind-all.
                return Vec::new();
            }
        }
        if !succeeded {
            return Vec::new();
        }

        let mut adapters = Vec::new();
        let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !current.is_null() {
            // SAFETY: `current` walks the list the API wrote into `buffer`,
            // which outlives this loop.
            if let Some(mut found) = unsafe { read_adapter(current) } {
                adapters.append(&mut found);
            }
            current = unsafe { (*current).Next };
        }
        adapters
    }

    pub fn physical_statuses() -> Vec<super::PhysicalAdapterStatus> {
        let mut size = 16 * 1024u32;
        let mut buffer: Vec<u64> = Vec::new();
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
        let mut succeeded = false;
        for _ in 0..3 {
            buffer.resize((size as usize).div_ceil(8), 0);
            let result = unsafe {
                GetAdaptersAddresses(
                    AF_UNSPEC as u32,
                    flags,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut size,
                )
            };
            if result == 0 {
                succeeded = true;
                break;
            }
            if result != ERROR_BUFFER_OVERFLOW {
                return Vec::new();
            }
        }
        if !succeeded {
            return Vec::new();
        }

        let mut statuses = Vec::new();
        let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !current.is_null() {
            let adapter = unsafe { &*current };
            if adapter.OperStatus == IF_OPER_STATUS_UP
                && (adapter.IfType == IF_TYPE_ETHERNET_CSMACD
                    || adapter.IfType == IF_TYPE_IEEE80211)
            {
                let length = adapter.PhysicalAddressLength as usize;
                if length > 0
                    && length <= MAX_ADAPTER_ADDRESS_LENGTH
                    && !adapter.AdapterName.is_null()
                    && mac_from_bytes(&adapter.PhysicalAddress[..length]).is_some()
                {
                    let friendly_name = unsafe { wide_to_string(adapter.FriendlyName) };
                    let description = unsafe { wide_to_string(adapter.Description) };
                    if !looks_virtual(&friendly_name, &description) {
                        let mut chosen: Option<Ipv4Addr> = None;
                        let mut unicast = adapter.FirstUnicastAddress;
                        while !unicast.is_null() {
                            let entry = unsafe { &*unicast };
                            if let Some(std::net::IpAddr::V4(ip)) =
                                unsafe { ip_from_socket(entry.Address.lpSockaddr) }
                                && !ip.is_unspecified()
                                && !ip.is_loopback()
                            {
                                if usable_ipv4(ip) {
                                    chosen = Some(ip);
                                    break;
                                }
                                if chosen.is_none() {
                                    chosen = Some(ip);
                                }
                            }
                            unicast = entry.Next;
                        }
                        statuses.push(super::PhysicalAdapterStatus {
                            friendly_name,
                            ipv4: chosen,
                            is_apipa: chosen.is_some_and(|ip| ip.is_link_local()),
                        });
                    }
                }
            }
            current = unsafe { (*current).Next };
        }
        statuses
    }

    unsafe fn read_adapter(current: *const IP_ADAPTER_ADDRESSES_LH) -> Option<Vec<AdapterInfo>> {
        let adapter = unsafe { &*current };
        if adapter.OperStatus != IF_OPER_STATUS_UP {
            return None;
        }
        if adapter.IfType != IF_TYPE_ETHERNET_CSMACD && adapter.IfType != IF_TYPE_IEEE80211 {
            return None;
        }
        let length = adapter.PhysicalAddressLength as usize;
        if length == 0 || length > MAX_ADAPTER_ADDRESS_LENGTH || adapter.AdapterName.is_null() {
            return None;
        }
        let mac = mac_from_bytes(&adapter.PhysicalAddress[..length])?;
        let friendly_name = unsafe { wide_to_string(adapter.FriendlyName) };
        let description = unsafe { wide_to_string(adapter.Description) };
        if looks_virtual(&friendly_name, &description) {
            return None;
        }

        let mut addresses = Vec::new();
        let mut details = super::NetworkDetails::default();
        let mut unicast = adapter.FirstUnicastAddress;
        while !unicast.is_null() {
            let entry = unsafe { &*unicast };
            if let Some(ip) = unsafe { ip_from_socket(entry.Address.lpSockaddr) } {
                match ip {
                    std::net::IpAddr::V4(address)
                        if usable_ipv4(address) && entry.DadState == 4 =>
                    {
                        let prefix = entry.OnLinkPrefixLength;
                        let mask = if prefix > 0 && prefix <= 32 {
                            Some(Ipv4Addr::from(u32::MAX << (32 - prefix)))
                        } else {
                            None
                        };
                        if !addresses.iter().any(|(ip, _)| *ip == address) {
                            addresses.push((address, mask));
                        }
                    }
                    std::net::IpAddr::V6(_) => details.ipv6.push(ip),
                    std::net::IpAddr::V4(_) => {}
                }
            }
            unicast = entry.Next;
        }
        if addresses.is_empty() {
            return None;
        }

        let mut gateway = adapter.FirstGatewayAddress;
        while !gateway.is_null() {
            let entry = unsafe { &*gateway };
            if let Some(address) = unsafe { ip_from_socket(entry.Address.lpSockaddr) } {
                details.gateways.push(address);
            }
            gateway = entry.Next;
        }
        let mut dns = adapter.FirstDnsServerAddress;
        while !dns.is_null() {
            let entry = unsafe { &*dns };
            if let Some(address) = unsafe { ip_from_socket(entry.Address.lpSockaddr) } {
                details.dns.push(address);
            }
            dns = entry.Next;
        }

        // SAFETY: GetAdaptersAddresses owns a terminated adapter GUID string.
        let stable_id = unsafe { std::ffi::CStr::from_ptr(adapter.AdapterName.cast()) }
            .to_string_lossy()
            .into_owned();
        Some(
            addresses
                .into_iter()
                .map(|(ipv4, subnet_mask)| AdapterInfo {
                    stable_id: stable_id.clone(),
                    friendly_name: friendly_name.clone(),
                    description: description.clone(),
                    ipv4,
                    mac,
                    is_wireless: adapter.IfType == IF_TYPE_IEEE80211,
                    has_gateway: !adapter.FirstGatewayAddress.is_null(),
                    // `IfIndex` lives in the header's leading union, next to `Length`;
                    // it is the same index the routing APIs report.
                    interface_index: unsafe { adapter.Anonymous1.Anonymous.IfIndex },
                    details: super::NetworkDetails {
                        subnet_mask,
                        ..details.clone()
                    },
                })
                .collect(),
        )
    }

    unsafe fn ip_from_socket(
        address: *const windows_sys::Win32::Networking::WinSock::SOCKADDR,
    ) -> Option<std::net::IpAddr> {
        if address.is_null() {
            return None;
        }
        let family = unsafe { std::ptr::read_unaligned(address.cast::<u16>()) };
        if family == AF_INET6 {
            // SOCKADDR_IN6 stores its 16 address octets at offset 8.
            let bytes =
                unsafe { std::ptr::read_unaligned(address.cast::<u8>().add(8).cast::<[u8; 16]>()) };
            Some(std::net::IpAddr::V6(std::net::Ipv6Addr::from(bytes)))
        } else {
            unsafe { ipv4_from_socket_address(address) }.map(std::net::IpAddr::V4)
        }
    }

    unsafe fn ipv4_from_socket_address(
        address: *const windows_sys::Win32::Networking::WinSock::SOCKADDR,
    ) -> Option<Ipv4Addr> {
        if address.is_null() {
            return None;
        }
        // `sockaddr_in` is a fixed ABI: family at 0, port at 2, address at 4.
        // Reading the raw bytes avoids depending on the `IN_ADDR` union layout.
        let family = unsafe { std::ptr::read_unaligned(address as *const u16) };
        if family != AF_INET {
            return None;
        }
        let bytes =
            unsafe { std::ptr::read_unaligned((address as *const u8).add(4) as *const [u8; 4]) };
        Some(Ipv4Addr::from(bytes))
    }

    unsafe fn wide_to_string(value: *const u16) -> String {
        if value.is_null() {
            return String::new();
        }
        let mut length = 0usize;
        while unsafe { *value.add(length) } != 0 {
            length += 1;
            if length > 512 {
                break;
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(value, length) };
        String::from_utf16_lossy(slice)
    }
}

// Linux implementation and fixtures are ported from origin/linux (9735565).
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // Run pure Linux fixtures on Windows/macOS too.
#[path = "adapter/linux.rs"]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(any(unix, test))]
#[path = "adapter/command.rs"]
pub(crate) mod command;
#[cfg(any(target_os = "macos", test))]
#[path = "adapter/macos_parse.rs"]
mod macos_parse;
#[cfg(target_os = "macos")]
#[path = "adapter/macos.rs"]
mod platform;
#[cfg(unix)]
#[path = "adapter/unix.rs"]
pub(crate) mod unix;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::{AdapterInfo, PhysicalAdapterStatus};

    pub fn list() -> Vec<AdapterInfo> {
        Vec::new()
    }

    pub fn physical_statuses() -> Vec<PhysicalAdapterStatus> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_lookup_accepts_multiple_addresses_but_rejects_replaced_hardware() {
        let original = AdapterInfo {
            stable_id: "nic0".into(),
            friendly_name: "LAN".into(),
            description: String::new(),
            ipv4: Ipv4Addr::new(192, 0, 2, 3),
            mac: 0x112233445566,
            is_wireless: false,
            has_gateway: true,
            interface_index: 1,
            details: Default::default(),
        };
        let mut second = original.clone();
        second.ipv4 = Ipv4Addr::new(192, 0, 2, 4);
        assert!(resolve_physical_adapter("LAN", vec![original.clone(), second.clone()]).is_ok());
        second.friendly_name = "renamed".into();
        assert!(second.same_physical_adapter(&original));
        second.mac += 1;
        assert!(!second.same_physical_adapter(&original));
        assert!(resolve_physical_adapter("nic0", vec![original, second]).is_err());
        for invalid in ["", "  ", "-adapter", "eth0\n", "eth0\r", "eth0\0"] {
            assert!(named_physical_adapter(invalid).is_err());
        }
    }

    #[test]
    fn remembered_guid_wins_even_when_index_and_dhcp_address_change() {
        let make = |id: &str, index, ip| AdapterInfo {
            stable_id: id.into(),
            friendly_name: "wired".into(),
            description: "physical".into(),
            ipv4: ip,
            mac: 0x1122_3344_5566,
            is_wireless: false,
            has_gateway: true,
            interface_index: index,
            details: Default::default(),
        };
        let mut items = vec![
            make("other", 1, Ipv4Addr::new(192, 168, 1, 2)),
            make("CAMPUS", 99, Ipv4Addr::new(49, 140, 1, 3)),
        ];
        rank_candidates(
            &mut items,
            Some(1),
            Some(if cfg!(windows) { "campus" } else { "CAMPUS" }),
        );
        assert_eq!(items[0].stable_id, "CAMPUS");
        // An unplugged/replaced remembered adapter must not prevent fallback.
        rank_candidates(&mut items, Some(1), Some("missing"));
        assert_eq!(items[0].stable_id, "other");
        let encoded = serde_json::to_string(&RememberedAdapter {
            stable_id: "campus".into(),
        })
        .unwrap();
        assert_eq!(encoded, r#"{"stable_id":"campus"}"#);
    }

    #[test]
    fn virtual_adapters_are_rejected() {
        assert!(looks_virtual(
            "vEthernet (WSL)",
            "Hyper-V Virtual Ethernet Adapter"
        ));
        assert!(looks_virtual(
            "Ethernet 2",
            "VMware Virtual Ethernet Adapter for VMnet8"
        ));
        assert!(looks_virtual(
            "Local Area Connection",
            "TAP-Windows Adapter V9"
        ));
        assert!(looks_virtual(
            "Ethernet",
            "Sangfor SSL VPN CS Support System VNIC"
        ));
        assert!(!looks_virtual(
            "以太网",
            "Realtek PCIe GbE Family Controller"
        ));
        assert!(!looks_virtual("WLAN", "Intel(R) Wi-Fi 6 AX201 160MHz"));
    }

    #[test]
    fn mac_conversion_requires_six_non_zero_bytes() {
        assert_eq!(mac_from_bytes(&[0, 1, 2, 3, 4, 5]), Some(0x0001_0203_0405));
        assert_eq!(
            mac_from_bytes(&[0x11, 0x22, 0x88, 0x77, 0x66, 0x55]),
            Some(0x1122_8877_6655)
        );
        assert_eq!(mac_from_bytes(&[0; 6]), None, "all-zero MAC is not usable");
        assert_eq!(
            mac_from_bytes(&[0, 1, 2, 3]),
            None,
            "short MAC is not usable"
        );
    }

    #[test]
    fn apipa_and_loopback_addresses_are_not_usable() {
        assert!(!usable_ipv4(Ipv4Addr::UNSPECIFIED));
        assert!(!usable_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!usable_ipv4(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(usable_ipv4(Ipv4Addr::new(10, 100, 61, 20)));
    }

    #[test]
    fn ranking_prefers_wired_adapters_with_a_gateway() {
        let wired = AdapterInfo {
            stable_id: "wired".into(),
            friendly_name: "以太网".into(),
            description: "Realtek PCIe GbE Family Controller".into(),
            ipv4: Ipv4Addr::new(10, 100, 61, 20),
            mac: 0x1122_3344_5566,
            is_wireless: false,
            has_gateway: true,
            interface_index: 7,
            details: NetworkDetails::default(),
        };
        let wireless = AdapterInfo {
            stable_id: "wireless".into(),
            friendly_name: "WLAN".into(),
            description: "Intel(R) Wi-Fi 6 AX201".into(),
            ipv4: Ipv4Addr::new(10, 100, 61, 21),
            mac: 0xaabb_ccdd_eeff,
            is_wireless: true,
            has_gateway: true,
            interface_index: 12,
            details: NetworkDetails::default(),
        };
        assert!(score(&wired, None) > score(&wireless, None));
    }

    #[test]
    fn the_route_the_os_would_use_beats_every_other_signal() {
        // The C# reference gives the preferred route index +1000, more than the
        // gateway (+300) and media type (+200) combined. That matters because a
        // wireless adapter on the authentication path is still the right one.
        let preferred_wireless = AdapterInfo {
            stable_id: "wireless".into(),
            friendly_name: "WLAN".into(),
            description: "Intel(R) Wi-Fi 6 AX201".into(),
            ipv4: Ipv4Addr::new(10, 100, 61, 21),
            mac: 0xaabb_ccdd_eeff,
            is_wireless: true,
            has_gateway: true,
            interface_index: 12,
            details: NetworkDetails::default(),
        };
        let idle_wired = AdapterInfo {
            stable_id: "wired".into(),
            friendly_name: "以太网 2".into(),
            description: "Realtek PCIe GbE Family Controller".into(),
            ipv4: Ipv4Addr::new(192, 168, 1, 20),
            mac: 0x1122_3344_5566,
            is_wireless: false,
            has_gateway: true,
            interface_index: 7,
            details: NetworkDetails::default(),
        };
        assert!(
            score(&preferred_wireless, Some(12)) > score(&idle_wired, None),
            "the adapter actually on the authentication path must win"
        );
        assert!(
            score(&idle_wired, Some(7)) > score(&preferred_wireless, None),
            "and the preference must follow the destination, not the media"
        );
        // Without a destination the previous wired-first order still holds.
        assert!(score(&idle_wired, None) > score(&preferred_wireless, None));
    }

    #[test]
    fn enumeration_returns_only_usable_adapters() {
        for adapter in list() {
            assert!(usable_ipv4(adapter.ipv4), "{adapter:?}");
            assert_ne!(adapter.mac, 0, "{adapter:?}");
            // Reading `IfIndex` out of the header union must agree with the
            // routing APIs, which never use index 0 for a real interface.
            assert_ne!(adapter.interface_index, 0, "{adapter:?}");
            #[cfg(windows)]
            assert!(!looks_virtual(&adapter.friendly_name, &adapter.description));
        }
    }
}
