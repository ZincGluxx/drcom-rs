//! On-demand pure-Rust connectivity checks (no external `curl`/`ping` subprocesses).
//!
//! All probes use `socket2` + `std::net::TcpStream` with explicit source binding
//! and bounded timeouts, running concurrently across independent targets.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::thread;
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use crate::adapter::AdapterInfo;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    V4,
    V6,
}

/// Machine-readable probe state exposed in `ProbeView`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ProbeState {
    Untested = 0,
    Ok = 1,
    Warning = 2,
    Failed = 3,
    Disabled = 4,
}

/// Result of a campus, IPv4, or IPv6 reachability probe.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProbeReport {
    pub state: ProbeState,
    pub summary: String,
    pub detail: String,
}

const CONNECT_TIMEOUT: Duration = Duration::from_millis(1800);
const HTTP_TIMEOUT: Duration = Duration::from_millis(2000);
const MAX_HTTP_HEADER_BYTES: usize = 4096;

const CAPTIVE_V4_TARGETS: [(&str, u16, &str); 3] = [
    ("connect.rom.miui.com", 80, "/generate_204"),
    (
        "connectivitycheck.platform.hicloud.com",
        80,
        "/generate_204",
    ),
    ("www.qualcomm.cn", 80, "/generate_204"),
];

const FALLBACK_V4_TCP: [(&str, IpAddr, u16); 2] = [
    (
        "223.5.5.5:443",
        IpAddr::V4(Ipv4Addr::new(223, 5, 5, 5)),
        443,
    ),
    (
        "119.29.29.29:443",
        IpAddr::V4(Ipv4Addr::new(119, 29, 29, 29)),
        443,
    ),
];

const V6_FALLBACK_DNS_IP: Ipv6Addr = Ipv6Addr::new(0x2400, 0x3200, 0, 0, 0, 0, 0, 1);

#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetOutcome {
    HttpOk {
        label: String,
        remote: IpAddr,
        status: u16,
        rtt_ms: u64,
    },
    CaptivePortal {
        label: String,
        remote: IpAddr,
        status: u16,
        location: Option<String>,
    },
    TcpOk {
        label: String,
        remote: IpAddr,
        rtt_ms: u64,
    },
    DnsFailed {
        label: String,
    },
    TcpFailed {
        label: String,
    },
}

/// Checks reachability to the campus network using the built-in auth server
/// and campus web endpoints (`login.jlu.edu.cn:80`, `jlu.edu.cn:443`).
pub fn campus_probe() -> ProbeReport {
    campus_probe_for(&crate::config::BUILTIN_SERVERS, None)
}

/// Checks reachability to the configured campus auth servers and campus web
/// endpoints, optionally source-bound to `adapter`.
pub fn campus_probe_for(servers: &[Ipv4Addr], adapter: Option<&AdapterInfo>) -> ProbeReport {
    let source = adapter.map(|item| IpAddr::V4(item.ipv4));
    let interface_index = adapter.map(|item| item.interface_index);

    let outcomes = thread::scope(|scope| {
        let mut handles = Vec::new();
        for &server in servers {
            let label = format!("{server}:80");
            handles.push(scope.spawn(move || {
                probe_tcp_addr(
                    &label,
                    SocketAddr::new(IpAddr::V4(server), 80),
                    source,
                    interface_index,
                )
            }));
        }
        for (host, port) in [("login.jlu.edu.cn", 80u16), ("jlu.edu.cn", 443u16)] {
            handles
                .push(scope.spawn(move || {
                    probe_tcp_host(host, port, Family::V4, source, interface_index)
                }));
        }
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| TargetOutcome::TcpFailed {
                    label: "campus".into(),
                })
            })
            .collect::<Vec<_>>()
    });

    summarize_campus(&outcomes)
}

/// Checks external internet reachability for `family`, source-bound to `adapter`.
pub fn internet_probe(
    family: Family,
    adapter: Option<&AdapterInfo>,
    ipv6_disabled: bool,
) -> ProbeReport {
    match family {
        Family::V4 => probe_v4(adapter),
        Family::V6 => probe_v6(adapter, ipv6_disabled),
    }
}

