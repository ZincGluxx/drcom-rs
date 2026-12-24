//! Per-user preferences. Windows retains its DPAPI blob; macOS/Linux keep only
//! non-sensitive settings on disk and passwords in Keychain/Secret Service.
//! There is deliberately no plaintext or in-memory-keyring fallback.
mod paths;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
mod secure;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
mod unix_autostart;
use crate::self_service::BalanceRecord;
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

/// An applied seed, never a wallpaper path or the source image.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorSource {
    #[default]
    Theme,
    Wallpaper,
    Custom,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Appearance {
    pub source: ColorSource,
    pub rgb: [u8; 3],
    #[serde(default)]
    pub reduced_motion: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            source: ColorSource::Theme,
            rgb: [0x25, 0x63, 0xeb],
            reduced_motion: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub username: String,
    pub password: String,
    /// Prevents a password in `drcom.ini` from being silently copied back into
    /// the form after the user explicitly cleared this application's password.
    #[serde(default)]
    pub password_cleared: bool,
    pub auto_login: bool,
    pub auto_reconnect: bool,
    /// Close to the notification area, independently of post-login hiding.
    pub minimize_to_tray: bool,
    /// Open the campus portal notice URL in the system browser after login
    /// succeeds (`http://login.jlu.edu.cn/notice.php?id=<account>`).
    #[serde(default)]
    pub open_portal_on_login: bool,
    /// Disable IPv6 on the active campus network adapter (default OFF).
    #[serde(default)]
    pub disable_ipv6: bool,
    /// Imported campus self-service balance record.
    #[serde(default)]
    pub balance: Option<BalanceRecord>,
    /// Registered MAC address imported from the campus self-service portal.
    #[serde(default)]
    pub registered_mac: Option<String>,
    /// Account that owns imported balance and registered-MAC metadata.
    /// `None` preserves v1 metadata whose account could not be established.
    #[serde(default)]
    pub profile_owner: Option<String>,
    /// Local display timestamp of the last accepted profile import.
    /// This is display metadata only and never contains credentials.
    #[serde(default)]
    pub imported_at: Option<String>,
    /// Consent is separate from the legacy portal-on-login preference.
    pub portal_consent: bool,
    /// Missing on older clients, where both behaviors shared one option.
    pub hide_after_login: Option<bool>,
    pub theme: String,
    pub appearance: Appearance,
    pub adapter_id: Option<String>,
}

#[cfg(test)]
#[test]
fn legacy_preferences_and_colour_metadata_round_trip() {
    let mut prefs: Preferences = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
    assert_eq!(prefs.appearance, Appearance::default());
    prefs.appearance = Appearance {
        source: ColorSource::Wallpaper,
        rgb: [180, 21, 94],
        reduced_motion: true,
    };
    let result: Preferences = serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
    assert_eq!(result.appearance, prefs.appearance);
    assert_eq!(result.theme, "dark");
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            username: String::new(),
            password: String::new(),
            password_cleared: false,
            auto_login: false,
            auto_reconnect: true,
            minimize_to_tray: true,
            open_portal_on_login: false,
            disable_ipv6: false,
            balance: None,
            registered_mac: None,
            profile_owner: None,
            imported_at: None,
            portal_consent: false,
            hide_after_login: None,
            theme: "auto".into(),
            appearance: Appearance::default(),
            adapter_id: None,
        }
    }
}

/// User-owned settings/log directory: `%LOCALAPPDATA%\\DrComCampusRust`,
/// `~/Library/Application Support/DrComCampusRust`, or
/// `$XDG_CONFIG_HOME/DrComCampusRust` (default `~/.config/DrComCampusRust`).
/// Environment paths must be absolute; no file is created by this lookup.
pub fn data_directory() -> io::Result<PathBuf> {
    paths::data_directory()
}

pub(crate) fn user_config_directories() -> Vec<PathBuf> {
    paths::config_directories()
}

pub fn path() -> io::Result<PathBuf> {
    Ok(data_directory()?.join("preferences.dat"))
}

