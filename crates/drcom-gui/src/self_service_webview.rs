//! Lightweight WebView login-and-fetch helper for the campus self-service portal.
//!
//! Launches Edge / Chrome / Chromium in chromeless `--app` mode using an
//! isolated ephemeral profile with a loopback DevTools debugging port so the
//! user can log in manually (including password and image captcha). Once the
//! browser lands on `info.php`, the rendered DOM is fetched directly over local
//! CDP (`Runtime.evaluate`) and returned to `drcom_core::self_service::parse`.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

const WEBVIEW_SIZE: (i32, i32) = (900, 680);
const WEBVIEW_EXTRA_ARGS: &[&str] = &["--remote-debugging-port=0", "--disable-extensions"];
const DEVTOOLS_PORT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(400);
const CANCEL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_WAIT: Duration = Duration::from_secs(300);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HTTP_HEADERS_BYTES: usize = 64 * 1024;
const MAX_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

const PROFILE_PREFERENCES_JSON: &str = r#"{"signin":{"allowed":false}}"#;

const EXTRACT_INFO_HTML_JS: &str = r#"(() => {
  const markers = ['网卡物理地址', '电子信箱', '帐户余额', '账户余额'];
  const inspect = (doc) => {
    if (!doc || !doc.documentElement || doc.readyState !== 'complete') return null;
    const html = doc.documentElement.outerHTML || '';
    if (markers.some((m) => html.includes(m))) return html;
    const frames = doc.querySelectorAll('iframe, frame');
    for (const frame of frames) {
      try {
        const found = inspect(frame.contentDocument);
        if (found) return found;
      } catch (_) {}
    }
    return null;
  };
  return inspect(document) || '';
})()"#;

static INSTANCE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Opens `url` in a standalone Chromium/Edge `--app` window, waits for the
/// user to log in and open `info.php`, and fetches its rendered HTML over local
/// CDP. Returns `Ok(None)` if the user closes the window or `cancel` is set.
pub fn fetch_via_webview(url: &str, cancel: &AtomicBool) -> io::Result<Option<String>> {
    crate::platform::validate_http_url(url)?;
    let position =
        crate::platform::centered_window_position_for_size(WEBVIEW_SIZE.0, WEBVIEW_SIZE.1);
    let Some(mut browser) = try_browsers(
        crate::platform::chromium_browser_candidates(),
        cancel,
        |program, profile| {
            let mut child = ChildGuard(crate::platform::spawn_chromium_app(
                program,
                url,
                WEBVIEW_SIZE,
                position,
                profile.path(),
                WEBVIEW_EXTRA_ARGS,
            )?);
            let Some((port, ws_path)) = wait_for_browser(profile.path(), &mut child.0, cancel)?
            else {
                return Ok(None);
            };
            Ok(Some(Browser {
                child,
                port,
                ws_path,
                _profile: profile,
            }))
        },
    )?
    else {
        return Ok(None);
    };

    // Once a page is visible, closing it or losing the connection must never
    // trigger another login window, even if a second browser is installed.
    let result = browser.wait_for_info(cancel);
    browser.close(cancel);
    if cancel.load(Ordering::Acquire) {
        Ok(None)
    } else {
        result
    }
}

fn try_browsers<T>(
    candidates: Vec<OsString>,
    cancel: &AtomicBool,
    mut start: impl FnMut(&OsStr, TempProfileDir) -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let mut failures = Vec::new();
    for program in candidates {
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        // A failed launch may leave a stale port file. Never share profiles.
        let profile = TempProfileDir::create_in(&std::env::temp_dir())?;
        match start(&program, profile) {
            Ok(result) => return Ok(result),
            Err(error) => {
                let name = Path::new(&program).file_name().unwrap_or(&program);
                failures.push(format!("{}：{error}", name.to_string_lossy()));
            }
        }
    }
    if cancel.load(Ordering::Acquire) {
        Ok(None)
    } else if failures.is_empty() {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "未检测到受支持的 Edge / Chrome / Chromium 浏览器",
        ))
    } else {
        Err(io::Error::other(format!(
            "无法启动自助登录窗口（{}）",
            failures.join("；")
        )))
    }
}