fn probe_v4(adapter: Option<&AdapterInfo>) -> ProbeReport {
    let Some(adapter) = adapter else {
        return ProbeReport {
            state: ProbeState::Failed,
            summary: "无可用网卡".into(),
            detail: "未检测到可用的物理网卡，请插好网线或连接校园 Wi-Fi 后重试".into(),
        };
    };
    let source = IpAddr::V4(adapter.ipv4);
    let iface = Some(adapter.interface_index);

    let (http_outcomes, tcp_outcomes) = thread::scope(|scope| {
        let http_handles: Vec<_> = CAPTIVE_V4_TARGETS
            .iter()
            .map(|&(host, port, path)| {
                scope.spawn(move || {
                    probe_http_204(host, port, path, Family::V4, Some(source), iface)
                })
            })
            .collect();
        let tcp_handles: Vec<_> = FALLBACK_V4_TCP
            .iter()
            .map(|&(label, ip, port)| {
                scope.spawn(move || {
                    probe_tcp_addr(label, SocketAddr::new(ip, port), Some(source), iface)
                })
            })
            .collect();
        let http = http_handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| TargetOutcome::TcpFailed {
                    label: "http".into(),
                })
            })
            .collect::<Vec<_>>();
        let tcp = tcp_handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| TargetOutcome::TcpFailed {
                    label: "tcp".into(),
                })
            })
            .collect::<Vec<_>>();
        (http, tcp)
    });

    summarize_v4(&http_outcomes, &tcp_outcomes, source)
}

fn probe_v6(adapter: Option<&AdapterInfo>, ipv6_disabled: bool) -> ProbeReport {
    if ipv6_disabled {
        return ProbeReport {
            state: ProbeState::Disabled,
            summary: "已禁用 IPv6".into(),
            detail: "已在设置中禁用当前网卡的 IPv6 协议".into(),
        };
    }
    let Some(adapter) = adapter else {
        return ProbeReport {
            state: ProbeState::Failed,
            summary: "无可用网卡".into(),
            detail: "未检测到可用的物理网卡，无法检测 IPv6".into(),
        };
    };
    let Some(source) = first_global_ipv6(&adapter.details.ipv6) else {
        return if adapter.details.ipv6.is_empty() {
            ProbeReport {
                state: ProbeState::Warning,
                summary: "无 IPv6 地址".into(),
                detail: format!("网卡 {} 尚未分配 IPv6 地址", adapter.friendly_name),
            }
        } else {
            ProbeReport {
                state: ProbeState::Warning,
                summary: "仅链路本地地址".into(),
                detail: format!(
                    "网卡 {} 仅有链路本地 IPv6 地址（fe80::/10），无法访问 IPv6 公网",
                    adapter.friendly_name
                ),
            }
        };
    };
    let iface = Some(adapter.interface_index);

    let (dns_outcomes, raw_outcome) = thread::scope(|scope| {
        let tsinghua =
            scope.spawn(|| probe_v6_http("ipv6.tsinghua.edu.cn", 80, "/", Some(source), iface));
        let baidu =
            scope.spawn(|| probe_tcp_host("www.baidu.com", 443, Family::V6, Some(source), iface));
        let alidns = scope.spawn(|| {
            probe_tcp_addr(
                "[2400:3200::1]:443",
                SocketAddr::new(IpAddr::V6(V6_FALLBACK_DNS_IP), 443),
                Some(source),
                iface,
            )
        });
        (
            vec![
                tsinghua
                    .join()
                    .unwrap_or_else(|_| TargetOutcome::TcpFailed {
                        label: "ipv6.tsinghua.edu.cn".into(),
                    }),
                baidu.join().unwrap_or_else(|_| TargetOutcome::TcpFailed {
                    label: "www.baidu.com".into(),
                }),
            ],
            alidns.join().unwrap_or_else(|_| TargetOutcome::TcpFailed {
                label: "[2400:3200::1]:443".into(),
            }),
        )
    });

    summarize_v6(&dns_outcomes, &raw_outcome, source)
}

/// Returns the first global unicast IPv6 address (`2000::/3`) from `addresses`.
pub(crate) fn first_global_ipv6(addresses: &[IpAddr]) -> Option<IpAddr> {
    addresses
        .iter()
        .copied()
        .find(|ip| matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000))
}