#[cfg(windows)]
pub fn load(path: &Path) -> io::Result<Preferences> {
    match std::fs::read(path) {
        Ok(bytes) => decode_windows_preferences(&bytes).map(|(_, prefs)| prefs),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Preferences::default()),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub fn save(path: &Path, prefs: &Preferences) -> io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|_| io::Error::other("配置存储锁不可用"))?;
    save_unlocked(path, prefs)
}

#[cfg(windows)]
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(windows)]
fn save_unlocked(path: &Path, prefs: &Preferences) -> io::Result<()> {
    if prefs.password_cleared && (!prefs.password.is_empty() || prefs.auto_login) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "清除密码时不能同时保存密码或开启自动登录",
        ));
    }
    let legacy = match std::fs::read(path) {
        Ok(bytes) => (decode_windows_preferences(&bytes)?.0 == 1).then_some(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut value = serde_json::to_value(prefs).map_err(io::Error::other)?;
    value["format_version"] = 2.into();
    let bytes = crypt(&serde_json::to_vec(&value).map_err(io::Error::other)?, true)?;
    if prefs.password_cleared {
        // Commit the backup first. A failure must leave the primary intact and
        // report an incomplete clear. Never roll a scrubbed backup back to a
        // password-bearing copy, even if the primary replacement then fails.
        clear_windows_backup(path, legacy.as_deref()).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("无法清理旧版偏好备份：{}", error.kind()),
            )
        })?;
    } else if let Some(legacy) = legacy {
        backup_v1(path, &legacy)?;
    }
    atomic_write(path, &bytes)
}

#[cfg(windows)]
fn windows_document(bytes: &[u8]) -> io::Result<(u32, serde_json::Value)> {
    let value: serde_json::Value =
        serde_json::from_slice(&crypt(bytes, false)?).map_err(io::Error::other)?;
    if !value.is_object() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "偏好文件格式无效",
        ));
    }
    let version = match value.get("format_version") {
        None => 1,
        Some(v) if v == 1 => 1,
        Some(v) if v == 2 => 2,
        _ => return Err(io::Error::other("不支持此版本的偏好文件")),
    };
    Ok((version, value))
}

#[cfg(windows)]
fn decode_windows_preferences(bytes: &[u8]) -> io::Result<(u32, Preferences)> {
    let (version, value) = windows_document(bytes)?;
    Ok((
        version,
        serde_json::from_value(value).map_err(io::Error::other)?,
    ))
}