struct Browser {
    // Fields drop in declaration order. Reap the child before removing its profile.
    child: ChildGuard,
    port: u16,
    ws_path: String,
    _profile: TempProfileDir,
}

impl Browser {
    fn wait_for_info(&mut self, cancel: &AtomicBool) -> io::Result<Option<String>> {
        let deadline = Instant::now() + MAX_WAIT;
        let mut failures = 0;
        while Instant::now() < deadline && !cancel.load(Ordering::Acquire) {
            if let Some(status) = self.child.0.try_wait()? {
                return browser_exited(status);
            }

            let mut poll_error = None;
            match fetch_page_targets(self.port, cancel) {
                Ok(targets) if targets.is_empty() => return Ok(None),
                Ok(targets) => {
                    for target in targets {
                        if cancel.load(Ordering::Acquire) {
                            return Ok(None);
                        }
                        if !is_self_service_candidate_url(&target.url) {
                            continue;
                        }
                        let Some(ws_path) = target.ws_path() else {
                            continue;
                        };
                        match evaluate_info_html(self.port, &ws_path, cancel) {
                            Ok(Some(html)) if validate_fetched_html(&html) => {
                                return Ok(Some(html));
                            }
                            Ok(_) => {}
                            Err(error) => poll_error = Some(error),
                        }
                    }
                }
                Err(error) => poll_error = Some(error),
            }

            // Navigation can briefly detach a page. Persistent protocol errors
            // should not be misreported as a five-minute login timeout.
            if let Some(error) = poll_error {
                failures += 1;
                if failures >= 4 {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("无法读取自助服务页面：{error}"),
                    ));
                }
            } else {
                failures = 0;
            }
            sleep_while_active(POLL_INTERVAL, cancel);
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "等待自助服务平台登录超时",
        ))
    }

    fn close(&mut self, cancel: &AtomicBool) {
        if cancel.load(Ordering::Acquire) || matches!(self.child.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let _: io::Result<Value> =
            cdp_call(self.port, &self.ws_path, "Browser.close", json!({}), cancel);
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline
            && !cancel.load(Ordering::Acquire)
            && matches!(self.child.0.try_wait(), Ok(None))
        {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn sleep_while_active(duration: Duration, cancel: &AtomicBool) {
    let until = Instant::now() + duration;
    while !cancel.load(Ordering::Acquire) {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(CANCEL_INTERVAL));
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) && self.0.kill().is_ok() {
            let _ = self.0.wait();
        }
    }
}

struct TempProfileDir {
    path: PathBuf,
}

impl TempProfileDir {
    fn create_in(parent: &Path) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("drcom-self-service-").rand_bytes(16);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir_in(parent).map_err(|error| {
            io::Error::new(error.kind(), format!("无法创建浏览器临时目录：{error}"))
        })?;
        crate::platform::seed_profile_preferences(dir.path(), PROFILE_PREFERENCES_JSON).map_err(
            |error| io::Error::new(error.kind(), format!("无法初始化浏览器临时目录：{error}")),
        )?;
        // Transfer cleanup to our guard so Windows can retry after file locks clear.
        Ok(Self { path: dir.keep() })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempProfileDir {
    fn drop(&mut self) {
        for attempt in 0..5 {
            match std::fs::remove_dir_all(&self.path) {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(_) if attempt < 4 => std::thread::sleep(Duration::from_millis(80)),
                Err(_) => break,
            }
        }
    }
}

fn browser_exited<T>(status: ExitStatus) -> io::Result<Option<T>> {
    if status.success() {
        Ok(None)
    } else {
        Err(io::Error::other(format!("浏览器异常退出（{status}）")))
    }
}

fn wait_for_browser(
    profile_dir: &Path,
    child: &mut Child,
    cancel: &AtomicBool,
) -> io::Result<Option<(u16, String)>> {
    let port_file = profile_dir.join("DevToolsActivePort");
    let deadline = Instant::now() + DEVTOOLS_PORT_TIMEOUT;
    let mut last_error = None;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        if let Some(status) = child.try_wait()? {
            return browser_exited(status);
        }
        if let Ok(content) = std::fs::read_to_string(&port_file)
            && let Some((port, path)) = parse_devtools_active_port(&content)
        {
            match fetch_page_targets(port, cancel) {
                Ok(targets) if !targets.is_empty() => return Ok(Some((port, path))),
                Ok(_) => {}
                Err(error) => last_error = Some(error),
            }
        }
        std::thread::sleep(CANCEL_INTERVAL);
    }

    if let Some(status) = child.try_wait()? {
        return browser_exited(status);
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        match last_error {
            Some(error) => format!("浏览器调试端口不可用：{error}"),
            None => "等待浏览器调试端口或登录页面超时".to_string(),
        },
    ))
}