fn summarize_campus(outcomes: &[TargetOutcome]) -> ProbeReport {
    if let Some((label, remote, rtt_ms)) = outcomes
        .iter()
        .filter_map(|item| match item {
            TargetOutcome::TcpOk {
                label,
                remote,
                rtt_ms,
            } => Some((label.as_str(), *remote, *rtt_ms)),
            _ => None,
        })
        .min_by_key(|(_, _, rtt)| *rtt)
    {
        return ProbeReport {
            state: ProbeState::Ok,
            summary: format!("可达 · {rtt_ms} ms"),
            detail: format!("校内 {label}（{remote}）TCP 可达，延迟 {rtt_ms} ms"),
        };
    }

    let any_tcp_failed = outcomes
        .iter()
        .any(|item| matches!(item, TargetOutcome::TcpFailed { .. }));
    let any_dns_failed = outcomes
        .iter()
        .any(|item| matches!(item, TargetOutcome::DnsFailed { .. }));

    if any_tcp_failed {
        ProbeReport {
            state: ProbeState::Failed,
            summary: "校内不可达".into(),
            detail: if any_dns_failed {
                "校内服务器 TCP 连接失败且校内域名无法解析，请检查网线或校园 Wi-Fi".into()
            } else {
                "无法连接校内服务器（TCP 超时或被拒绝），请检查网线或校园 Wi-Fi".into()
            },
        }
    } else {
        ProbeReport {
            state: ProbeState::Failed,
            summary: "DNS 无法解析".into(),
            detail: "无法解析校内域名（login.jlu.edu.cn / jlu.edu.cn），请检查 DNS 或校园网连接"
                .into(),
        }
    }
}

fn summarize_v4(
    http_outcomes: &[TargetOutcome],
    tcp_outcomes: &[TargetOutcome],
    source: IpAddr,
) -> ProbeReport {
    if let Some((label, remote, rtt_ms)) = http_outcomes
        .iter()
        .filter_map(|item| match item {
            TargetOutcome::HttpOk {
                label,
                remote,
                rtt_ms,
                ..
            } => Some((label.as_str(), *remote, *rtt_ms)),
            _ => None,
        })
        .min_by_key(|(_, _, rtt)| *rtt)
    {
        return ProbeReport {
            state: ProbeState::Ok,
            summary: format!("可用 · {rtt_ms} ms"),
            detail: format!("{label} 返回 HTTP 204（{remote}，{rtt_ms} ms，源地址 {source}）"),
        };
    }

    if let Some(TargetOutcome::CaptivePortal {
        label,
        remote,
        status,
        location,
    }) = http_outcomes
        .iter()
        .find(|item| matches!(item, TargetOutcome::CaptivePortal { .. }))
    {
        let location_note = location
            .as_deref()
            .map(|loc| format!(" -> {loc}"))
            .unwrap_or_default();
        return ProbeReport {
            state: ProbeState::Warning,
            summary: "需校园网认证（被网关拦截）".into(),
            detail: format!(
                "{label}（{remote}）返回 HTTP {status}{location_note}，外网请求被认证网关拦截"
            ),
        };
    }

    let tcp_best = tcp_outcomes
        .iter()
        .filter_map(|item| match item {
            TargetOutcome::TcpOk {
                label,
                remote,
                rtt_ms,
            } => Some((label.as_str(), *remote, *rtt_ms)),
            _ => None,
        })
        .min_by_key(|(_, _, rtt)| *rtt);

    let all_http_dns_failed = !http_outcomes.is_empty()
        && http_outcomes
            .iter()
            .all(|item| matches!(item, TargetOutcome::DnsFailed { .. }));

    if all_http_dns_failed {
        return ProbeReport {
            state: ProbeState::Failed,
            summary: "DNS 无法解析".into(),
            detail: match tcp_best {
                Some((label, _, rtt_ms)) => format!(
                    "外网 {label} TCP 可达（{rtt_ms} ms），但域名解析失败，请检查网卡 DNS 设置（源地址 {source}）"
                ),
                None => {
                    format!("无法解析外网检测域名，请检查 DNS 设置或认证状态（源地址 {source}）")
                }
            },
        };
    }

    if let Some((label, remote, rtt_ms)) = tcp_best {
        return ProbeReport {
            state: ProbeState::Ok,
            summary: format!("可用 · {rtt_ms} ms"),
            detail: format!(
                "外网 {label}（{remote}）TCP 443 可达，延迟 {rtt_ms} ms（源地址 {source}）"
            ),
        };
    }

    ProbeReport {
        state: ProbeState::Failed,
        summary: "外网不可达".into(),
        detail: format!("无法连接外网检测节点（源地址 {source}），请先完成校园网认证或检查网关"),
    }
}

