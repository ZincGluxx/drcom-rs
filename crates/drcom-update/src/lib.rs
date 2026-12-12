#![deny(unsafe_code)]
//! No account or network-session dependencies. Blocking I/O belongs on a worker.
mod manifest;
mod package;
mod transport;
use manifest::{Envelope, release_key, verified_release};
pub use package::InstallKind;
use package::TARGET;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use transport::{check_cancel, request, sources};

type Result<T> = std::result::Result<T, String>;
const REPO: &str = "ZincGluxx/drcom-rs";
const MAX_MANIFEST: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub auto_check: bool,
    pub mirrors_enabled: bool,
    pub mirror: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_check: true,
            mirrors_enabled: false,
            mirror: String::new(),
        }
    }
}

impl Settings {
    pub fn load(dir: &Path) -> Result<Self> {
        let settings: Self = load(&dir.join("update-settings.json"))?;
        sources(&settings)?;
        Ok(settings)
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        sources(self)?;
        save(dir, "update-settings.json", self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub version: String,
    pub notes: String,
    pub size: u64,
    pub source: String,
    pub kind: InstallKind,
    pub filename: String,
    #[serde(skip)]
    envelope: Envelope,
    #[serde(skip)]
    sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub candidate: Candidate,
    pub path: PathBuf,
    pub source: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    highest: String,
    payload_sha256: String,
    retry_at: u64,
    failures: u32,
    last_signature_failure: Option<u64>,
    envelope: Option<Envelope>,
    sources: std::collections::BTreeMap<String, String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn load<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(raw) => {
            serde_json::from_slice(&raw).map_err(|_| "更新配置无效，请检查本地更新文件".into())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("读取更新配置失败，{e}")),
    }
}

fn save(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    private_dir(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    serde_json::to_writer(&mut tmp, value).map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(io)?;
    tmp.persist(dir.join(name)).map_err(|e| io(e.error))?;
    Ok(())
}
fn private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(io)
}
fn io(e: std::io::Error) -> String {
    format!("更新文件操作失败，{}", e.kind())
}

#[derive(Clone, Debug)]
pub struct UpdateClient {
    dir: PathBuf,
    settings: Settings,
    #[cfg(test)]
    key: Option<Vec<u8>>,
    #[cfg(test)]
    endpoints: Vec<String>,
}

impl UpdateClient {
    pub fn new(dir: PathBuf, settings: Settings) -> Result<Self> {
        sources(&settings)?;
        Ok(Self {
            dir,
            settings,
            #[cfg(test)]
            key: None,
            #[cfg(test)]
            endpoints: Vec::new(),
        })
    }
    fn state(&self) -> Result<State> {
        load(&self.dir.join("update-state.json"))
    }
    // Serialize read/modify/write across CLI and GUI instances.
    fn modify<T>(&self, change: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        private_dir(&self.dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("update-state.lock"))
            .map_err(io)?;
        lock.lock().map_err(io)?;
        let mut state = self.state()?;
        let value = change(&mut state)?;
        save(&self.dir, "update-state.json", &state)?;
        Ok(value)
    }

    pub fn auto_delay(&self) -> Option<Duration> {
        if !self.settings.auto_check {
            return None;
        }
        let wait = self
            .state()
            .ok()?
            .retry_at
            .saturating_sub(now())
            .clamp(30, 86400);
        Some(Duration::from_secs(wait))
    }
    pub fn record_attempt(&self, success: bool) -> Result<()> {
        self.modify(|state| {
            state.failures = if success {
                0
            } else {
                state.failures.saturating_add(1)
            };
            state.retry_at = now()
                + match state.failures {
                    0 => 86400,
                    1 => 1800,
                    2 => 7200,
                    _ => 21600,
                };
            Ok(())
        })
    }

    fn key(&self, id: &str) -> Result<Vec<u8>> {
        #[cfg(test)]
        if let Some(k) = &self.key
            && id == manifest::PRIMARY
        {
            return Ok(k.clone());
        }
        release_key(id)
    }

    pub fn check(&self, kind: InstallKind, cancel: &AtomicBool) -> Result<Option<Candidate>> {
        // Development binaries without a trust root never contact a source.
        self.key(manifest::PRIMARY)?;
        let deadline = Instant::now() + Duration::from_secs(45);
        self.fallback(cancel, |source| {
            let url = format!("https://github.com/{REPO}/releases/latest/download/update-v1.json");
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(10));
            if timeout.is_zero() {
                return Err("检查更新超时".into());
            }
            let response = request(source, &url, timeout)?;
            let mut raw = Vec::new();
            response
                .take(MAX_MANIFEST + 1)
                .read_to_end(&mut raw)
                .map_err(io)?;
            check_cancel(cancel)?;
            if raw.len() as u64 > MAX_MANIFEST || Instant::now() > deadline {
                return Err("更新清单过大或超时".into());
            }
            let envelope: Envelope =
                serde_json::from_slice(&raw).map_err(|_| "更新源未返回有效的 JSON 清单")?;
            let key = self.key(&envelope.key_id)?;
            let result = self.modify(|state| {
                check_cancel(cancel)?;
                verified_release(envelope, &key, state, kind, &source.label())
            });
            // Retain a security event even if a later source succeeds. Do not
            // persist a remote error body, request URL or any credentials.
            if result.as_ref().is_err_and(|e| e == manifest::BAD_SIGNATURE) {
                self.modify(|state| {
                    state.last_signature_failure = Some(now());
                    Ok(())
                })?;
            }
            result
        })
    }
    fn fallback<T>(
        &self,
        cancel: &AtomicBool,
        mut attempt: impl FnMut(&transport::Source) -> Result<T>,
    ) -> Result<T> {
        let mut errors = Vec::new();
        for source in self.source_list()? {
            check_cancel(cancel)?;
            match attempt(&source) {
                Ok(value) => return Ok(value),
                Err(e) => errors.push(format!("{}，{e}", source.label())),
            }
        }
        check_cancel(cancel)?;
        Err(errors.join("。"))
    }
    fn source_list(&self) -> Result<Vec<transport::Source>> {
        #[cfg(test)]
        if !self.endpoints.is_empty() {
            return Ok(self
                .endpoints
                .iter()
                .cloned()
                .map(transport::Source::Fixture)
                .collect());
        }
        sources(&self.settings)
    }

