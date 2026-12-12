use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;

pub(super) const PRIMARY: &str = "release-2026-01";
pub(super) const NEXT: &str = "release-2027-01";
pub(super) const BAD_SIGNATURE: &str = "更新清单签名无效";

pub(super) fn release_key(key_id: &str) -> Result<Vec<u8>> {
    // No environment, filesystem or network override at runtime.
    let key = match key_id {
        PRIMARY => option_env!("DRCOM_RELEASE_PUBLIC_KEY_B64"),
        NEXT => option_env!("DRCOM_RELEASE_NEXT_PUBLIC_KEY_B64"),
        _ => return Err("未知的发布密钥".into()),
    }
    .unwrap_or_default();
    STANDARD
        .decode(key)
        .ok()
        .filter(|bytes| bytes.len() == 32 && bytes.iter().any(|v| *v != 0))
        .ok_or_else(|| "此构建未内置发布公钥，无法验证更新".into())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Envelope {
    schema: u32,
    pub(super) key_id: String,
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
struct Manifest {
    repository: String,
    version: String,
    channel: String,
    release_notes: String,
    revision: String,
    published_at: String,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    target: String,
    kind: InstallKind,
    filename: String,
    size: u64,
    sha256: String,
}

pub(super) fn verified_release(
    envelope: Envelope,
    key: &[u8],
    state: &mut State,
    kind: InstallKind,
    source: &str,
) -> Result<Option<Candidate>> {
    if envelope.schema != 1
        || !matches!(envelope.key_id.as_str(), PRIMARY | NEXT)
        || envelope.payload.len() > MAX_MANIFEST as usize
    {
        return Err("未知的清单格式或发布密钥".into());
    }
    let payload = STANDARD
        .decode(&envelope.payload)
        .map_err(|_| "清单编码无效")?;
    let signature = STANDARD
        .decode(&envelope.signature)
        .map_err(|_| BAD_SIGNATURE)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&payload, &signature)
        .map_err(|_| BAD_SIGNATURE)?;
    let m: Manifest = serde_json::from_slice(&payload).map_err(|_| "更新清单内容无效")?;
    let version = Version::parse(&m.version).map_err(|_| "版本号无效")?;
    if m.repository != REPO
        || m.channel != "stable"
        || !version.pre.is_empty()
        || !version.build.is_empty()
        || m.revision.len() != 40
        || !m.revision.bytes().all(|b| b.is_ascii_hexdigit())
        || chrono::DateTime::parse_from_rfc3339(&m.published_at).is_err()
    {
        return Err("仅接受本项目的正式版本".into());
    }
    let digest = hex(&Sha256::digest(&payload));
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| "当前版本号无效")?;
    if version < current {
        return Err("拒绝低于当前版本的更新清单".into());
    }
    if !state.highest.is_empty() {
        let highest = Version::parse(&state.highest).map_err(|_| "更新版本记录损坏")?;
        if version < highest || (version == highest && state.payload_sha256 != digest) {
            return Err("更新清单回退或相同版本的内容发生变化".into());
        }
    }
    let mut names = std::collections::HashSet::new();
    let mut selected = None;
    for asset in &m.assets {
        if !(1..=512 * 1024 * 1024).contains(&asset.size)
            || asset.sha256.len() != 64
            || !asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || asset.kind.filename(&asset.target, &m.version).as_ref() != Some(&asset.filename)
            || !names.insert(&asset.filename)
        {
            return Err("安装包名称、大小、摘要或目标架构无效".into());
        }
        if asset.target == TARGET && asset.kind == kind {
            selected = Some(asset)
        }
    }
    if names.len() != 17 {
        return Err("发布资产清单不完整".into());
    }
    let asset = selected.ok_or("找不到本机架构及分发类型的更新包")?;
    if state.highest != m.version {
        state.sources.clear()
    }
    state.highest = m.version.clone();
    state.payload_sha256 = digest;
    state.envelope = Some(envelope.clone());
    Ok((version > current).then(|| Candidate {
        version: m.version,
        notes: m.release_notes,
        size: asset.size,
        source: source.into(),
        kind,
        filename: asset.filename.clone(),
        envelope,
        sha256: asset.sha256.to_ascii_lowercase(),
    }))
}