fn summarize_v6(
    dns_outcomes: &[TargetOutcome],
    raw_outcome: &TargetOutcome,
    source: IpAddr,
) -> ProbeReport {
    if let Some(TargetOutcome::CaptivePortal {
        label,
        remote,
        status,
        location,
    }) = dns_outcomes
        .iter()
        .find(|item| matches!(item, TargetOutcome::CaptivePortal { .. }))
    {
        let location_note = location
            .as_deref()
            .map(|loc| format!(" -> {loc}"))
            .unwrap_or_default();
        return ProbeReport {
            state: ProbeState::Warning,
            summary: "需校园网认证（被网关拦截）".into(),
            detail: format!("{label}（{remote}）返回 HTTP {status}{location_note}"),
        };
    }

    let best_ok = dns_outcomes
        .iter()
        .chain(std::iter::once(raw_outcome))
        .filter_map(|item| match item {
            TargetOutcome::HttpOk {
                label,
                remote,
                rtt_ms,
                ..
            }
            | TargetOutcome::TcpOk {
                label,
                remote,
                rtt_ms,
            } => Some((label.as_str(), *remote, *rtt_ms)),
            _ => None,
        })
        .min_by_key(|(_, _, rtt)| *rtt);

    let all_dns_failed = !dns_outcomes.is_empty()
        && dns_outcomes
            .iter()
            .all(|item| matches!(item, TargetOutcome::DnsFailed { .. }));

    if all_dns_failed {
        return match best_ok {
            Some((label, _, rtt_ms)) => ProbeReport {
                state: ProbeState::Failed,
                summary: "DNS 无法解析".into(),
                detail: format!(
                    "IPv6 {label} TCP 可达（{rtt_ms} ms），但 AAAA 域名解析失败（源地址 {source}）"
                ),
            },
            None => ProbeReport {
                state: ProbeState::Failed,
                summary: "DNS 无法解析".into(),
                detail: format!("IPv6 域名解析失败且节点不可达（源地址 {source}）"),
            },
        };
    }

    if let Some((label, remote, rtt_ms)) = best_ok {
        return ProbeReport {
            state: ProbeState::Ok,
            summary: format!("可用 · {rtt_ms} ms"),
            detail: format!("IPv6 {label}（{remote}）可达，延迟 {rtt_ms} ms（源地址 {source}）"),
        };
    }

    ProbeReport {
        state: ProbeState::Failed,
        summary: "外网不可达".into(),
        detail: format!("无法通过 IPv6 访问公网节点（源地址 {source}）"),
    }
}

fn resolve_family(host: &str, port: u16, family: Family) -> Option<Vec<SocketAddr>> {
    let addrs = (host, port).to_socket_addrs().ok()?;
    let mut filtered = Vec::new();
    for addr in addrs {
        if addr.ip().is_ipv6() == (family == Family::V6)
            && !addr.ip().is_loopback()
            && !addr.ip().is_unspecified()
            && !filtered.contains(&addr)
        {
            filtered.push(addr);
        }
    }
    (!filtered.is_empty()).then_some(filtered)
}

fn connect_bound(
    target: SocketAddr,
    source: Option<IpAddr>,
    interface_index: Option<u32>,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let domain = Domain::for_address(target);
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    if let Some(source_ip) = source {
        // Best-effort interface hint on Windows/macOS; source IP binding works
        // without elevated privileges across all platforms.
        let _ = interface_index;
        socket.bind(&SocketAddr::new(source_ip, 0).into())?;
    }
    socket.connect_timeout(&target.into(), timeout)?;
    Ok(socket.into())
}

fn probe_tcp_addr(
    label: &str,
    target: SocketAddr,
    source: Option<IpAddr>,
    interface_index: Option<u32>,
) -> TargetOutcome {
    let started = Instant::now();
    match connect_bound(target, source, interface_index, CONNECT_TIMEOUT) {
        Ok(_stream) => TargetOutcome::TcpOk {
            label: label.to_string(),
            remote: target.ip(),
            rtt_ms: started.elapsed().as_millis().max(1) as u64,
        },
        Err(_) => TargetOutcome::TcpFailed {
            label: label.to_string(),
        },
    }
}

