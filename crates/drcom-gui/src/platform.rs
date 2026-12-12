//! Desktop integration, kept out of the frontend-independent backend.

use std::io;
use std::path::Path;
use std::process::{Child, Command};

/// Copy diagnostic text without putting it on the process command line.
pub fn copy(text: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        clipboard_win::set_clipboard_string(text).map_err(io::Error::other)
    }
    #[cfg(target_os = "macos")]
    {
        pipe_text(Command::new("/usr/bin/pbcopy"), text)
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let mut command = Command::new("wl-copy");
            command.args(["--type", "text/plain;charset=utf-8"]);
            if pipe_text(command, text).is_ok() {
                return Ok(());
            }
        }
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard"]);
        if pipe_text(command, text).is_ok() {
            return Ok(());
        }
        let mut command = Command::new("xsel");
        command.args(["--clipboard", "--input"]);
        pipe_text(command, text).map_err(|_| io::Error::other(
            "无法访问剪贴板：Wayland 请安装 wl-clipboard，X11 请安装 xclip 或 xsel；也可导出诊断文件",
        ))
    }
}

/// Read plain text from the system clipboard for importing self-service info.
pub fn paste() -> io::Result<String> {
    #[cfg(windows)]
    {
        clipboard_win::get_clipboard_string().map_err(io::Error::other)
    }
    #[cfg(target_os = "macos")]
    {
        read_stdout(Command::new("/usr/bin/pbpaste"))
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let mut command = Command::new("wl-paste");
            command.arg("--no-newline");
            if let Ok(text) = read_stdout(command) {
                return Ok(text);
            }
        }
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard", "-o"]);
        if let Ok(text) = read_stdout(command) {
            return Ok(text);
        }
        let mut command = Command::new("xsel");
        command.args(["--clipboard", "--output"]);
        read_stdout(command).map_err(|_| {
            io::Error::other(
                "无法读取剪贴板：Wayland 请安装 wl-clipboard，X11 请安装 xclip 或 xsel；也可使用「导入文件」",
            )
        })
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持读取剪贴板",
        ))
    }
}

#[cfg(unix)]
fn read_stdout(mut command: Command) -> io::Result<String> {
    use std::process::Stdio;
    let output = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(io::Error::other("剪贴板工具执行失败"))
    }
}

/// Prompt the user to choose a saved self-service HTML/text file and read its raw bytes.
pub fn pick_self_service_file() -> io::Result<Option<Vec<u8>>> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;

        const SCRIPT: &str = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
            Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.OpenFileDialog; \
            $d.Title = '选择校园网自助服务页面文件'; \
            $d.Filter = 'HTML / 文本文件 (*.html;*.htm;*.php;*.txt)|*.html;*.htm;*.php;*.txt|所有文件 (*.*)|*.*'; \
            if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                [Console]::Out.Write($d.FileName) \
            }";

        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", SCRIPT])
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(io::Error::other(if detail.is_empty() {
                "打开文件选择框失败".to_string()
            } else {
                format!("打开文件选择框失败：{detail}")
            }));
        }
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if path.is_empty() {
            return Ok(None);
        }
        std::fs::read(path).map(Some)
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Stdio;

        let output = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "POSIX path of (choose file with prompt \"选择校园网自助服务页面文件\")",
            ])
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("-128") || stderr.contains("User canceled") {
                return Ok(None);
            }
            let detail = stderr.trim();
            return Err(io::Error::other(if detail.is_empty() {
                "打开文件选择框失败".to_string()
            } else {
                format!("打开文件选择框失败：{detail}")
            }));
        }
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if path.is_empty() {
            return Ok(None);
        }
        std::fs::read(path).map(Some)
    }
    #[cfg(target_os = "linux")]
    {
        use std::process::Stdio;

        match Command::new("zenity")
            .args([
                "--file-selection",
                "--title=选择校园网自助服务页面文件",
                "--file-filter=网页或文本文件 | *.html *.htm *.php *.txt",
                "--file-filter=所有文件 | *",
            ])
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) => return read_picked_file_output(output),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        match Command::new("kdialog")
            .args([
                "--title",
                "选择校园网自助服务页面文件",
                "--getopenfilename",
                ".",
                "*.html *.htm *.php *.txt|网页或文本文件",
            ])
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) => read_picked_file_output(output),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(io::Error::other(
                "未找到文件选择对话框工具（请安装 zenity 或 kdialog），或直接使用「剪贴板导入」",
            )),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持选择文件",
        ))
    }
}