fn parse_devtools_active_port(text: &str) -> Option<(u16, String)> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    if port == 0 {
        return None;
    }
    let ws_path = lines.next()?;
    if !ws_path.starts_with('/') {
        return None;
    }
    Some((port, ws_path.to_string()))
}

struct PageTarget {
    id: String,
    url: String,
    ws_url: Option<String>,
}

impl PageTarget {
    fn ws_path(&self) -> Option<String> {
        if let Some(ws_url) = &self.ws_url
            && let Some(path) = extract_ws_path(ws_url)
        {
            return Some(path);
        }
        (!self.id.is_empty()).then(|| format!("/devtools/page/{}", self.id))
    }
}

fn extract_ws_path(ws_url: &str) -> Option<String> {
    let rest = ws_url
        .strip_prefix("ws://")
        .or_else(|| ws_url.strip_prefix("wss://"))?;
    let idx = rest.find('/')?;
    Some(rest[idx..].to_string())
}

#[derive(Deserialize)]
struct RawTarget {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    url: Option<String>,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: Option<String>,
}

#[derive(Deserialize)]
struct CdpReply<T> {
    id: Option<u64>,
    result: Option<T>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct EvalResult {
    result: Option<EvalInner>,
}

#[derive(Deserialize)]
struct EvalInner {
    value: Option<String>,
}

fn fetch_page_targets(port: u16, cancel: &AtomicBool) -> io::Result<Vec<PageTarget>> {
    let body = http_get_loopback(port, "/json/list", cancel)?;
    let targets: Vec<RawTarget> = serde_json::from_str(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(targets
        .into_iter()
        .filter(|item| item.kind.as_deref() == Some("page"))
        .filter_map(|item| {
            let url = item.url?;
            Some(PageTarget {
                id: item.id.unwrap_or_default(),
                url,
                ws_url: item.ws_url,
            })
        })
        .collect())
}

fn evaluate_info_html(port: u16, ws_path: &str, cancel: &AtomicBool) -> io::Result<Option<String>> {
    let result: EvalResult = cdp_call(
        port,
        ws_path,
        "Runtime.evaluate",
        json!({
            "expression": EXTRACT_INFO_HTML_JS,
            "returnByValue": true,
        }),
        cancel,
    )?;
    Ok(result.result.and_then(|inner| inner.value))
}

fn is_self_service_candidate_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let after_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"));
    let Some(rest) = after_scheme else {
        return false;
    };
    let rest = rest
        .strip_prefix("ip.jlu.edu.cn:443")
        .or_else(|| rest.strip_prefix("ip.jlu.edu.cn:80"))
        .or_else(|| rest.strip_prefix("ip.jlu.edu.cn"));
    let Some(path) = rest else {
        return false;
    };
    let Some(after_pay) = path.strip_prefix("/pay") else {
        return false;
    };
    after_pay.is_empty() || after_pay.starts_with(['/', '?', '#'])
}

fn validate_fetched_html(html: &str) -> bool {
    if html.trim().is_empty() {
        return false;
    }
    match drcom_core::self_service::parse(html) {
        Ok(info) => info.ipv4.is_some() || info.mac.is_some() || info.balance.is_some(),
        Err(_) => false,
    }
}

/// A whole request has a deadline, even when the peer trickles data or keeps
/// sending unsolicited events. Check shutdown between short blocking reads.
struct Loopback<'a> {
    socket: TcpStream,
    deadline: Instant,
    cancel: &'a AtomicBool,
}