fn probe_tcp_host(
    host: &str,
    port: u16,
    family: Family,
    source: Option<IpAddr>,
    interface_index: Option<u32>,
) -> TargetOutcome {
    let label = format!("{host}:{port}");
    let Some(addrs) = resolve_family(host, port, family) else {
        return TargetOutcome::DnsFailed { label };
    };
    for addr in addrs.into_iter().take(2) {
        if let TargetOutcome::TcpOk { remote, rtt_ms, .. } =
            probe_tcp_addr(&label, addr, source, interface_index)
        {
            return TargetOutcome::TcpOk {
                label,
                remote,
                rtt_ms,
            };
        }
    }
    TargetOutcome::TcpFailed { label }
}

fn probe_http_204(
    host: &str,
    port: u16,
    path: &str,
    family: Family,
    source: Option<IpAddr>,
    interface_index: Option<u32>,
) -> TargetOutcome {
    let Some(addrs) = resolve_family(host, port, family) else {
        return TargetOutcome::DnsFailed {
            label: host.to_string(),
        };
    };
    for addr in addrs.into_iter().take(2) {
        let outcome = send_http_probe(host, addr, path, source, interface_index, true);
        if !matches!(outcome, TargetOutcome::TcpFailed { .. }) {
            return outcome;
        }
    }
    TargetOutcome::TcpFailed {
        label: host.to_string(),
    }
}

fn probe_v6_http(
    host: &str,
    port: u16,
    path: &str,
    source: Option<IpAddr>,
    interface_index: Option<u32>,
) -> TargetOutcome {
    let Some(addrs) = resolve_family(host, port, Family::V6) else {
        return TargetOutcome::DnsFailed {
            label: host.to_string(),
        };
    };
    for addr in addrs.into_iter().take(2) {
        let outcome = send_http_probe(host, addr, path, source, interface_index, false);
        if !matches!(outcome, TargetOutcome::TcpFailed { .. }) {
            return outcome;
        }
    }
    TargetOutcome::TcpFailed {
        label: host.to_string(),
    }
}

fn send_http_probe(
    host: &str,
    target: SocketAddr,
    path: &str,
    source: Option<IpAddr>,
    interface_index: Option<u32>,
    strict_204: bool,
) -> TargetOutcome {
    let started = Instant::now();
    let Ok(mut stream) = connect_bound(target, source, interface_index, CONNECT_TIMEOUT) else {
        return TargetOutcome::TcpFailed {
            label: host.to_string(),
        };
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_read_timeout(Some(HTTP_TIMEOUT));
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: DrComProbe/1.0\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return TargetOutcome::TcpFailed {
            label: host.to_string(),
        };
    }

    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while raw.len() < MAX_HTTP_HEADER_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let rtt_ms = started.elapsed().as_millis().max(1) as u64;
    classify_http_response(host, target.ip(), &raw, rtt_ms, strict_204)
}

fn parse_http_head(raw: &[u8]) -> Option<(u16, Option<String>)> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let text = std::str::from_utf8(&raw[..header_end]).ok()?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next()?;
    let mut parts = status_line.split_ascii_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let code = parts.next()?.parse::<u16>().ok()?;
    let location = lines.find_map(|line| {
        let (name, val) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("location")
            .then(|| val.trim().to_string())
    });
    Some((code, location))
}

fn looks_like_campus_portal(location: Option<&str>) -> bool {
    let Some(loc) = location else {
        return false;
    };
    let lower = loc.to_ascii_lowercase();
    lower.contains("jlu.edu.cn")
        || lower.contains("10.100.")
        || lower.contains("drcom")
        || lower.contains("portal")
}