#[cfg(target_os = "linux")]
fn read_picked_file_output(output: std::process::Output) -> io::Result<Option<Vec<u8>>> {
    if output.status.success() {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if path.is_empty() {
            return Ok(None);
        }
        std::fs::read(path).map(Some)
    } else if output.status.code() == Some(1) {
        Ok(None)
    } else {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(io::Error::other(if detail.is_empty() {
            "打开文件选择框失败".to_string()
        } else {
            format!("打开文件选择框失败：{detail}")
        }))
    }
}

#[cfg(unix)]
fn pipe_text(mut command: Command, text: &str) -> io::Result<()> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let result = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("无法打开剪贴板输入"))?
        .write_all(text.as_bytes());
    let status = child.wait()?;
    result?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("剪贴板工具执行失败"))
    }
}

pub fn export(report: &str) -> io::Result<std::path::PathBuf> {
    let directory = drcom_core::preferences::data_directory()?;
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!(
        "drcom-诊断-{}.txt",
        drcom_core::event_log::compact_timestamp()
    ));
    let mut bytes = Vec::with_capacity(report.len() + 3);
    bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
    bytes.extend_from_slice(report.as_bytes());
    std::fs::write(&path, bytes)?;
    let _ = reveal(&directory);
    Ok(path)
}

pub fn reveal(directory: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("explorer.exe");
        command.creation_flags(0x08000000);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(target_os = "linux")]
    let mut command = Command::new("xdg-open");
    command.arg(directory).spawn()?;
    Ok(())
}

pub fn open_network_settings() -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("control.exe")
            .arg("ncpa.cpl")
            .creation_flags(0x08000000)
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.Network-Settings.extension")
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        for (program, arguments) in [
            ("nm-connection-editor", &[][..]),
            ("gnome-control-center", &["network"][..]),
            ("systemsettings", &["kcm_networkmanagement"][..]),
        ] {
            if Command::new(program).args(arguments).spawn().is_ok() {
                return Ok(());
            }
        }
        Err(io::Error::other(
            "请打开桌面的网络设置，或安装 NetworkManager 的 nm-connection-editor",
        ))
    }
}

pub(crate) fn validate_http_url(url: &str) -> io::Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "仅支持打开 http 或 https 链接",
        ));
    }
    if url.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "链接包含非法控制字符",
        ));
    }
    Ok(())
}

/// Opens an `http://` or `https://` URL in the default system browser.
pub fn open_url(url: &str) -> io::Result<()> {
    validate_http_url(url)?;
    spawn_url_opener(url).map(detach_browser)
}

fn spawn_url_opener(url: &str) -> io::Result<Child> {
    use std::process::Stdio;

    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("rundll32.exe");
        command
            .arg("url.dll,FileProtocolHandler")
            .creation_flags(0x08000000);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(target_os = "linux")]
    let mut command = Command::new("xdg-open");
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        // Opener diagnostics can include the account-bearing URL.
        command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持打开网页",
        ))
    }
}

fn detach_browser(child: Child) {
    // Never block the frontend on the lifetime of a browser window. Unix
    // retains the process table entry until its parent reaps the child.
    #[cfg(unix)]
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    drop(child);
}