/// Keep the original migration snapshot, including any unrecognized metadata.
/// On a first-write clear, never copy a credential-bearing v1 blob to disk.
#[cfg(windows)]
fn clear_windows_backup(path: &Path, legacy: Option<&[u8]>) -> io::Result<()> {
    let backup = path.with_extension("v1.bak");
    let mut document = match std::fs::read(&backup) {
        Ok(bytes) => {
            let (_, value) = windows_document(&bytes)?;
            if value["password"] == ""
                && value["password_cleared"] == true
                && value["auto_login"] == false
            {
                return Ok(());
            }
            value
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => match legacy {
            Some(bytes) => windows_document(bytes)?.1,
            None => return Ok(()),
        },
        Err(e) => return Err(e),
    };
    document["password"] = "".into();
    document["password_cleared"] = true.into();
    document["auto_login"] = false.into();
    let protected = crypt(
        &serde_json::to_vec(&document).map_err(io::Error::other)?,
        true,
    )?;
    atomic_write(&backup, &protected)
}

/// Copy only a protected Windows blob or password-free Unix metadata. Defer
/// migration to the first successful save so read-only starts never edit files.
fn backup_v1(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let backup = path.with_extension("v1.bak");
    if !backup.try_exists()? {
        atomic_write(&backup, bytes)?;
    }
    Ok(())
}

/// Apply ordinary settings without opening, replacing or deleting a keyring entry.
#[derive(Default)]
pub struct MetadataUpdate {
    pub disable_ipv6: Option<bool>,
    pub balance: Option<BalanceRecord>,
    pub registered_mac: Option<String>,
    /// Required on imports and reminders. Only an import supplies a timestamp.
    pub profile_owner: Option<String>,
    pub imported_at: Option<String>,
    pub portal_consent: Option<bool>,
    pub hide_after_login: Option<bool>,
    pub theme: Option<String>,
    pub appearance: Option<Appearance>,
    pub adapter_id: Option<Option<String>>,
    pub auto_login: Option<bool>,
    pub auto_reconnect: Option<bool>,
    pub minimize_to_tray: Option<bool>,
    pub open_portal_on_login: Option<bool>,
}

impl MetadataUpdate {
    /// Shared by DPAPI and Unix storage. Reject a delayed reminder before it
    /// can overwrite a more recent import or change the owner.
    fn apply(self, prefs: &mut Preferences) -> io::Result<()> {
        if self.balance.is_some() || self.registered_mac.is_some() {
            let owner = self.profile_owner.as_deref().unwrap_or_default().trim();
            if owner.is_empty() {
                return Err(io::Error::other("请先确认导入资料所属账号"));
            }
            if self.imported_at.is_none()
                && (!prefs.owns_profile(owner)
                    || !prefs
                        .balance
                        .as_ref()
                        .zip(self.balance.as_ref())
                        .is_some_and(|(old, new)| {
                            (old.base_balance, old.recorded_year, old.recorded_month)
                                == (new.base_balance, new.recorded_year, new.recorded_month)
                        }))
            {
                return Err(io::Error::other("余额记录已更新，请重新同步"));
            }
            if !prefs.owns_profile(owner) {
                prefs.clear_profile_metadata();
            }
            prefs.profile_owner = Some(owner.into());
            if self.imported_at.is_some() && self.balance.is_some() {
                prefs.imported_at = self.imported_at;
            }
            if self.balance.is_some() {
                prefs.balance = self.balance;
            }
            if self.registered_mac.is_some() {
                prefs.registered_mac = self.registered_mac;
            }
        }
        if let Some(enabled) = self.disable_ipv6 {
            prefs.disable_ipv6 = enabled;
        }
        if let Some(value) = self.hide_after_login {
            prefs.hide_after_login = Some(value);
        }
        if let Some(value) = self.portal_consent {
            prefs.portal_consent = value;
        }
        if let Some(value) = self.appearance {
            prefs.appearance = value;
        }
        if let Some(value) = self.theme {
            prefs.theme = value;
        }
        if let Some(value) = self.adapter_id {
            prefs.adapter_id = value;
        }
        if let Some(value) = self.auto_login {
            prefs.auto_login = value;
        }
        if let Some(value) = self.auto_reconnect {
            prefs.auto_reconnect = value;
        }
        if let Some(value) = self.minimize_to_tray {
            prefs.minimize_to_tray = value;
        }
        if let Some(value) = self.open_portal_on_login {
            prefs.open_portal_on_login = value;
        }
        Ok(())
    }
}

/// Merge only the fields supplied by an import, reminder or IPv6 operation.
pub fn update_metadata(path: &Path, update: MetadataUpdate) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return secure::update_metadata(path, update);
    #[cfg(windows)]
    {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|_| io::Error::other("配置存储锁不可用"))?;
        let mut prefs = load(path)?;
        update.apply(&mut prefs)?;
        save_unlocked(path, &prefs)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (path, update);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持安全凭据存储",
        ))
    }
}

impl Preferences {
    /// Returns true when metadata belongs to `account`. Comparison trims outer
    /// whitespace and preserves case, matching account-switch semantics.
    pub fn owns_profile(&self, account: &str) -> bool {
        crate::self_service::metadata_owned_by(self.profile_owner.as_deref(), account)
    }

    /// Drops account-bound metadata while leaving credentials and ordinary
    /// preferences untouched. Legacy unowned data is intentionally discarded
    /// only after an explicit account switch.
    pub fn clear_profile_metadata(&mut self) {
        self.balance = None;
        self.registered_mac = None;
        self.profile_owner = None;
        self.imported_at = None;
    }
}