impl<'a> Loopback<'a> {
    fn connect(port: u16, cancel: &'a AtomicBool) -> io::Result<Self> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let socket = TcpStream::connect_timeout(&addr, CANCEL_INTERVAL)?;
        socket.set_read_timeout(Some(CANCEL_INTERVAL))?;
        socket.set_write_timeout(Some(CANCEL_INTERVAL))?;
        Ok(Self {
            socket,
            deadline: Instant::now() + IO_TIMEOUT,
            cancel,
        })
    }

    fn check_active(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消导入"));
        }
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "浏览器响应超时"));
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            self.check_active()?;
            match self.socket.read(buf) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                result => return result,
            }
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.check_active()?;
        self.socket.write_all(buf)
    }
}

fn http_get_loopback(port: u16, path: &str, cancel: &AtomicBool) -> io::Result<String> {
    let mut stream = Loopback::connect(port, cancel)?;
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;

    let (head, mut buf) = read_http_head(&mut stream)?;
    let status_line = head.lines().next().unwrap_or_default();
    if !status_line.contains(" 200 ") && !status_line.ends_with(" 200") {
        return Err(io::Error::other(format!("HTTP error: {status_line}")));
    }

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().ok();
            }
        }
    }

    let body = if is_chunked {
        read_chunked_body(&mut stream, &mut buf)?
    } else if let Some(len) = content_length {
        if len > MAX_PAYLOAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response too large",
            ));
        }
        while buf.len() < len {
            let mut chunk = [0u8; 4096];
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
        }
        buf.truncate(len);
        buf
    } else {
        while buf.len() < MAX_PAYLOAD_BYTES {
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => buf.extend_from_slice(&chunk[..read]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        buf
    };

    String::from_utf8(body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn read_http_head(stream: &mut Loopback<'_>) -> io::Result<(String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(2048);
    loop {
        if let Some(pos) = find_double_crlf(&buf) {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let rest = buf[pos + 4..].to_vec();
            return Ok((head, rest));
        }
        if buf.len() >= MAX_HTTP_HEADERS_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
        let mut chunk = [0u8; 2048];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before HTTP headers",
            ));
        }
        buf.extend_from_slice(&chunk[..read]);
    }
}

fn read_chunked_body(stream: &mut Loopback<'_>, buf: &mut Vec<u8>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    loop {
        let line_end = loop {
            if let Some(rel) = buf[cursor..].windows(2).position(|w| w == b"\r\n") {
                break cursor + rel;
            }
            read_more(stream, buf)?;
        };
        let size_str = std::str::from_utf8(&buf[cursor..line_end])
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let chunk_size = usize::from_str_radix(size_str, 16)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        cursor = line_end + 2;

        if chunk_size == 0 {
            break;
        }
        if out.len().saturating_add(chunk_size) > MAX_PAYLOAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked response too large",
            ));
        }

        while buf.len() < cursor + chunk_size + 2 {
            read_more(stream, buf)?;
        }
        out.extend_from_slice(&buf[cursor..cursor + chunk_size]);
        cursor += chunk_size + 2;
    }

    Ok(out)
}

fn read_more(stream: &mut Loopback<'_>, buf: &mut Vec<u8>) -> io::Result<()> {
    let mut chunk = [0u8; 4096];
    let read = stream.read(&mut chunk)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF in stream",
        ));
    }
    buf.extend_from_slice(&chunk[..read]);
    Ok(())
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn cdp_call<T: for<'de> Deserialize<'de>>(
    port: u16,
    ws_path: &str,
    method: &str,
    params: Value,
    cancel: &AtomicBool,
) -> io::Result<T> {
    let mut stream = Loopback::connect(port, cancel)?;
    let key = generate_ws_key();
    let handshake = format!(
        "GET {ws_path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(handshake.as_bytes())?;

    let (head, mut buf) = read_http_head(&mut stream)?;
    let status_line = head.lines().next().unwrap_or_default();
    if !status_line.contains(" 101 ") {
        return Err(io::Error::other(format!(
            "WebSocket upgrade failed: {status_line}"
        )));
    }

    let request = json!({
        "id": 1u64,
        "method": method,
        "params": params,
    });
    let payload = serde_json::to_vec(&request)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write_ws_frame(&mut stream, 0x1, &payload)?;

    loop {
        let Some(text) = read_ws_text_message(&mut stream, &mut buf)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "CDP WebSocket closed",
            ));
        };
        let Ok(reply) = serde_json::from_str::<CdpReply<T>>(&text) else {
            continue;
        };
        if reply.id == Some(1) {
            if let Some(err) = reply.error.filter(|v| !v.is_null()) {
                return Err(io::Error::other(format!("CDP error: {err}")));
            }
            if let Some(result) = reply.result {
                return Ok(result);
            }
            return serde_json::from_value(Value::Null)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        }
    }
}

