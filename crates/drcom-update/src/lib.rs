#![deny(unsafe_code)]
//! No account or network-session dependencies. Blocking I/O belongs on a worker.
mod package;
mod release;
mod transport;
pub use package::InstallKind;
use package::TARGET;
use release::Package;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use transport::{check_cancel, request, sources};

type Result<T> = std::result::Result<T, String>;
const REPO: &str = "ZincGluxx/drcom-rs";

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
    package: Package,
    #[serde(skip)]
    from_cache: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub candidate: Candidate,
    pub path: PathBuf,
    pub source: String,
}

impl Download {
    /// Digest of the downloaded package, already verified against the release.
    pub fn verified_sha256(&self) -> &str {
        &self.candidate.package.sha256
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    highest: String,
    retry_at: u64,
    failures: u32,
    packages: std::collections::BTreeMap<String, Package>,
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
    endpoints: Vec<String>,
}

impl UpdateClient {
    pub fn new(dir: PathBuf, settings: Settings) -> Result<Self> {
        sources(&settings)?;
        Ok(Self {
            dir,
            settings,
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

    pub fn check(&self, kind: InstallKind, cancel: &AtomicBool) -> Result<Option<Candidate>> {
        // Metadata and checksums always come from GitHub, even if the user
        // opted into a binary download mirror.
        #[cfg(not(test))]
        let origin = transport::Source::Github;
        #[cfg(test)]
        let origin = self.source_list()?.remove(0);
        let Some(candidate) = release::latest(&origin, kind, cancel)? else {
            return Ok(None);
        };
        self.modify(|state| {
            check_cancel(cancel)?;
            if !state.highest.is_empty()
                && state
                    .highest
                    .parse::<semver::Version>()
                    .map_err(|_| "更新版本记录损坏")?
                    > candidate
                        .version
                        .parse::<semver::Version>()
                        .map_err(|_| "发布版本号无效")?
            {
                return Err("GitHub 最新版本低于已检查的版本".into());
            }
            if state.highest != candidate.version {
                state.sources.clear();
                state.packages.clear();
                state.highest.clone_from(&candidate.version);
            }
            if state
                .packages
                .get(&candidate.filename)
                .is_some_and(|old| old != &candidate.package)
            {
                return Err("相同版本的安装包已发生变化".into());
            }
            state
                .packages
                .insert(candidate.filename.clone(), candidate.package.clone());
            Ok(Some(candidate))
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

    fn validate(state: &State, c: &Candidate) -> Result<()> {
        if c.version != state.highest
            || !c.package.matches(&c.version)
            || c.size != c.package.size
            || c.kind.filename(TARGET, &c.version).as_ref() != Some(&c.filename)
            || state.packages.get(&c.filename) != Some(&c.package)
        {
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
        if candidate.from_cache {
            return Err("请先从 GitHub 重新检查更新".into());
        }
        Self::validate(&self.state()?, candidate)?;
        let dir = self.dir.join("updates");
        private_dir(&dir)?;
        let path = dir.join(&candidate.filename);
        let url = format!(
            "https://github.com/{REPO}/releases/download/{}/{}",
            candidate.package.tag, candidate.filename
        );
        self.fallback(cancel, |source| {
            let response = request(source, &url, Duration::from_secs(30), cancel)?;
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
                Self::validate(state, candidate)?;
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
        let state = self.state()?;
        if state.highest.is_empty()
            || state
                .highest
                .parse::<semver::Version>()
                .map_err(|_| "更新版本记录损坏")?
                <= release::current()?
        {
            return Ok(None);
        }
        let Some(filename) = kind.filename(TARGET, &state.highest) else {
            return Ok(None);
        };
        let Some(package) = state.packages.get(&filename).cloned() else {
            return Ok(None);
        };
        let Some(source) = state.sources.get(&filename).cloned() else {
            return Ok(None);
        };
        let candidate = Candidate {
            version: state.highest,
            notes: String::new(),
            size: package.size,
            source: source.clone(),
            kind,
            filename,
            package,
            from_cache: true,
        };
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
        Self::validate(&self.state()?, candidate)?;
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
    // Local state alone cannot authorize launching a downloaded installer.
    pub fn prepare_install(&self, mut download: Download, cancel: &AtomicBool) -> Result<Download> {
        check_cancel(cancel)?;
        if download.candidate.from_cache {
            let fresh = self
                .check(download.candidate.kind, cancel)?
                .filter(|c| {
                    c.filename == download.candidate.filename
                        && c.package == download.candidate.package
                })
                .ok_or("GitHub 发布内容已变化，请重新检查更新")?;
            download.candidate = fresh;
        }
        self.verify_download(&download)?;
        check_cancel(cancel)?;
        Ok(download)
    }
    pub fn launch(&self, download: &Download) -> Result<()> {
        if download.candidate.from_cache {
            return Err("请先通过 GitHub 复核缓存的安装包".into());
        }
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
            return Err("更新包超过GitHub 标注的大小".into());
        }
        hash.update(&buf[..n]);
        accept(&buf[..n], total)?;
    }
    if total != candidate.size || hex(&hash.finalize()) != candidate.package.sha256 {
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
