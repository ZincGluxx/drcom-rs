use serde::{Deserialize, Serialize};
use std::{fs, path::Path, process::Command};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    Setup,
    Portable,
    Deb,
    Rpm,
    TarGz,
    Dmg,
    AppTarGz,
    Cli,
}

pub(crate) const TARGET: &str = env!("DRCOM_BUILD_TARGET");

impl InstallKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Setup => "Windows 安装版",
            Self::Portable => "Windows 便携版",
            Self::Deb => "Linux DEB",
            Self::Rpm => "Linux RPM",
            Self::TarGz => "便携压缩包",
            Self::Dmg => "macOS DMG",
            Self::AppTarGz => "macOS 应用压缩包",
            Self::Cli => "命令行包",
        }
    }
    pub fn available() -> Vec<Self> {
        match TARGET {
            "x86_64-pc-windows-msvc" => vec![Self::Setup, Self::Portable],
            "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu" => {
                vec![Self::TarGz, Self::Deb, Self::Rpm]
            }
            "x86_64-apple-darwin" | "aarch64-apple-darwin" => vec![Self::Dmg, Self::AppTarGz],
            _ => vec![],
        }
    }

    pub fn detect() -> Option<Self> {
        let executable = std::env::current_exe().ok()?;
        let dir = executable.parent()?;
        if cfg!(target_os = "macos") {
            return Some(Self::Dmg);
        }
        if cfg!(target_os = "linux") && dir == Path::new("/usr/bin") {
            for (kind, tool, args) in [
                (Self::Deb, "dpkg-query", vec!["-S", "/usr/bin/drcom-campus"]),
                (
                    Self::Rpm,
                    "rpm",
                    vec!["-qf", "--qf", "%{NAME}", "/usr/bin/drcom-campus"],
                ),
            ] {
                if let Ok(out) = Command::new(tool).args(args).output()
                    && out.status.success()
                    && String::from_utf8_lossy(&out.stdout)
                        .split(':')
                        .next()
                        .is_some_and(|name| name.trim() == "drcom-campus")
                {
                    return Some(kind);
                }
            }
        }
        let bytes = if cfg!(target_os = "linux") {
            fs::read(dir.join("drcom-campus.build-info.json"))
                .or_else(|_| fs::read(dir.join("BUILD-INFO.json")))
        } else {
            fs::read(dir.join("BUILD-INFO.json"))
        }
        .ok()?;
        let info: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        if info["target"] != TARGET {
            return None;
        }
        let kind = serde_json::from_value(info["kind"].clone()).ok()?;
        Self::available().contains(&kind).then_some(kind)
    }

    // Only these exact combinations can become local filenames or URLs.
    pub(crate) fn filename(self, target: &str, version: &str) -> Option<String> {
        let (arch, platform) = match target {
            "x86_64-pc-windows-msvc" => ("x86_64", "windows"),
            "x86_64-apple-darwin" => ("x86_64", "macos"),
            "aarch64-apple-darwin" => ("aarch64", "macos"),
            "x86_64-unknown-linux-gnu" => ("x86_64", "linux"),
            "aarch64-unknown-linux-gnu" => ("aarch64", "linux"),
            _ => return None,
        };
        let stem = format!("drcom-campus-{platform}-{arch}-v{version}");
        Some(match (platform, self) {
            ("windows", Self::Setup) => format!("{stem}-setup.exe"),
            ("windows", Self::Portable) => format!("{stem}-portable.zip"),
            ("macos", Self::Dmg) => format!("{stem}.dmg"),
            ("macos", Self::AppTarGz) => format!("{stem}.app.tar.gz"),
            ("linux", Self::TarGz) => format!("{stem}.tar.gz"),
            ("linux", Self::Deb) => format!(
                "drcom-campus_{version}_{}.deb",
                if arch == "aarch64" { "arm64" } else { "amd64" }
            ),
            ("linux", Self::Rpm) => format!("drcom-campus-{version}-1.{arch}.rpm"),
            (_, Self::Cli) => format!(
                "drcom-cli-{platform}-{arch}-v{version}.{}",
                if platform == "windows" {
                    "zip"
                } else {
                    "tar.gz"
                }
            ),
            _ => return None,
        })
    }

    pub(crate) fn open(self, path: &Path) -> Result<(), String> {
        let mut command = match self {
            #[cfg(windows)]
            Self::Setup => return launch_setup(path),
            Self::Dmg if cfg!(target_os = "macos") => {
                let mut c = Command::new("open");
                c.arg(path);
                c
            }
            Self::Deb | Self::Rpm if cfg!(target_os = "linux") => {
                let mut c = Command::new("xdg-open");
                c.arg(path);
                c
            }
            Self::Portable | Self::TarGz | Self::AppTarGz | Self::Cli => {
                let mut c = Command::new(if cfg!(windows) {
                    "explorer.exe"
                } else if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                });
                c.arg(path.parent().ok_or("更新目录无效")?);
                c
            }
            _ => return Err("不能在本机打开这种安装包".to_owned()),
        };
        command
            .spawn()
            .map(|_| ())
            .map_err(|_| "无法启动系统安装程序，请打开更新目录后手动安装".into())
    }
}

// The installer requires administrator rights. CreateProcess alone would
// fail with ERROR_ELEVATION_REQUIRED for an ordinary desktop user.
#[cfg(windows)]
#[allow(unsafe_code)]
fn launch_setup(path: &Path) -> Result<(), String> {
    use std::{
        os::windows::ffi::OsStrExt,
        ptr::{null, null_mut},
    };
    use windows_sys::{Win32::UI::Shell::ShellExecuteW, core::w};
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    // SAFETY: The verb and full path are NUL terminated and alive throughout
    // this call. No command line or shell expansion of remote text is used.
    let result =
        unsafe { ShellExecuteW(null_mut(), w!("runas"), wide.as_ptr(), null(), null(), 1) };
    if result as isize <= 32 {
        return Err("启动安装程序失败或系统授权已取消".into());
    }
    Ok(())
}