fn generate_ws_key() -> String {
    let seq = INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut nonce = [0u8; 16];
    nonce[..8].copy_from_slice(&nanos.to_le_bytes()[..8]);
    nonce[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    nonce[12..16].copy_from_slice(&(seq as u32).to_le_bytes());
    base64::engine::general_purpose::STANDARD.encode(nonce)
}

fn write_ws_frame(stream: &mut Loopback<'_>, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0f));

    let len = payload.len();
    if len < 126 {
        frame.push(0x80 | (len as u8));
    } else if len <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }

    let mask = masking_key();
    frame.extend_from_slice(&mask);
    for (idx, &byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[idx & 3]);
    }
    stream.write_all(&frame)
}

fn masking_key() -> [u8; 4] {
    let seq = INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0x5a5a_5a5a);
    let mixed = nanos ^ (seq as u32).wrapping_mul(0x9e37_79b9) ^ std::process::id();
    let bytes = mixed.to_be_bytes();
    if bytes == [0, 0, 0, 0] {
        [0x12, 0x34, 0x56, 0x78]
    } else {
        bytes
    }
}

fn read_ws_text_message(
    stream: &mut Loopback<'_>,
    buf: &mut Vec<u8>,
) -> io::Result<Option<String>> {
    let mut assembled = Vec::new();
    let mut expecting_continuation = false;

    loop {
        while buf.len() < 2 {
            read_more(stream, buf)?;
        }
        let b0 = buf[0];
        let b1 = buf[1];
        let fin = (b0 & 0x80) != 0;
        let opcode = b0 & 0x0f;
        let masked = (b1 & 0x80) != 0;
        let mut offset = 2usize;

        let payload_len = match b1 & 0x7f {
            n @ 0..=125 => n as usize,
            126 => {
                while buf.len() < offset + 2 {
                    read_more(stream, buf)?;
                }
                let len = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
                offset += 2;
                len
            }
            _ => {
                while buf.len() < offset + 8 {
                    read_more(stream, buf)?;
                }
                let len_u64 = u64::from_be_bytes([
                    buf[offset],
                    buf[offset + 1],
                    buf[offset + 2],
                    buf[offset + 3],
                    buf[offset + 4],
                    buf[offset + 5],
                    buf[offset + 6],
                    buf[offset + 7],
                ]);
                offset += 8;
                usize::try_from(len_u64)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?
            }
        };

        if payload_len > MAX_PAYLOAD_BYTES
            || assembled.len().saturating_add(payload_len) > MAX_PAYLOAD_BYTES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WebSocket payload too large",
            ));
        }

        let mask_key = if masked {
            while buf.len() < offset + 4 {
                read_more(stream, buf)?;
            }
            let key = [
                buf[offset],
                buf[offset + 1],
                buf[offset + 2],
                buf[offset + 3],
            ];
            offset += 4;
            Some(key)
        } else {
            None
        };

        while buf.len() < offset + payload_len {
            read_more(stream, buf)?;
        }

        let mut payload = buf[offset..offset + payload_len].to_vec();
        buf.drain(..offset + payload_len);
        if buf.is_empty() && buf.capacity() > 64 * 1024 {
            buf.shrink_to(4096);
        }
        if let Some(key) = mask_key {
            for (idx, byte) in payload.iter_mut().enumerate() {
                *byte ^= key[idx & 3];
            }
        }

        match opcode {
            0x8 => return Ok(None),
            0x9 => {
                write_ws_frame(stream, 0xA, &payload)?;
            }
            0xA => {}
            0x1 | 0x2 if !expecting_continuation => {
                assembled = payload;
                if fin {
                    let text = String::from_utf8(assembled)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    return Ok(Some(text));
                }
                expecting_continuation = true;
            }
            0x0 if expecting_continuation => {
                assembled.extend_from_slice(&payload);
                if fin {
                    let text = String::from_utf8(assembled)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    return Ok(Some(text));
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected WebSocket opcode: {opcode}"),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use serde_json::json;

    use super::{
        EvalResult, TempProfileDir, WEBVIEW_EXTRA_ARGS, WEBVIEW_SIZE, browser_exited, cdp_call,
        http_get_loopback, is_self_service_candidate_url, parse_devtools_active_port, try_browsers,
        validate_fetched_html,
    };

    #[test]
    fn profile_is_private_unique_initialized_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let first = TempProfileDir::create_in(root.path()).unwrap();
        let second = TempProfileDir::create_in(root.path()).unwrap();
        let path = first.path().to_owned();
        assert_ne!(path, second.path());
        assert_eq!(
            std::fs::read_to_string(path.join("Default").join("Preferences")).unwrap(),
            super::PROFILE_PREFERENCES_JSON
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        drop(first);
        assert!(!path.exists());
        assert!(second.path().exists());
        let file = root.path().join("not-a-directory");
        std::fs::write(&file, "keep").unwrap();
        assert!(TempProfileDir::create_in(&file).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "keep");
    }

    fn exit_status(code: u8) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(i32::from(code) << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(u32::from(code))
        }
    }

    #[test]
    fn launch_errors_and_early_crashes_try_the_next_browser_with_a_fresh_profile() {
        let mut attempts = Vec::new();
        let selected = try_browsers(
            vec!["missing".into(), "failed".into(), "ready".into()],
            &AtomicBool::new(false),
            |program, profile| {
                assert!(!attempts.iter().any(|p| profile.path() == p));
                attempts.push(profile.path().to_owned());
                match program.to_str().unwrap() {
                    "missing" => Err(std::io::ErrorKind::NotFound.into()),
                    "failed" => browser_exited(exit_status(1)),
                    name => Ok(Some(name.to_string())),
                }
            },
        )
        .unwrap();
        assert_eq!(selected.as_deref(), Some("ready"));
        assert_eq!(attempts.len(), 3);
        assert!(attempts.iter().all(|path| !path.exists()));
    }

    #[test]
    fn normal_close_and_shutdown_do_not_relaunch() {
        for quitting in [false, true] {
            let cancel = AtomicBool::new(false);
            let mut attempts = 0;
            let result = try_browsers(vec!["first".into(), "unused".into()], &cancel, |_, _| {
                attempts += 1;
                cancel.store(quitting, Ordering::Release);
                browser_exited::<()>(exit_status(u8::from(quitting)))
            });
            assert_eq!(result.unwrap(), None);
            assert_eq!(attempts, 1);
        }
    }

    #[test]
    fn unavailable_and_failed_browsers_report_distinct_errors() {
        let cancel = AtomicBool::new(false);
        let missing = try_browsers::<()>(vec![], &cancel, |_, _| unreachable!()).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
        let failure = try_browsers::<()>(vec!["first".into(), "second".into()], &cancel, |_, _| {
            browser_exited(exit_status(5))
        })
        .unwrap_err()
        .to_string();
        assert!(failure.contains("first") && failure.contains("second"));
        assert!(failure.contains("异常退出"));
    }

    #[test]
    fn cancellation_interrupts_a_pending_loopback_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let request = scope.spawn(|| http_get_loopback(port, "/json/list", &cancel));
            let (mut peer, _) = listener.accept().unwrap();
            let mut byte = [0];
            peer.read_exact(&mut byte).unwrap();
            cancel.store(true, Ordering::Release);
            let error = request.join().unwrap().unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        });
    }

    fn server_ws_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(payload.len() + 10);
        frame.push(if fin { 0x80 } else { 0x00 } | (opcode & 0x0f));
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else if payload.len() <= u16::MAX as usize {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        frame
    }

    fn read_client_ws_frame(stream: &mut std::net::TcpStream) -> Vec<u8> {
        let mut hdr = [0u8; 2];
        stream.read_exact(&mut hdr).expect("read ws hdr");
        let len_code = hdr[1] & 0x7f;
        let len = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let mut ext = [0u8; 2];
                stream.read_exact(&mut ext).expect("read ext16");
                u16::from_be_bytes(ext) as usize
            }
            _ => {
                let mut ext = [0u8; 8];
                stream.read_exact(&mut ext).expect("read ext64");
                u64::from_be_bytes(ext) as usize
            }
        };
        let mut mask = [0u8; 4];
        stream.read_exact(&mut mask).expect("read mask");
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).expect("read payload");
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        payload
    }

    #[test]
    fn parse_devtools_active_port_accepts_valid_and_rejects_malformed() {
        assert_eq!(
            parse_devtools_active_port("54321\n/devtools/browser/abc-123\n"),
            Some((54321, "/devtools/browser/abc-123".to_string()))
        );
        assert_eq!(
            parse_devtools_active_port("\r\n 60319 \r\n /devtools/browser/id \r\n"),
            Some((60319, "/devtools/browser/id".to_string()))
        );
        assert_eq!(parse_devtools_active_port("0\n/devtools/browser/id"), None);
        assert_eq!(parse_devtools_active_port("54321\nno-leading-slash"), None);
        assert_eq!(parse_devtools_active_port("not-a-port\n/devtools"), None);
        assert_eq!(parse_devtools_active_port("54321\n"), None);
    }

    #[test]
    fn candidate_url_matches_only_campus_pay_pages() {
        assert!(is_self_service_candidate_url("https://ip.jlu.edu.cn/pay/"));
        assert!(is_self_service_candidate_url(
            "https://ip.jlu.edu.cn/pay/info.php"
        ));
        assert!(is_self_service_candidate_url(
            "http://ip.jlu.edu.cn/pay/index.php?menu=menu"
        ));
        assert!(is_self_service_candidate_url(
            "HTTPS://IP.JLU.EDU.CN:443/pay/info.php"
        ));
        assert!(!is_self_service_candidate_url("about:blank"));
        assert!(!is_self_service_candidate_url("https://ip.jlu.edu.cn/"));
        assert!(!is_self_service_candidate_url(
            "https://ip.jlu.edu.cn/payevil/info.php"
        ));
        assert!(!is_self_service_candidate_url(
            "https://example.com/pay/info.php"
        ));
    }

    #[test]
    fn validate_fetched_html_requires_parsed_network_or_balance_fields() {
        let valid_html = "<html><body><table>\
            <tr><td>电子信箱</td><td>testuser@mails.jlu.edu.cn</td></tr>\
            <tr><td>网卡物理地址</td><td>AA:BB:CC:DD:EE:FF</td></tr>\
            <tr><td>帐户余额</td><td>120</td></tr>\
            <tr><td>IP地址</td><td>10.0.0.9</td></tr>\
            <tr><td>网关地址</td><td>10.0.0.1</td></tr>\
            <tr><td>子网掩码</td><td>255.255.255.0</td></tr>\
            <tr><td>首选DNS</td><td>10.10.10.10</td></tr>\
            </table></body></html>";
        assert!(validate_fetched_html(valid_html));

        let login_html = "<html><body><form>请登录自助服务平台</form></body></html>";
        assert!(!validate_fetched_html(login_html));

        let email_only_html = "<html><body><table><tr><td>电子信箱</td><td>testuser@mails.jlu.edu.cn</td></tr></table></body></html>";
        assert!(!validate_fetched_html(email_only_html));
        assert!(!validate_fetched_html(""));
    }

    #[test]
    fn build_webview_args_includes_ephemeral_cdp_and_geometry_flags() {
        let profile = std::path::Path::new("/tmp/drcom-ss-test");
        let args: Vec<String> = crate::platform::chromium_app_args_with_size(
            "https://ip.jlu.edu.cn/pay/info.php",
            WEBVIEW_SIZE,
            profile,
            Some((120, 80)),
            WEBVIEW_EXTRA_ARGS,
        )
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert!(args.contains(&"--app=https://ip.jlu.edu.cn/pay/info.php".to_string()));
        assert!(args.contains(&"--remote-debugging-port=0".to_string()));
        assert!(args.contains(&"--window-size=900,680".to_string()));
        assert!(args.contains(&"--window-position=120,80".to_string()));
        assert!(args.contains(&"--disable-extensions".to_string()));
    }

    #[test]
    fn http_get_loopback_handles_content_length_and_chunked_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().expect("accept");
                let mut req = [0u8; 512];
                let _ = sock.read(&mut req);
                if i == 0 {
                    let body = r#"[{"id":"p1","type":"page","url":"https://ip.jlu.edu.cn/pay/"}]"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).unwrap();
                } else {
                    let part1 = r#"[{"id":"p2","type":"page","#;
                    let part2 = r#""url":"https://ip.jlu.edu.cn/pay/info.php"}]"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        part1.len(),
                        part1,
                        part2.len(),
                        part2
                    );
                    sock.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let cancel = AtomicBool::new(false);
        let first = http_get_loopback(port, "/json/list", &cancel).expect("plain");
        assert!(first.contains("\"id\":\"p1\""));
        let second = http_get_loopback(port, "/json/list", &cancel).expect("chunked");
        assert!(second.contains("\"id\":\"p2\""));
        handle.join().unwrap();
    }

    #[test]
    fn cdp_call_skips_unsolicited_events_and_reassembles_fragmented_utf8_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();

        let synthetic_html = "<html><body><table>\
            <tr><td>电子信箱</td><td>testuser@mails.jlu.edu.cn</td></tr>\
            <tr><td>网卡物理地址</td><td>AA:BB:CC:DD:EE:FF</td></tr>\
            <tr><td>帐户余额</td><td>100</td></tr>\
            <tr><td>IP地址</td><td>10.0.0.9</td></tr>\
            <tr><td>网关地址</td><td>10.0.0.1</td></tr>\
            <tr><td>子网掩码</td><td>255.255.255.0</td></tr>\
            <tr><td>首选DNS</td><td>10.10.10.10</td></tr>\
            </table></body></html>";
        let expected_response = json!({
            "id": 1,
            "result": {
                "result": {
                    "type": "string",
                    "value": synthetic_html,
                }
            }
        })
        .to_string();
        assert!(expected_response.len() > 200);

        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = sock.read(&mut tmp).expect("read handshake");
                req_buf.extend_from_slice(&tmp[..n]);
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req_str = String::from_utf8_lossy(&req_buf);
            assert!(!req_str.to_ascii_lowercase().contains("\norigin:"));

            let upgrade = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n";
            sock.write_all(upgrade.as_bytes()).unwrap();

            let client_msg = read_client_ws_frame(&mut sock);
            let parsed_req: serde_json::Value = serde_json::from_slice(&client_msg).unwrap();
            assert_eq!(parsed_req["id"], 1);
            assert_eq!(parsed_req["method"], "Runtime.evaluate");

            // 1. Send an unsolicited CDP event first.
            let event = br#"{"method":"Runtime.consoleAPICalled","params":{}}"#;
            sock.write_all(&server_ws_frame(true, 0x1, event)).unwrap();

            // 2. Send a fragmented >200-byte response split right inside multi-byte UTF-8.
            let bytes = expected_response.as_bytes();
            let split_at = bytes.len() / 2;
            sock.write_all(&server_ws_frame(false, 0x1, &bytes[..split_at]))
                .unwrap();
            sock.write_all(&server_ws_frame(true, 0x0, &bytes[split_at..]))
                .unwrap();
        });

        let result: EvalResult = cdp_call(
            port,
            "/devtools/page/test",
            "Runtime.evaluate",
            json!({"expression": "document.documentElement.outerHTML", "returnByValue": true}),
            &AtomicBool::new(false),
        )
        .expect("cdp call");
        let extracted = result.result.and_then(|r| r.value).expect("string value");
        assert!(validate_fetched_html(&extracted));
        handle.join().unwrap();
    }
}