/// A running browser or a successful handoff to an existing instance both
/// count as accepted. A launcher can also start and immediately fail.
fn check_browser_start(mut child: Child) -> io::Result<()> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_millis(450);
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("浏览器启动失败（{status}）")))
            };
        }
        if Instant::now() >= deadline {
            detach_browser(child);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const PORTAL_WINDOW_WIDTH: i32 = 680;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const PORTAL_WINDOW_HEIGHT: i32 = 480;

#[cfg(any(windows, test))]
fn centered_window_position(
    screen_width: i32,
    screen_height: i32,
    window_width: i32,
    window_height: i32,
) -> (i32, i32) {
    let x = screen_width.saturating_sub(window_width).max(0) / 2;
    let y = screen_height.saturating_sub(window_height).max(0) / 2;
    (x, y)
}

#[cfg(windows)]
fn primary_screen_size() -> (i32, i32) {
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetSystemMetrics(n_index: i32) -> i32;
    }
    // SAFETY: `GetSystemMetrics` is a thread-safe Win32 query taking integer metric IDs.
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const PORTAL_PROFILE_PREFERENCES_JSON: &str = r#"{"https_first_mode_incognito":false,"https_only_mode_enabled":false,"signin":{"allowed":false}}"#;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const PORTAL_HTTP_DISABLE_FEATURES_ARG: &str = "--disable-features=HttpsUpgrades,HttpsFirstModeV2,HttpsFirstModeV2ForEngagedSites,HttpsFirstBalancedModeAutoEnable,EdgeAutomaticHttps";

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn portal_profile_directory() -> io::Result<std::path::PathBuf> {
    drcom_core::preferences::data_directory().map(|directory| directory.join("portal-webview"))
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn seed_profile_preferences(profile_dir: &Path, json: &str) -> io::Result<()> {
    use std::io::Write;
    let default_dir = profile_dir.join("Default");
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&default_dir)?;
    let prefs_path = default_dir.join("Preferences");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&prefs_path)
    {
        Ok(mut file) => {
            let result = file.write_all(json.as_bytes());
            if result.is_err() {
                drop(file);
                let _ = std::fs::remove_file(&prefs_path);
            }
            result
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && prefs_path.is_file() => {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Seeds `Default/Preferences` inside the isolated `portal-webview` profile
/// when it does not exist yet so HTTPS-First defaults and Edge's first-run
/// sync modal do not interrupt plain-HTTP campus portal windows.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn seed_portal_profile_preferences(profile_dir: &Path) -> io::Result<()> {
    seed_profile_preferences(profile_dir, PORTAL_PROFILE_PREFERENCES_JSON)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn chromium_app_args_with_size(
    url: &str,
    size: (i32, i32),
    profile_dir: &Path,
    position: Option<(i32, i32)>,
    extra_args: &[&str],
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;

    let mut app_arg = OsString::from("--app=");
    app_arg.push(url);

    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(profile_dir.as_os_str());

    let mut args = vec![
        app_arg,
        OsString::from(format!("--window-size={},{}", size.0, size.1)),
    ];
    if let Some((x, y)) = position {
        args.push(OsString::from(format!("--window-position={x},{y}")));
    }
    args.push(profile_arg);
    args.push(OsString::from("--no-first-run"));
    args.push(OsString::from("--no-default-browser-check"));
    // The campus portal only serves plain HTTP (port 443 hangs/closes), so
    // prevent Chromium/Edge from auto-upgrading `http://` portal URLs to HTTPS.
    if url.starts_with("http://") {
        args.push(OsString::from(PORTAL_HTTP_DISABLE_FEATURES_ARG));
    }
    for extra in extra_args {
        args.push(OsString::from(extra));
    }
    args
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[cfg_attr(not(test), allow(dead_code))]
fn chromium_app_args(
    url: &str,
    profile_dir: &Path,
    position: Option<(i32, i32)>,
) -> Vec<std::ffi::OsString> {
    chromium_app_args_with_size(
        url,
        (PORTAL_WINDOW_WIDTH, PORTAL_WINDOW_HEIGHT),
        profile_dir,
        position,
        &[],
    )
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn spawn_chromium_app(
    program: &std::ffi::OsStr,
    url: &str,
    size: (i32, i32),
    position: Option<(i32, i32)>,
    profile_dir: &Path,
    extra_args: &[&str],
) -> io::Result<std::process::Child> {
    use std::process::Stdio;

    let args = chromium_app_args_with_size(url, size, profile_dir, position, extra_args);
    let mut command = Command::new(program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.spawn()
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn launch_chromium_app(
    program: &std::ffi::OsStr,
    url: &str,
    position: Option<(i32, i32)>,
) -> io::Result<Child> {
    let profile_dir = portal_profile_directory()?;
    seed_portal_profile_preferences(&profile_dir)?;
    spawn_chromium_app(
        program,
        url,
        (PORTAL_WINDOW_WIDTH, PORTAL_WINDOW_HEIGHT),
        position,
        &profile_dir,
        &[],
    )
}

#[cfg(windows)]
fn windows_portal_browsers() -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();
    let roots: Vec<std::path::PathBuf> = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(std::path::PathBuf::from)
        .collect();
    for root in &roots {
        candidates.push(root.join(r"Microsoft\Edge\Application\msedge.exe"));
    }
    for root in &roots {
        candidates.push(root.join(r"Google\Chrome\Application\chrome.exe"));
    }
    for root in &roots {
        candidates.push(root.join(r"Chromium\Application\chrome.exe"));
    }
    candidates
}

#[cfg(target_os = "macos")]
fn macos_portal_browsers() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;

    let user_apps = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications"));
    let system_apps = PathBuf::from("/Applications");
    let mut candidates = Vec::new();
    for browser in ["Microsoft Edge", "Google Chrome", "Chromium"] {
        for root in std::iter::once(&system_apps).chain(user_apps.as_ref()) {
            candidates.push(root.join(format!("{browser}.app/Contents/MacOS/{browser}")));
        }
    }
    candidates
}

/// Returns all available Chromium-based browser executables on this platform in
/// preference order.
pub(crate) fn chromium_browser_candidates() -> Vec<std::ffi::OsString> {
    #[cfg(windows)]
    {
        windows_portal_browsers()
            .into_iter()
            .filter(|candidate| candidate.is_file())
            .map(std::path::PathBuf::into_os_string)
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        macos_portal_browsers()
            .into_iter()
            .filter(|candidate| candidate.is_file())
            .map(std::path::PathBuf::into_os_string)
            .collect()
    }
    #[cfg(target_os = "linux")]
    {
        find_linux_chromium_browsers()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn find_linux_chromium_browsers() -> Vec<std::ffi::OsString> {
    let Some(path_var) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    let dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path_var).collect();
    linux_chromium_browsers_in(&dirs)
}

#[cfg(target_os = "linux")]
fn linux_chromium_browsers_in(dirs: &[std::path::PathBuf]) -> Vec<std::ffi::OsString> {
    use std::os::unix::fs::PermissionsExt;

    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for program in [
        "microsoft-edge",
        "microsoft-edge-stable",
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
    ] {
        for dir in dirs {
            let candidate = dir.join(program);
            if candidate.is_file()
                && let Ok(meta) = std::fs::metadata(&candidate)
                && (meta.permissions().mode() & 0o111) != 0
            {
                // Stable and unversioned commands may point to the same binary.
                // Launch the original path so wrapper scripts keep their name.
                if seen.insert(
                    candidate
                        .canonicalize()
                        .unwrap_or_else(|_| candidate.clone()),
                ) {
                    found.push(candidate.into_os_string());
                }
                break;
            }
        }
    }
    found
}

/// Computes the primary-screen-centered top-left coordinates for a window of
/// `(width, height)` on platforms that support explicit window positioning.
pub(crate) fn centered_window_position_for_size(width: i32, height: i32) -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        let (screen_width, screen_height) = primary_screen_size();
        Some(centered_window_position(
            screen_width,
            screen_height,
            width,
            height,
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = (width, height);
        None
    }
}

fn launch_portal_with_fallback(
    candidates: Vec<std::ffi::OsString>,
    mut launch: impl FnMut(&std::ffi::OsStr) -> io::Result<Child>,
    fallback: impl FnOnce() -> io::Result<Child>,
) -> io::Result<()> {
    for candidate in candidates {
        if launch(&candidate).and_then(check_browser_start).is_ok() {
            return Ok(());
        }
    }
    fallback().and_then(check_browser_start)
}

/// Opens the post-login portal in a Chromium app window or the default
/// browser. Call from a worker thread because checking startup takes time.
pub fn open_portal_window(url: &str) -> io::Result<()> {
    validate_http_url(url)?;
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        let position = centered_window_position_for_size(PORTAL_WINDOW_WIDTH, PORTAL_WINDOW_HEIGHT);
        launch_portal_with_fallback(
            chromium_browser_candidates(),
            |program| launch_chromium_app(program, url, position),
            || spawn_url_opener(url),
        )
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        open_url(url)
    }
}

pub fn font_family() -> &'static str {
    if cfg!(target_os = "windows") {
        "Microsoft YaHei UI"
    } else if cfg!(target_os = "macos") {
        "PingFang SC"
    } else {
        "Noto Sans CJK SC"
    }
}

/// Returns whether a tray icon is exposed to the user as the primary
/// background restore/quit control.
///
/// macOS keeps the Settings inline quit button and "关闭到后台" copy even when
/// a menu bar item exists, so users never lose an obvious quit action if the
/// status item is hidden by notch/menu-bar clutter.
pub fn has_tray_ui(has_tray: bool) -> bool {
    has_tray_ui_for(cfg!(target_os = "macos"), has_tray)
}

fn has_tray_ui_for(is_macos: bool, has_tray: bool) -> bool {
    has_tray && !is_macos
}

#[cfg(any(target_os = "linux", test))]
fn is_wayland_env(wayland_display: Option<&str>, xdg_session_type: Option<&str>) -> bool {
    wayland_display.is_some_and(|display| !display.is_empty())
        || xdg_session_type.is_some_and(|session| session.eq_ignore_ascii_case("wayland"))
}

#[cfg(target_os = "linux")]
fn is_wayland_session() -> bool {
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let xdg_session_type = std::env::var("XDG_SESSION_TYPE").ok();
    is_wayland_env(wayland_display.as_deref(), xdg_session_type.as_deref())
}

/// Returns whether hiding the window to the tray or background should hide and
/// release the Slint component rather than calling `set_minimized(true)`.
///
/// - Windows releases when a tray icon exists so single-instance/tray reopen
///   builds a fresh render target.
/// - macOS keeps the native minimized Dock window because Finder sends AppKit
///   Reopen instead of launching a second executable.
/// - Linux releases whenever a tray icon exists (on both X11 and Wayland) or
///   under Wayland, because compositors such as niri and Hyprland ignore
///   `set_minimized(true)` outright; users can restore via tray or single-instance
///   relaunch, and quit via tray or Settings' inline quit button.
pub fn can_release_window(has_tray: bool) -> bool {
    #[cfg(target_os = "linux")]
    let is_wayland = is_wayland_session();
    #[cfg(not(target_os = "linux"))]
    let is_wayland = false;
    can_release_window_for(
        cfg!(windows),
        cfg!(target_os = "linux"),
        has_tray,
        is_wayland,
    )
}

fn can_release_window_for(
    is_windows: bool,
    is_linux: bool,
    has_tray: bool,
    is_wayland: bool,
) -> bool {
    if is_linux {
        has_tray || is_wayland
    } else if is_windows {
        has_tray
    } else {
        // Finder sends Reopen to a running application rather than starting a
        // second process. Retain the native window so the Dock can restore it.
        false
    }
}

/// A watcher alone is not enough: a desktop must have an active host that
/// will render the tray icon. If the check fails, keep the window restorable.
pub fn tray_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(output) = Command::new("busctl")
            .args([
                "--user",
                "--timeout=2",
                "get-property",
                "org.kde.StatusNotifierWatcher",
                "/StatusNotifierWatcher",
                "org.kde.StatusNotifierWatcher",
                "IsStatusNotifierHostRegistered",
            ])
            .output()
            && output.status.success()
        {
            return output.stdout.trim_ascii() == b"b true";
        }
        Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--timeout",
                "2",
                "--dest",
                "org.kde.StatusNotifierWatcher",
                "--object-path",
                "/StatusNotifierWatcher",
                "--method",
                "org.freedesktop.DBus.Properties.Get",
                "org.kde.StatusNotifierWatcher",
                "IsStatusNotifierHostRegistered",
            ])
            .output()
            .is_ok_and(|output| {
                output.status.success() && output.stdout.trim_ascii() == b"(<true>,)"
            })
    }
    #[cfg(not(target_os = "linux"))]
    true
}

/// Best-effort Linux X11 theme hint from the existing Linux branch. On the
/// other platforms Slint follows native ThemeChanged notifications directly.
pub fn scheme_hint() -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        fn output(program: &str, args: &[&str]) -> Option<String> {
            let output = Command::new(program).args(args).output().ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        }
        if let Some(value) = output(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
        ) {
            if value.contains("prefer-dark") {
                return Some(2);
            }
            if value.contains("prefer-light") {
                return Some(1);
            }
            if let Some(theme) = output(
                "gsettings",
                &["get", "org.gnome.desktop.interface", "gtk-theme"],
            ) {
                return Some(if theme.to_ascii_lowercase().contains("dark") {
                    2
                } else {
                    1
                });
            }
        }
        for tool in ["kreadconfig6", "kreadconfig5"] {
            if let Some(value) = output(
                tool,
                &[
                    "--file",
                    "kdeglobals",
                    "--group",
                    "General",
                    "--key",
                    "ColorScheme",
                ],
            ) && !value.trim().is_empty()
            {
                return Some(if value.to_ascii_lowercase().contains("dark") {
                    2
                } else {
                    1
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{centered_window_position, open_portal_window, validate_http_url};

    // Use a local process that exits immediately, without reading a user
    // profile, launching a browser or navigating to a URL.
    fn launcher(success: bool) -> std::io::Result<std::process::Child> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd.exe")
                .args(["/D", "/C", if success { "exit 0" } else { "exit 7" }])
                .creation_flags(0x08000000)
                .spawn()
        }
        #[cfg(unix)]
        {
            std::process::Command::new(if success {
                "/usr/bin/true"
            } else {
                "/usr/bin/false"
            })
            .spawn()
        }
    }

    #[test]
    fn failed_browser_retries_next_candidate_and_accepts_successful_handoff() {
        let mut calls = Vec::new();
        super::launch_portal_with_fallback(
            vec!["first".into(), "second".into(), "third".into()],
            |program| {
                calls.push(program.to_string_lossy().into_owned());
                launcher(program == std::ffi::OsStr::new("second"))
            },
            || panic!("successfully handed off to the second browser"),
        )
        .unwrap();
        assert_eq!(calls, ["first", "second"]);
    }

    #[test]
    fn startup_errors_reach_system_browser_and_report_opener_failure() {
        let mut fallback_used = false;
        let result = super::launch_portal_with_fallback(
            vec!["unavailable".into(), "failed".into()],
            |program| {
                if program == std::ffi::OsStr::new("unavailable") {
                    Err(std::io::Error::other("profile unavailable"))
                } else {
                    launcher(false)
                }
            },
            || {
                fallback_used = true;
                launcher(false)
            },
        );
        assert!(fallback_used);
        assert!(result.is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_discovery_accepts_stable_names_and_deduplicates_aliases() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("drcom-browser-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let edge = dir.join("microsoft-edge-stable");
        let chrome = dir.join("google-chrome-stable");
        let alias = dir.join("chromium");
        symlink("/usr/bin/true", &edge).unwrap();
        symlink("/usr/bin/false", &chrome).unwrap();
        symlink(&chrome, &alias).unwrap();
        let found = super::linux_chromium_browsers_in(std::slice::from_ref(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, [edge.into_os_string(), chrome.into_os_string()]);
    }

    #[test]
    fn open_url_validation_allows_http_https_and_rejects_other_schemes() {
        assert!(validate_http_url("http://login.jlu.edu.cn/notice.php?id=20230001").is_ok());
        assert!(validate_http_url("https://ip.jlu.edu.cn/pay/").is_ok());
        assert!(validate_http_url("").is_err());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///C:/Windows/win.ini").is_err());
        assert!(validate_http_url("https://ip.jlu.edu.cn/pay/\n").is_err());
    }

    #[test]
    fn open_portal_window_rejects_invalid_urls_before_spawning() {
        assert!(open_portal_window("").is_err());
        assert!(open_portal_window("javascript:alert(1)").is_err());
        assert!(open_portal_window("file:///C:/Windows/win.ini").is_err());
        assert!(open_portal_window("http://login.jlu.edu.cn/notice.php\r\n").is_err());
    }

    #[test]
    fn centered_window_position_centers_and_clamps_to_origin() {
        assert_eq!(centered_window_position(1920, 1080, 680, 480), (620, 300));
        assert_eq!(centered_window_position(1366, 768, 680, 480), (343, 144));
        assert_eq!(centered_window_position(680, 480, 680, 480), (0, 0));
        assert_eq!(centered_window_position(640, 400, 680, 480), (0, 0));
        assert_eq!(centered_window_position(0, 0, 680, 480), (0, 0));
        assert_eq!(centered_window_position(-100, -50, 680, 480), (0, 0));
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn chromium_app_args_scopes_https_upgrade_bypass_to_http_urls() {
        use super::{PORTAL_HTTP_DISABLE_FEATURES_ARG, chromium_app_args};
        let profile = std::path::Path::new("/tmp/portal-webview");

        let http_args: Vec<String> = chromium_app_args(
            "http://login.jlu.edu.cn/notice.php?id=test",
            profile,
            Some((100, 200)),
        )
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert!(
            http_args.contains(&"--app=http://login.jlu.edu.cn/notice.php?id=test".to_string())
        );
        assert!(http_args.contains(&"--window-position=100,200".to_string()));
        assert!(http_args.contains(&PORTAL_HTTP_DISABLE_FEATURES_ARG.to_string()));
        assert!(
            !http_args
                .iter()
                .any(|arg| arg.contains("ignore-certificate-errors")
                    || arg.contains("unsafely-treat-insecure-origin-as-secure"))
        );

        let https_args: Vec<String> =
            chromium_app_args("https://ip.jlu.edu.cn/pay/", profile, None)
                .into_iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
        assert!(!https_args.contains(&PORTAL_HTTP_DISABLE_FEATURES_ARG.to_string()));
        assert!(
            !https_args
                .iter()
                .any(|arg| arg.starts_with("--window-position="))
        );
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn seed_portal_profile_preferences_creates_once_and_preserves_existing() {
        use super::{PORTAL_PROFILE_PREFERENCES_JSON, seed_portal_profile_preferences};

        let temp_dir =
            std::env::temp_dir().join(format!("drcom-portal-pref-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);

        seed_portal_profile_preferences(&temp_dir).expect("should seed fresh profile");
        let prefs_path = temp_dir.join("Default").join("Preferences");
        let seeded = std::fs::read_to_string(&prefs_path).expect("should read seeded Preferences");
        assert_eq!(seeded, PORTAL_PROFILE_PREFERENCES_JSON);
        assert!(seeded.contains("\"https_only_mode_enabled\":false"));
        assert!(seeded.contains("\"https_first_mode_incognito\":false"));
        assert!(seeded.contains("\"signin\":{\"allowed\":false}"));

        std::fs::write(&prefs_path, "{\"custom\":true}").expect("should write custom prefs");
        seed_portal_profile_preferences(&temp_dir).expect("should not fail when file exists");
        let preserved =
            std::fs::read_to_string(&prefs_path).expect("should keep existing Preferences");
        assert_eq!(preserved, "{\"custom\":true}");

        // A non-directory parent cannot be an initialized browser profile.
        assert!(seed_portal_profile_preferences(&prefs_path).is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn wayland_detection_recognizes_wayland_display_and_session_type() {
        use super::is_wayland_env;

        assert!(is_wayland_env(Some("wayland-0"), Some("x11")));
        assert!(is_wayland_env(None, Some("wayland")));
        assert!(is_wayland_env(Some(""), Some("Wayland")));
        assert!(!is_wayland_env(Some(""), Some("x11")));
        assert!(!is_wayland_env(None, None));
    }

    #[test]
    fn release_window_policy_preserves_hide_on_wayland_and_tray_platforms() {
        use super::{can_release_window_for, has_tray_ui_for};

        // Linux: release whenever tray is present (X11 or Wayland) or on Wayland without tray.
        assert!(can_release_window_for(false, true, true, false));
        assert!(can_release_window_for(false, true, true, true));
        assert!(can_release_window_for(false, true, false, true));
        assert!(!can_release_window_for(false, true, false, false));

        // Windows: release only when tray is present.
        assert!(can_release_window_for(true, false, true, false));
        assert!(!can_release_window_for(true, false, false, false));

        // macOS: keep native minimized Dock window even with menu bar item.
        assert!(!can_release_window_for(false, false, true, false));
        assert!(!can_release_window_for(false, false, false, false));

        // Tray UI label/inline-quit exposure: Windows/Linux follow tray presence; macOS keeps inline quit.
        assert!(has_tray_ui_for(false, true));
        assert!(!has_tray_ui_for(false, false));
        assert!(!has_tray_ui_for(true, true));
    }
}
