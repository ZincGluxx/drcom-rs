//! Durable, per-interface network changes. The OS backend reads **persistent**
//! settings separately from the address assigned by DHCP. Only this module
//! decides which backup to replace, when to request elevation and when an
//! operation can be marked complete. No credentials are part of the format.
use crate::{adapter::AdapterInfo, preferences, static_ipv4::Configuration};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(any(windows, test))]
mod windows;
#[cfg(target_os = "linux")]
use linux as native;
#[cfg(target_os = "macos")]
use macos as native;
#[cfg(windows)]
use windows as native;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod native {
    use super::*;
    const UNSUPPORTED: &str = "此平台不支持网络修改和恢复";
    pub(super) struct Platform;
    pub(super) fn identify(_: &AdapterInfo) -> Result<Target, String> {
        Err(UNSUPPORTED.into())
    }
    impl Backend for Platform {
        fn read(&self, _: &Target) -> Result<Snapshot, String> {
            Err(UNSUPPORTED.into())
        }
        fn write(&self, _: &Target, _: &Snapshot, _: &Snapshot) -> Result<(), String> {
            Err(UNSUPPORTED.into())
        }
        fn verify_active(&self, _: &Target, _: &Snapshot) -> Result<(), String> {
            Err(UNSUPPORTED.into())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreMode {
    Previous,
    Automatic,
    Ipv6,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
    // Windows GUID or BSD/Linux interface, plus the captured MAC. Never
    // substitute an interface just because it has the original display name.
    device: String,
    mac: u64,
    profile: String,
}

/// A preview is valid only for this persistent profile and its original settings.
/// Keep this in memory, never accept identity or baseline fields from IPC.
pub struct TargetIdentity {
    target: Target,
    before: Snapshot,
    backup: Option<Backup>,
}

impl TargetIdentity {
    pub fn description(&self) -> String {
        if self.target.device == self.target.profile {
            self.target.device.clone()
        } else {
            format!("{} · {}", self.target.device, self.target.profile)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct V4 {
    dhcp: bool,
    addresses: Vec<(Ipv4Addr, u8)>,
    gateways: Vec<(Ipv4Addr, u32)>,
    manual_dns: bool,
    dns: Vec<IpAddr>,
}

impl V4 {
    fn automatic() -> Self {
        Self {
            dhcp: true,
            addresses: vec![],
            gateways: vec![],
            manual_dns: false,
            dns: vec![],
        }
    }

    fn edit(&self, config: &Configuration) -> Self {
        let mut next = self.clone();
        next.dhcp = false;
        next.addresses = vec![(config.address, u32::from(config.mask).leading_ones() as u8)];
        next.gateways = vec![(config.gateway, 1)];
        if let Some(dns) = config.dns {
            next.manual_dns = true;
            next.dns = vec![dns.into()];
        }
        next
    }

    fn describe(&self) -> String {
        let mode = if self.dhcp { "DHCP" } else { "静态" };
        let ip = self
            .addresses
            .iter()
            .map(|(a, p)| format!("{a}/{p}"))
            .collect::<Vec<_>>()
            .join(", ");
        let gw = self
            .gateways
            .iter()
            .map(|(a, _)| a.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let dns = self
            .dns
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{mode} {ip}  网关 {}  DNS {}{}",
            if gw.is_empty() { "自动或无" } else { &gw },
            if self.manual_dns { "" } else { "自动 " },
            dns
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum V6Mode {
    Disabled,
    Enabled,
    Automatic,
    Manual,
    LinkLocal,
    Dhcp,
    Ignore,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct V6 {
    mode: V6Mode,
    addresses: Vec<(Ipv6Addr, u8)>,
    gateway: Option<Ipv6Addr>,
    dns: Vec<Ipv6Addr>,
    manual_dns: bool,
}
impl V6 {
    fn bare(mode: V6Mode) -> Self {
        Self {
            mode,
            addresses: vec![],
            gateway: None,
            dns: vec![],
            manual_dns: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Snapshot {
    v4: V4,
    v6: V6,
}

impl Snapshot {
    fn validate(&self) -> Result<(), String> {
        if (!self.v4.dhcp && self.v4.addresses.is_empty())
            || self
                .v4
                .addresses
                .iter()
                .any(|(_, prefix)| !(1..=32).contains(prefix))
            || self
                .v6
                .addresses
                .iter()
                .any(|(_, prefix)| !(1..=128).contains(prefix))
            || (self.v6.mode == V6Mode::Manual && self.v6.addresses.is_empty())
        {
            Err("未能完整读取持久网络配置，已取消操作".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Backup {
    schema: u8,
    target: Target,
    captured_unix: u64,
    before: Snapshot,
    // When undo itself is interrupted, the original restore destination
    // differs from the settings that were present at the start of this try.
    applying_from: Option<Snapshot>,
    requested: Snapshot,
    observed: Option<Snapshot>,
    original_ipv6: Option<V6>,
    pending: bool,
}

impl Backup {
    fn can_undo(&self, current: &Snapshot) -> bool {
        if self.pending && current == &self.before {
            return true;
        }
        if let Some(last) = &self.observed {
            return current == last;
        }
        if !self.pending {
            return false;
        }
        let Some(from) = &self.applying_from else {
            return false;
        };
        // A crash can occur between writing the address and the DNS list.
        // Only accept known states, including an untouched authorization prompt.
        if current == from || current == &self.requested {
            return true;
        }
        let mut address_only = self.requested.clone();
        address_only.v4.dns.clone_from(&from.v4.dns);
        address_only.v4.manual_dns = from.v4.manual_dns;
        current == &address_only
    }
}

impl Target {
    fn file(&self, dir: &Path) -> PathBuf {
        // File keys contain no path separators. Equality is verified on load
        // as well, so a damaged file cannot redirect an operation.
        // A fixed-width opaque key keeps long service names and the physical
        // address out of the directory listing. This is only an index.
        // Fixed FNV-1a parameters ensure the same filename across upgrades.
        let key = self
            .mac
            .to_be_bytes()
            .into_iter()
            .chain(self.device.bytes())
            .chain([0])
            .chain(self.profile.bytes())
            .fold(0xcbf29ce484222325_u64, |h, b| {
                (h ^ b as u64).wrapping_mul(0x100000001b3)
            });
        dir.join(format!("{key:016x}.backup"))
    }
}

fn directory() -> Result<PathBuf, String> {
    preferences::data_directory()
        .map(|p| p.join("network-backups"))
        .map_err(|e| e.to_string())
}

fn load(path: &Path) -> Result<Option<Backup>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("无法读取网络备份：{e}")),
    };
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err("网络备份文件异常".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let bytes = preferences::crypt(&bytes, false).map_err(|_| "无法解密当前用户的网络备份")?;
    let backup: Backup = serde_json::from_slice(&bytes).map_err(|_| "网络备份损坏，未修改网络")?;
    if backup.schema != 1
        || backup.target.mac == 0
        || backup.target.device.is_empty()
        || backup.target.profile.is_empty()
        || backup.target.file(path.parent().ok_or("无效备份路径")?) != path
    {
        return Err("网络备份版本或网卡身份不匹配".into());
    }
    backup.before.validate()?;
    backup.requested.validate()?;
    if let Some(observed) = &backup.observed {
        observed.validate()?;
    }
    if let Some(from) = &backup.applying_from {
        from.validate()?;
    }
    Ok(Some(backup))
}

fn store(path: &Path, record: &Backup) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let bytes = preferences::crypt(&bytes, true).map_err(|_| "无法加密网络备份，已停止写入")?;
    preferences::atomic_write(path, &bytes).map_err(|e| format!("无法保存网络恢复记录：{e}"))
}

fn records(dir: &Path) -> Result<Vec<Backup>, String> {
    let mut all = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(all),
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|x| x == "backup")
            && let Some(record) = load(&path)?
        {
            all.push(record);
        }
    }
    Ok(all)
}

/// An unreadable journal also requires the user's attention.
pub fn has_pending() -> bool {
    directory()
        .and_then(|dir| records(&dir))
        .map_or(true, |entries| entries.iter().any(|r| r.pending))
}

trait Backend {
    fn read(&self, target: &Target) -> Result<Snapshot, String>;
    fn write(&self, target: &Target, old: &Snapshot, new: &Snapshot) -> Result<(), String>;
    fn verify_active(&self, target: &Target, new: &Snapshot) -> Result<(), String>;
}

enum Change<'a> {
    Static(&'a Configuration),
    Toggle(bool),
    Restore(RestoreMode),
}

// Closing a file may not release a Unix lock immediately when another
// descriptor still refers to the same open file description (e.g. during
// concurrent process creation). Explicitly unlock on every return path.
struct JournalLock(fs::File);

impl JournalLock {
    fn acquire(dir: &Path) -> Result<Self, String> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(false)
            .create(true)
            .open(dir.join(".lock"))
            .map_err(|e| e.to_string())?;
        file.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => "另一个进程正在修改网络配置".to_owned(),
            fs::TryLockError::Error(e) => format!("无法锁定网络备份目录：{e}"),
        })?;
        Ok(Self(file))
    }
}

impl Drop for JournalLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn transaction(
    platform: &impl Backend,
    dir: &Path,
    target: Target,
    operation: Change<'_>,
) -> Result<bool, String> {
    checked_transaction(platform, dir, target, operation, None)
}

fn checked_transaction(
    platform: &impl Backend,
    dir: &Path,
    target: Target,
    operation: Change<'_>,
    expected: Option<&TargetIdentity>,
) -> Result<bool, String> {
    if expected.is_some_and(|e| e.target != target) {
        return Err("网卡或网络连接已变化，请重新确认".into());
    }
    if target.mac == 0
        || target.mac > 0xffff_ffff_ffff
        || target.device.is_empty()
        || target.profile.is_empty()
    {
        return Err("无法核对物理网卡和网络配置文件".into());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("无法建立网络备份目录：{e}"))?;
    if fs::symlink_metadata(dir)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("备份目录不能是符号链接".into());
    }
    let _guard = JournalLock::acquire(dir)?;
    let file = target.file(dir);
    let previous = load(&file)?;
    let prior = previous.as_ref();
    if prior.is_some_and(|r| r.target != target) {
        return Err("目标物理网卡或网络配置文件已变化".into());
    }
    let undo = matches!(operation, Change::Restore(RestoreMode::Previous));
    let interrupted = prior.is_some_and(|r| r.pending);
    if interrupted && !undo {
        return Err("上次操作未完成，请先恢复修改前的配置".into());
    }
    let old = platform.read(&target)?;
    old.validate()?;
    if expected.is_some_and(|e| e.before != old || e.backup != previous) {
        return Err("网络设置或恢复记录已变化，请重新预览后确认".into());
    }
    let mut requested = old.clone();
    let mut original_ipv6 = prior.and_then(|r| r.original_ipv6.clone());
    let mut restoring_ipv6 = false;
    match operation {
        Change::Static(config) => requested.v4 = old.v4.edit(config),
        Change::Restore(RestoreMode::Automatic) => requested.v4 = V4::automatic(),
        Change::Restore(RestoreMode::Previous) => {
            let previous = prior.ok_or("没有此网卡和网络配置的备份")?;
            if !previous.can_undo(&old) {
                return Err("系统网络设置已在其他位置更改，已停止恢复，原备份仍保留".into());
            }
            requested = previous.before.clone();
            if requested.v6.mode == V6Mode::Disabled && old.v6.mode != V6Mode::Disabled {
                original_ipv6 = Some(old.v6.clone());
            }
            restoring_ipv6 = original_ipv6.as_ref() == Some(&requested.v6);
        }
        Change::Toggle(true) => {
            if old.v6.mode != V6Mode::Disabled {
                original_ipv6 = Some(old.v6.clone());
                requested.v6 = V6::bare(V6Mode::Disabled);
            }
        }
        Change::Toggle(false) | Change::Restore(RestoreMode::Ipv6) => {
            if old.v6.mode != V6Mode::Disabled
                || prior
                    .and_then(|p| p.observed.as_ref())
                    .is_some_and(|last| last.v6 != old.v6)
            {
                return Err("IPv6 状态已变化，请在系统设置中核对".into());
            }
            requested.v6 = original_ipv6
                .clone()
                .ok_or("未保存此网卡禁用 IPv6 前的配置，未擅自改为自动模式")?;
            restoring_ipv6 = true;
        }
    }
    requested.validate()?;
    if old == requested && !interrupted {
        platform.verify_active(&target, &requested)?;
        return Ok(requested.v6.mode == V6Mode::Disabled);
    }
    let mut record = Backup {
        schema: 1,
        target: target.clone(),
        captured_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        before: if undo { requested.clone() } else { old.clone() },
        applying_from: Some(old.clone()),
        requested: requested.clone(),
        observed: None,
        original_ipv6,
        pending: true,
    };
    store(&file, &record)?;
    let written = if old != requested {
        platform.write(&target, &old, &requested)
    } else {
        Ok(())
    };
    let readback = platform
        .read(&target)
        .map_err(|e| format!("无法复核写入结果，已保留恢复记录：{e}"))?;
    readback.validate()?;
    record.observed = Some(readback.clone());
    record.applying_from = None;
    if let Err(reason) = written {
        if readback == old && !interrupted {
            // An authorization refusal must not destroy a usable older backup.
            if let Some(previous) = prior {
                store(&file, previous)?;
            } else {
                record.pending = false;
                store(&file, &record)?;
            }
            return Err(format!("未修改网络配置：{reason}"));
        }
        store(&file, &record)?;
        return Err(format!(
            "网络配置可能仅部分应用：{reason}。实际 {}，IPv6 {:?}。请恢复修改前的配置",
            readback.v4.describe(),
            readback.v6.mode
        ));
    }
    if readback != requested {
        store(&file, &record)?;
        return Err(format!(
            "写入后配置不一致，已保留恢复记录。实际 {}，IPv6 {:?}",
            readback.v4.describe(),
            readback.v6.mode
        ));
    }
    if let Err(reason) = platform.verify_active(&target, &requested) {
        store(&file, &record)?;
        return Err(format!(
            "配置已保存，但网卡尚未正常激活，可恢复修改前的配置：{reason}"
        ));
    }
    record.pending = false;
    if restoring_ipv6 {
        record.original_ipv6 = None;
    }
    store(&file, &record)?;
    Ok(readback.v6.mode == V6Mode::Disabled)
}

pub fn preview(adapter: &AdapterInfo, config: &Configuration) -> Result<String, String> {
    preview_with_target(adapter, config).map(|(summary, _)| summary)
}

/// Preview a static IPv4 change and retain the exact persistent target for a
/// later confirmation. The returned identity must be supplied to the apply
/// operation so an interface/profile switch is rejected.
pub fn preview_with_target(
    adapter: &AdapterInfo,
    config: &Configuration,
) -> Result<(String, TargetIdentity), String> {
    let identity = target_for(adapter)?;
    let current = &identity.before;
    Ok((
        format!(
            "{} · {}\n当前 {}\n应用后 {}",
            adapter.friendly_name,
            identity.description(),
            current.v4.describe(),
            current.v4.edit(config).describe()
        ),
        identity,
    ))
}

fn capture(platform: &impl Backend, dir: &Path, target: Target) -> Result<TargetIdentity, String> {
    let before = platform.read(&target)?;
    before.validate()?;
    let backup = load(&target.file(dir))?;
    Ok(TargetIdentity {
        target,
        before,
        backup,
    })
}

pub fn target_for(adapter: &AdapterInfo) -> Result<TargetIdentity, String> {
    capture(&native::Platform, &directory()?, native::identify(adapter)?)
}

pub(crate) fn apply_static(adapter: &AdapterInfo, config: &Configuration) -> Result<(), String> {
    transaction(
        &native::Platform,
        &directory()?,
        native::identify(adapter)?,
        Change::Static(config),
    )
    .map(|_| ())
}

pub fn apply_static_with_target(
    adapter: &AdapterInfo,
    config: &Configuration,
    expected: &TargetIdentity,
) -> Result<(), String> {
    checked_transaction(
        &native::Platform,
        &directory()?,
        native::identify(adapter)?,
        Change::Static(config),
        Some(expected),
    )
    .map(|_| ())
}
pub(crate) fn toggle_ipv6(adapter: &AdapterInfo, disable: bool) -> Result<(), String> {
    transaction(
        &native::Platform,
        &directory()?,
        native::identify(adapter)?,
        Change::Toggle(disable),
    )
    .map(|_| ())
}

pub fn toggle_ipv6_with_target(
    adapter: &AdapterInfo,
    disable: bool,
    expected: &TargetIdentity,
) -> Result<(), String> {
    checked_transaction(
        &native::Platform,
        &directory()?,
        native::identify(adapter)?,
        Change::Toggle(disable),
        Some(expected),
    )
    .map(|_| ())
}

/// A missing runtime IPv4 must not make the original profile inaccessible.
/// Without a selected adapter, refuse to guess among several backups.
pub fn restore(adapter: Option<&AdapterInfo>, mode: RestoreMode) -> Result<(), String> {
    restore_for(adapter, None, mode).map(|_| ())
}

fn same_id(left: &str, right: &str) -> bool {
    left == right || (cfg!(windows) && left.eq_ignore_ascii_case(right))
}

fn recoverable_target(
    dir: &Path,
    pinned_id: Option<&str>,
    mode: RestoreMode,
) -> Result<Target, String> {
    if pinned_id.is_none() && mode == RestoreMode::Automatic {
        return Err("请先指定要恢复 DHCP 和自动 DNS 的物理网卡".into());
    }
    let mut all = records(dir)?;
    all.retain(|r| pinned_id.is_none_or(|id| same_id(id, &r.target.device)));
    if mode == RestoreMode::Previous && all.iter().any(|r| r.pending) {
        all.retain(|r| r.pending);
    }
    if let [record] = all.as_slice() {
        Ok(record.target.clone())
    } else {
        Err("请明确选择要恢复的物理网卡及网络连接".into())
    }
}

/// Constrain recovery to the user's pinned adapter even if its address is no
/// longer available. The result reports the verified IPv6-disabled state.
pub fn restore_for(
    adapter: Option<&AdapterInfo>,
    pinned_id: Option<&str>,
    mode: RestoreMode,
) -> Result<bool, String> {
    let dir = directory()?;
    let target = resolve_restore(&dir, adapter, pinned_id, mode)?;
    transaction(&native::Platform, &dir, target, Change::Restore(mode))
}

fn resolve_restore(
    dir: &Path,
    adapter: Option<&AdapterInfo>,
    pinned_id: Option<&str>,
    mode: RestoreMode,
) -> Result<Target, String> {
    if let Some(adapter) = adapter {
        if pinned_id.is_some_and(|id| !same_id(id, &adapter.stable_id)) {
            return Err("已选择的网卡发生变化，请重新确认恢复目标".into());
        }
        native::identify(adapter)
    } else {
        recoverable_target(dir, pinned_id, mode)
    }
}

pub fn restore_target(
    adapter: Option<&AdapterInfo>,
    pinned_id: Option<&str>,
    mode: RestoreMode,
) -> Result<TargetIdentity, String> {
    let dir = directory()?;
    capture(
        &native::Platform,
        &dir,
        resolve_restore(&dir, adapter, pinned_id, mode)?,
    )
}

pub fn restore_for_target(
    adapter: Option<&AdapterInfo>,
    pinned_id: Option<&str>,
    mode: RestoreMode,
    expected: &TargetIdentity,
) -> Result<bool, String> {
    let dir = directory()?;
    let target = resolve_restore(&dir, adapter, pinned_id, mode)?;
    checked_transaction(
        &native::Platform,
        &dir,
        target,
        Change::Restore(mode),
        Some(expected),
    )
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn verify_address(target: &Target, new: &Snapshot) -> Result<(), String> {
    for attempt in 0..8 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        let entries = crate::adapter::list();
        let available = |addr: Option<Ipv4Addr>| {
            entries.iter().any(|a| {
                a.mac == target.mac
                    && same_id(&a.stable_id, &target.device)
                    && addr.is_none_or(|ip| a.ipv4 == ip)
            })
        };
        if (new.v4.dhcp && available(None))
            || (!new.v4.dhcp && new.v4.addresses.iter().all(|(ip, _)| available(Some(*ip))))
        {
            return Ok(());
        }
    }
    Err("未检测到预期的可用 IPv4 地址".into())
}

#[cfg(test)]
mod tests;