    fn validate(&self, candidate: &Candidate) -> Result<()> {
        let mut state = self.state()?;
        let expected = verified_release(
            candidate.envelope.clone(),
            &self.key(&candidate.envelope.key_id)?,
            &mut state,
            candidate.kind,
            &candidate.source,
        )?;
        if expected.as_ref() != Some(candidate) {
            return Err("更新信息已变化，请重新检查".into());
        }
        Ok(())
    }
    pub fn download(
        &self,
        candidate: &Candidate,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, u64, &str),
    ) -> Result<Download> {
        self.validate(candidate)?;
        let dir = self.dir.join("updates");
        private_dir(&dir)?;
        let path = dir.join(&candidate.filename);
        let url = format!(
            "https://github.com/{REPO}/releases/download/v{}/{}",
            candidate.version, candidate.filename
        );
        self.fallback(cancel, |source| {
            let response = request(source, &url, Duration::from_secs(30))?;
            if response
                .content_length()
                .is_some_and(|n| n != candidate.size)
            {
                return Err("安装包大小不符".into());
            }
            let mut tmp = tempfile::Builder::new()
                .suffix(".part")
                .tempfile_in(&dir)
                .map_err(io)?;
            let label = source.label();
            progress(0, candidate.size, &label);
            stream(response, candidate, |chunk, total| {
                check_cancel(cancel)?;
                tmp.write_all(chunk).map_err(io)?;
                progress(total, candidate.size, &label);
                Ok(())
            })?;
            check_cancel(cancel)?;
            tmp.as_file().sync_all().map_err(io)?;
            self.modify(|state| {
                check_cancel(cancel)?;
                self.validate(candidate)?;
                tmp.persist(&path).map_err(|e| io(e.error))?;
                state
                    .sources
                    .insert(candidate.filename.clone(), label.clone());
                Ok(())
            })?;
            Ok(Download {
                candidate: candidate.clone(),
                source: label,
                path: path.clone(),
            })
        })
    }

    pub fn cached(&self, kind: InstallKind) -> Result<Option<Download>> {
        let mut state = self.state()?;
        let Some(envelope) = state.envelope.clone() else {
            return Ok(None);
        };
        let key = self.key(&envelope.key_id)?;
        let Some(mut candidate) = verified_release(envelope, &key, &mut state, kind, "")? else {
            return Ok(None);
        };
        let Some(source) = state.sources.get(&candidate.filename).cloned() else {
            return Ok(None);
        };
        candidate.source = source.clone();
        let path = self.dir.join("updates").join(&candidate.filename);
        if !path.try_exists().map_err(io)? {
            return Ok(None);
        }
        let download = Download {
            candidate,
            source,
            path,
        };
        self.verify_download(&download)?;
        Ok(Some(download))
    }
    pub fn verify_download(&self, download: &Download) -> Result<()> {
        let candidate = &download.candidate;
        self.validate(candidate)?;
        if download.path != self.dir.join("updates").join(&candidate.filename)
            || !fs::symlink_metadata(&download.path)
                .map_err(io)?
                .file_type()
                .is_file()
        {
            return Err("更新包路径已变更".into());
        }
        stream(
            File::open(&download.path).map_err(io)?,
            candidate,
            |_, _| Ok(()),
        )
    }
    pub fn launch(&self, download: &Download) -> Result<()> {
        // Keep Windows setup immutable while the shell is handling UAC.
        #[cfg(windows)]
        let _guard = {
            use std::os::windows::fs::OpenOptionsExt;
            File::options()
                .read(true)
                .share_mode(1 /* FILE_SHARE_READ */)
                .open(&download.path)
                .map_err(io)?
        };
        self.verify_download(download)?;
        download.candidate.kind.open(&download.path)
    }
}

fn stream(
    mut reader: impl Read,
    candidate: &Candidate,
    mut accept: impl FnMut(&[u8], u64) -> Result<()>,
) -> Result<()> {
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    let mut total = 0;
    loop {
        let n = reader.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > candidate.size {
            return Err("更新包超过已签名大小".into());
        }
        hash.update(&buf[..n]);
        accept(&buf[..n], total)?;
    }
    if total != candidate.size || hex(&hash.finalize()) != candidate.sha256 {
        return Err("安装包大小或 SHA256 校验失败".into());
    }
    Ok(())
}
fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    use std::fmt::Write;
    for b in bytes {
        write!(text, "{b:02x}").unwrap();
    }
    text
}

#[cfg(test)]
mod tests;
