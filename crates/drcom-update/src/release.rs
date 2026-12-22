use super::*;
use semver::Version;
use transport::Source;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

// Never use a filename, path or URL supplied by the release or by local state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Package {
    pub tag: String,
    pub size: u64,
    pub sha256: String,
}

fn stable(tag: &str) -> Result<Version> {
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .map_err(|_| "GitHub 发布版本号无效")?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err("仅接受正式版本".into());
    }
    Ok(version)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn current() -> Result<Version> {
    Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| "当前版本号无效".into())
}

fn fetch(source: &Source, url: &str, limit: u64, cancel: &AtomicBool) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    let mut bytes = Vec::new();
    request(source, url, Duration::from_secs(10), cancel)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    check_cancel(cancel)?;
    if bytes.len() as u64 > limit {
        return Err("GitHub 发布信息过大".into());
    }
    Ok(bytes)
}

fn checksum(bytes: &[u8], filename: &str) -> Result<String> {
    let mut parts = std::str::from_utf8(bytes)
        .map_err(|_| "摘要文件编码无效")?
        .split_ascii_whitespace();
    let hash = parts.next().unwrap_or_default();
    if !valid_digest(hash)
        || parts
            .next()
            .is_none_or(|name| name.strip_prefix('*').unwrap_or(name) != filename)
        || parts.next().is_some()
    {
        return Err("官方 SHA256 摘要或文件名无效".into());
    }
    Ok(hash.to_ascii_lowercase())
}

impl Package {
    pub(super) fn matches(&self, version: &str) -> bool {
        self.tag.strip_prefix('v').unwrap_or(&self.tag) == version
            && (1..=512 * 1024 * 1024).contains(&self.size)
            && valid_digest(&self.sha256)
    }
}

pub(super) fn latest(
    source: &Source,
    kind: InstallKind,
    cancel: &AtomicBool,
) -> Result<Option<Candidate>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let bytes = fetch(source, &url, 1024 * 1024, cancel)?;
    let release: Release =
        serde_json::from_slice(&bytes).map_err(|_| "GitHub 未返回有效的发布信息")?;
    if release.draft || release.prerelease {
        return Err("仅接受 GitHub 上已发布的正式版本".into());
    }
    let version = stable(&release.tag_name)?;
    // A development build can be ahead of the public release.
    if version <= current()? {
        return Ok(None);
    }
    let version = version.to_string();
    let filename = kind
        .filename(TARGET, &version)
        .ok_or("本机不支持这种安装包")?;
    let mut matching = release.assets.iter().filter(|a| a.name == filename);
    let asset = matching
        .next()
        .ok_or("GitHub 上没有对应本机平台及分发类型的更新包")?;
    if matching.next().is_some() || !(1..=512 * 1024 * 1024).contains(&asset.size) {
        return Err("安装包重复或大小无效".into());
    }
    let tag = release.tag_name;
    let sha256 = match &asset.digest {
        Some(digest) => digest
            .strip_prefix("sha256:")
            .filter(|s| valid_digest(s))
            .ok_or("GitHub 返回的 SHA256 无效")?
            .to_ascii_lowercase(),
        None => {
            let url =
                format!("https://github.com/{REPO}/releases/download/{tag}/{filename}.sha256");
            checksum(&fetch(source, &url, 4096, cancel)?, &filename)?
        }
    };
    Ok(Some(Candidate {
        version,
        notes: release.body.unwrap_or_default(),
        size: asset.size,
        source: source.label(),
        kind,
        filename,
        package: Package {
            tag,
            size: asset.size,
            sha256,
        },
        from_cache: false,
    }))
}