fn classify_http_response(
    host: &str,
    remote: IpAddr,
    raw: &[u8],
    rtt_ms: u64,
    strict_204: bool,
) -> TargetOutcome {
    let Some((status, location)) = parse_http_head(raw) else {
        return TargetOutcome::TcpFailed {
            label: host.to_string(),
        };
    };

    if strict_204 {
        if status == 204 {
            return TargetOutcome::HttpOk {
                label: host.to_string(),
                remote,
                status,
                rtt_ms,
            };
        }
        if matches!(status, 200 | 301 | 302 | 303 | 307 | 308) {
            return TargetOutcome::CaptivePortal {
                label: host.to_string(),
                remote,
                status,
                location,
            };
        }
        return TargetOutcome::TcpFailed {
            label: host.to_string(),
        };
    }

    if (200..400).contains(&status) {
        if (300..400).contains(&status) && looks_like_campus_portal(location.as_deref()) {
            return TargetOutcome::CaptivePortal {
                label: host.to_string(),
                remote,
                status,
                location,
            };
        }
        return TargetOutcome::HttpOk {
            label: host.to_string(),
            remote,
            status,
            rtt_ms,
        };
    }
    TargetOutcome::TcpFailed {
        label: host.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::NetworkDetails;
    use std::net::TcpListener;

    fn sample_adapter(ipv6: Vec<IpAddr>) -> AdapterInfo {
        AdapterInfo {
            stable_id: "eth0".into(),
            friendly_name: "以太网".into(),
            description: "Test NIC".into(),
            ipv4: Ipv4Addr::new(10, 100, 61, 20),
            mac: 0x1122_3344_5566,
            is_wireless: false,
            has_gateway: true,
            interface_index: 1,
            details: NetworkDetails {
                subnet_mask: Some(Ipv4Addr::new(255, 255, 255, 0)),
                ipv6,
                gateways: vec![IpAddr::V4(Ipv4Addr::new(10, 100, 61, 1))],
                dns: vec![IpAddr::V4(Ipv4Addr::new(10, 10, 10, 10))],
            },
        }
    }

    #[test]
    fn http_204_and_captive_portal_responses_are_classified_accurately() {
        let remote: IpAddr = "1.2.3.4".parse().unwrap();

        let ok = classify_http_response(
            "connect.rom.miui.com",
            remote,
            b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
            18,
            true,
        );
        assert!(matches!(
            ok,
            TargetOutcome::HttpOk {
                status: 204,
                rtt_ms: 18,
                ..
            }
        ));

        let redirect = classify_http_response(
            "connect.rom.miui.com",
            remote,
            b"HTTP/1.1 302 Found\r\nLocation: http://login.jlu.edu.cn/\r\n\r\n",
            12,
            true,
        );
        assert!(matches!(
            redirect,
            TargetOutcome::CaptivePortal {
                status: 302,
                location: Some(ref loc),
                ..
            } if loc == "http://login.jlu.edu.cn/"
        ));

        let html_200 = classify_http_response(
            "www.qualcomm.cn",
            remote,
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html>login</html>",
            15,
            true,
        );
        assert!(matches!(
            html_200,
            TargetOutcome::CaptivePortal { status: 200, .. }
        ));
    }

    #[test]
    fn summarize_v4_distinguishes_204_portal_dns_and_tcp_fallback() {
        let source: IpAddr = "10.100.61.20".parse().unwrap();
        let remote: IpAddr = "223.5.5.5".parse().unwrap();

        let ok = summarize_v4(
            &[
                TargetOutcome::DnsFailed { label: "a".into() },
                TargetOutcome::HttpOk {
                    label: "connect.rom.miui.com".into(),
                    remote,
                    status: 204,
                    rtt_ms: 14,
                },
            ],
            &[],
            source,
        );
        assert_eq!(ok.state, ProbeState::Ok);
        assert_eq!(ok.summary, "可用 · 14 ms");

        let portal = summarize_v4(
            &[TargetOutcome::CaptivePortal {
                label: "connect.rom.miui.com".into(),
                remote,
                status: 302,
                location: Some("http://login.jlu.edu.cn/".into()),
            }],
            &[TargetOutcome::TcpOk {
                label: "223.5.5.5:443".into(),
                remote,
                rtt_ms: 20,
            }],
            source,
        );
        assert_eq!(portal.state, ProbeState::Warning);
        assert_eq!(portal.summary, "需校园网认证（被网关拦截）");

        let dns_fail = summarize_v4(
            &[TargetOutcome::DnsFailed {
                label: "connect.rom.miui.com".into(),
            }],
            &[TargetOutcome::TcpOk {
                label: "223.5.5.5:443".into(),
                remote,
                rtt_ms: 9,
            }],
            source,
        );
        assert_eq!(dns_fail.state, ProbeState::Failed);
        assert_eq!(dns_fail.summary, "DNS 无法解析");
        assert!(dns_fail.detail.contains("223.5.5.5:443"));

        let tcp_fallback = summarize_v4(
            &[TargetOutcome::TcpFailed {
                label: "connect.rom.miui.com".into(),
            }],
            &[TargetOutcome::TcpOk {
                label: "223.5.5.5:443".into(),
                remote,
                rtt_ms: 19,
            }],
            source,
        );
        assert_eq!(tcp_fallback.state, ProbeState::Ok);
        assert_eq!(tcp_fallback.summary, "可用 · 19 ms");

        let all_fail = summarize_v4(
            &[TargetOutcome::TcpFailed {
                label: "connect.rom.miui.com".into(),
            }],
            &[TargetOutcome::TcpFailed {
                label: "223.5.5.5:443".into(),
            }],
            source,
        );
        assert_eq!(all_fail.state, ProbeState::Failed);
        assert_eq!(all_fail.summary, "外网不可达");
    }

    #[test]
    fn ipv6_probe_handles_disabled_missing_and_link_local_states() {
        let adapter_no_v6 = sample_adapter(vec![]);
        let disabled = internet_probe(Family::V6, Some(&adapter_no_v6), true);
        assert_eq!(disabled.state, ProbeState::Disabled);
        assert_eq!(disabled.summary, "已禁用 IPv6");

        let no_addr = internet_probe(Family::V6, Some(&adapter_no_v6), false);
        assert_eq!(no_addr.state, ProbeState::Warning);
        assert_eq!(no_addr.summary, "无 IPv6 地址");

        let link_local = sample_adapter(vec!["fe80::1".parse().unwrap()]);
        let only_ll = internet_probe(Family::V6, Some(&link_local), false);
        assert_eq!(only_ll.state, ProbeState::Warning);
        assert_eq!(only_ll.summary, "仅链路本地地址");

        let missing_nic = internet_probe(Family::V4, None, false);
        assert_eq!(missing_nic.state, ProbeState::Failed);
        assert_eq!(missing_nic.summary, "无可用网卡");

        assert_eq!(
            first_global_ipv6(&[
                "fe80::1".parse().unwrap(),
                "fc00::1".parse().unwrap(),
                "2001:da8::1".parse().unwrap(),
            ]),
            Some("2001:da8::1".parse().unwrap())
        );
    }

    #[test]
    fn campus_probe_summary_separates_ok_tcp_fail_and_dns_fail() {
        let ok = summarize_campus(&[
            TargetOutcome::DnsFailed {
                label: "login.jlu.edu.cn:80".into(),
            },
            TargetOutcome::TcpOk {
                label: "10.100.61.3:80".into(),
                remote: IpAddr::V4(Ipv4Addr::new(10, 100, 61, 3)),
                rtt_ms: 4,
            },
        ]);
        assert_eq!(ok.state, ProbeState::Ok);
        assert_eq!(ok.summary, "可达 · 4 ms");

        let tcp_fail = summarize_campus(&[TargetOutcome::TcpFailed {
            label: "10.100.61.3:80".into(),
        }]);
        assert_eq!(tcp_fail.state, ProbeState::Failed);
        assert_eq!(tcp_fail.summary, "校内不可达");

        let dns_fail = summarize_campus(&[TargetOutcome::DnsFailed {
            label: "login.jlu.edu.cn:80".into(),
        }]);
        assert_eq!(dns_fail.state, ProbeState::Failed);
        assert_eq!(dns_fail.summary, "DNS 无法解析");
    }

    #[test]
    fn loopback_http_probe_detects_204_and_302_over_real_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for response in [
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 302 Found\r\nLocation: http://login.jlu.edu.cn/portal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                stream.write_all(response.as_bytes()).unwrap();
            }
        });

        let ok = send_http_probe("127.0.0.1", addr, "/generate_204", None, None, true);
        assert!(matches!(ok, TargetOutcome::HttpOk { status: 204, .. }));

        let portal = send_http_probe("127.0.0.1", addr, "/generate_204", None, None, true);
        assert!(matches!(
            portal,
            TargetOutcome::CaptivePortal { status: 302, .. }
        ));
        handle.join().unwrap();
    }
}