/// Explicit recovery API: read settings without accessing a failed/locked Unix
/// keyring. The password is empty and auto-login is disabled. Callers must still
/// display the original `load` error; this must not masquerade as a full load.
pub fn load_non_sensitive(path: &Path) -> io::Result<Preferences> {
    #[cfg(windows)]
    let mut prefs = load(path)?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let mut prefs = secure::load_non_sensitive(path)?;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let mut prefs = Preferences::default();
    prefs.password.clear();
    prefs.auto_login = false;
    Ok(prefs)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn load(path: &Path) -> io::Result<Preferences> {
    secure::load(path)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn save(path: &Path, prefs: &Preferences) -> io::Result<()> {
    secure::save(path, prefs)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn load(_: &Path) -> io::Result<Preferences> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "当前平台不支持安全凭据存储",
    ))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn save(_: &Path, _: &Preferences) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "当前平台不支持安全凭据存储",
    ))
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        // Do not chmod arbitrary caller-owned parents (e.g. ~/.config or /tmp).
        // Newly created directories are private on Unix, like origin/linux.
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent)?;
    }
    let temporary = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(windows)]
pub(crate) fn crypt(bytes: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(io::Error::other)?,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input remains alive for the synchronous call; DPAPI owns output.
    let success = unsafe {
        if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful DPAPI call returns cbData readable bytes and LocalFree storage.
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData as *mut _);
    }
    Ok(result)
}

#[cfg(windows)]
pub(crate) fn replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub(crate) fn replace(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(windows)]
pub mod autostart {
    use std::io;
    use windows_sys::Win32::System::Registry::*;
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }
    fn key() -> Vec<u16> {
        wide(r"Software\Microsoft\Windows\CurrentVersion\Run")
    }
    fn name() -> Vec<u16> {
        wide("DrComCampusRust")
    }
    /// The autostart entry starts in the notification area: signing in at boot
    /// should not throw a window in the user's face, and a window is the most
    /// expensive thing this process can hold.
    fn command_for(exe: &std::path::Path) -> String {
        format!("\"{}\" --tray", exe.display())
    }
    /// Entries written by older versions have no --tray flag, and they still count
    /// as "autostart is on" — otherwise the checkbox would silently flip off for
    /// everyone who had it enabled before the flag existed.
    fn legacy_command_for(exe: &std::path::Path) -> String {
        format!("\"{}\"", exe.display())
    }
    fn command() -> io::Result<String> {
        Ok(command_for(&std::env::current_exe()?))
    }
    pub fn enabled() -> io::Result<bool> {
        const ERROR_FILE_NOT_FOUND: u32 = 2;
        const ERROR_MORE_DATA: u32 = 234;
        let key_w = key();
        let name_w = name();
        let mut stack = [0u16; 512];
        let mut size = (stack.len() * 2) as u32;
        let mut code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key_w.as_ptr(),
                name_w.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                stack.as_mut_ptr().cast(),
                &mut size,
            )
        };
        let stored = if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        } else if code == ERROR_MORE_DATA {
            let mut heap = vec![0u16; (size as usize).div_ceil(2)];
            size = (heap.len() * 2) as u32;
            code = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key_w.as_ptr(),
                    name_w.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    heap.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if code == ERROR_FILE_NOT_FOUND {
                return Ok(false);
            }
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let end = heap.iter().position(|v| *v == 0).unwrap_or(heap.len());
            String::from_utf16_lossy(&heap[..end])
        } else if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        } else {
            let end = stack.iter().position(|v| *v == 0).unwrap_or(stack.len());
            String::from_utf16_lossy(&stack[..end])
        };
        let exe = std::env::current_exe()?;
        Ok(stored.eq_ignore_ascii_case(&command_for(&exe))
            || stored.eq_ignore_ascii_case(&legacy_command_for(&exe)))
    }
    pub fn set(enabled: bool) -> io::Result<()> {
        let code = if enabled {
            let value = wide(&command()?);
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key().as_ptr(),
                    name().as_ptr(),
                    REG_SZ,
                    value.as_ptr().cast(),
                    (value.len() * 2) as u32,
                )
            }
        } else {
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key().as_ptr(), name().as_ptr()) }
        };
        if code == 0 || (!enabled && code == 2) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod autostart {
    pub use super::unix_autostart::{enabled, set};
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub mod autostart {
    use std::io;
    pub fn enabled() -> io::Result<bool> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持开机启动",
        ))
    }
    pub fn set(_: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持开机启动",
        ))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn protected_roundtrip_and_tampering() {
        let secret = b"test-only password; unicode account";
        let encrypted = crypt(secret, true).unwrap();
        assert!(!encrypted.windows(secret.len()).any(|part| part == secret));
        assert_eq!(crypt(&encrypted, false).unwrap(), secret);
        assert!(crypt(b"not a DPAPI blob", false).is_err());
    }
    #[test]
    fn save_replaces_existing_preferences_without_plaintext() {
        let path =
            std::env::temp_dir().join(format!("drcom-prefs-test-{}.dat", std::process::id()));
        let prefs = Preferences {
            username: "test-user".into(),
            password: "test-secret".into(),
            password_cleared: false,
            auto_login: true,
            auto_reconnect: false,
            minimize_to_tray: false,
            open_portal_on_login: true,
            disable_ipv6: true,
            balance: Some(BalanceRecord {
                base_balance: 160,
                recorded_year: 2026,
                recorded_month: 3,
                zero_reminded: false,
            }),
            registered_mac: Some("AA:BB:CC:DD:EE:FF".into()),
            ..Default::default()
        };
        save(&path, &prefs).unwrap();
        assert!(load(&path).unwrap() == prefs);
        update_metadata(
            &path,
            MetadataUpdate {
                disable_ipv6: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            load(&path).unwrap()
                == Preferences {
                    disable_ipv6: false,
                    ..prefs
                }
        );
        save(&path, &Preferences::default()).unwrap();
        assert!(load(&path).unwrap() == Preferences::default());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn first_write_keeps_dpapi_protected_v1_backup() {
        let path = std::env::temp_dir().join(format!("drcom-v1-test-{}.dat", std::process::id()));
        let legacy = crypt(br#"{"username":"old","password":"old-secret"}"#, true).unwrap();
        atomic_write(&path, &legacy).unwrap();
        update_metadata(
            &path,
            MetadataUpdate {
                portal_consent: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        let prefs = load(&path).unwrap();
        assert_eq!(prefs.password, "old-secret");
        assert!(prefs.portal_consent);
        let backup = path.with_extension("v1.bak");
        assert_eq!(std::fs::read(&backup).unwrap(), legacy);
        assert_eq!(
            decode_windows_preferences(&std::fs::read(&path).unwrap())
                .unwrap()
                .0,
            2
        );
        std::fs::remove_file(backup).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    struct LegacyFiles {
        main: PathBuf,
        backup: PathBuf,
        legacy: serde_json::Value,
    }

    impl LegacyFiles {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "drcom-clear-v1-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&dir).unwrap();
            let main = dir.join("preferences.dat");
            let backup = main.with_extension("v1.bak");
            let legacy = serde_json::json!({
                "username": "test-account",
                "password": "test-legacy-password",
                "auto_login": true,
                "auto_reconnect": false,
                "registered_mac": "02:00:00:00:00:01",
                "unknown_option": {"enabled": true},
            });
            let blob = crypt(&serde_json::to_vec(&legacy).unwrap(), true).unwrap();
            atomic_write(&main, &blob).unwrap();
            Self {
                main,
                backup,
                legacy,
            }
        }

        fn clear(&self) -> io::Result<()> {
            let cleared = Preferences {
                password: String::new(),
                password_cleared: true,
                auto_login: false,
                ..load(&self.main)?
            };
            save(&self.main, &cleared)
        }

        fn assert_cleared(&self) {
            for path in [&self.main, &self.backup] {
                let restored = load(path).unwrap();
                assert!(restored.password.is_empty());
                assert!(restored.password_cleared);
                assert!(!restored.auto_login);
            }
            let (version, actual) =
                windows_document(&std::fs::read(&self.backup).unwrap()).unwrap();
            assert_eq!(version, 1);
            let mut expected = self.legacy.clone();
            expected["password"] = "".into();
            expected["password_cleared"] = true.into();
            expected["auto_login"] = false.into();
            assert_eq!(actual, expected);
        }
    }

    impl Drop for LegacyFiles {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.main);
            let _ = std::fs::remove_file(&self.backup);
            let _ = std::fs::remove_dir(self.main.parent().unwrap());
        }
    }

    #[test]
    fn first_write_clear_creates_only_a_scrubbed_legacy_backup() {
        let files = LegacyFiles::new();
        files.clear().unwrap();
        files.assert_cleared();
        assert_eq!(load(&files.main).unwrap().username, "test-account");
    }

    #[test]
    fn clear_after_metadata_migration_preserves_distinct_main_and_backup_settings() {
        let files = LegacyFiles::new();
        update_metadata(
            &files.main,
            MetadataUpdate {
                theme: Some("dark".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(load(&files.backup).unwrap().auto_login);
        files.clear().unwrap();
        files.assert_cleared();
        assert_eq!(load(&files.main).unwrap().theme, "dark");
        let clean = std::fs::read(&files.backup).unwrap();
        files.clear().unwrap();
        assert_eq!(std::fs::read(&files.backup).unwrap(), clean);
    }

    #[test]
    fn clear_scrubs_orphaned_backup_without_restoring_old_account() {
        let files = LegacyFiles::new();
        std::fs::rename(&files.main, &files.backup).unwrap();
        files.clear().unwrap();
        files.assert_cleared();
        assert!(load(&files.main).unwrap().username.is_empty());
    }

    #[test]
    fn failed_backup_replacement_is_reported_before_primary_is_changed() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let files = LegacyFiles::new();
        update_metadata(&files.main, MetadataUpdate::default()).unwrap();
        let main = std::fs::read(&files.main).unwrap();
        let backup = std::fs::read(&files.backup).unwrap();
        // Block atomic replacement, but allow the clearing operation to read.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&files.backup)
            .unwrap();
        assert!(files.clear().is_err());
        assert_eq!(std::fs::read(&files.main).unwrap(), main);
        assert_eq!(std::fs::read(&files.backup).unwrap(), backup);
        drop(lock);
        files.clear().unwrap();
        files.assert_cleared();
    }

    #[test]
    fn failed_primary_replacement_does_not_restore_a_scrubbed_secret() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let files = LegacyFiles::new();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&files.main)
            .unwrap();
        assert!(files.clear().is_err());
        assert!(!load(&files.main).unwrap().password.is_empty());
        let backup = load(&files.backup).unwrap();
        assert!(backup.password.is_empty() && backup.password_cleared && !backup.auto_login);
        drop(lock);
        files.clear().unwrap();
        files.assert_cleared();
    }

    #[test]
    fn invalid_backup_does_not_silently_complete_clear() {
        let files = LegacyFiles::new();
        atomic_write(&files.backup, b"not a DPAPI blob").unwrap();
        let before = std::fs::read(&files.main).unwrap();
        assert!(files.clear().is_err());
        assert_eq!(std::fs::read(&files.main).unwrap(), before);
        assert_eq!(std::fs::read(&files.backup).unwrap(), b"not a DPAPI blob");
    }

    #[test]
    fn a_file_written_before_the_tray_option_existed_still_loads() {
        // `#[serde(default)]` is what makes an upgrade safe: the field was added
        // after users already had encrypted files on disk, and dropping their
        // saved credentials over a new boolean would be unforgivable.
        assert!(Preferences::default().minimize_to_tray);
        assert!(!Preferences::default().open_portal_on_login);
        assert!(!Preferences::default().disable_ipv6);
        let older = serde_json::json!({
            "username": "someone",
            "password": "secret",
            "auto_login": true,
            "auto_reconnect": false,
        });
        let decoded: Preferences = serde_json::from_value(older).unwrap();
        assert_eq!(decoded.username, "someone");
        assert!(decoded.auto_login);
        assert!(decoded.minimize_to_tray, "the new option must default on");
        assert!(!decoded.password_cleared);
        assert!(!decoded.open_portal_on_login);
        assert!(!decoded.disable_ipv6);
        assert_eq!(decoded.balance, None);
        assert_eq!(decoded.registered_mac, None);
    }
}
