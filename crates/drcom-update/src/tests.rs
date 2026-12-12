use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use std::{net::TcpListener, sync::atomic::Ordering, thread};
use tempfile::TempDir;

const PAYLOAD: &[u8] = b"synthetic package";
fn client() -> (TempDir, UpdateClient, Ed25519KeyPair) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = UpdateClient::new(dir.path().into(), Settings::default()).unwrap();
    let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    c.key = Some(pair.public_key().as_ref().to_vec());
    (dir, c, pair)
}

fn release(version: &str) -> Value {
    use InstallKind::*;
    let mut assets = vec![];
    for target in [
        "x86_64-pc-windows-msvc",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    ] {
        for kind in [Setup, Portable, Deb, Rpm, TarGz, Dmg, AppTarGz, Cli] {
            if let Some(filename) = kind.filename(target, version) {
                assets.push(json!({"target":target,"filename":filename,"kind":kind,"size":PAYLOAD.len(),"sha256":hex(&Sha256::digest(PAYLOAD))}))
            }
        }
    }
    assert_eq!(assets.len(), 17);
    json!({"version":version,"channel":"stable","repository":REPO,"published_at":"2026-12-12T00:00:00Z","revision":"1".repeat(40),"release_notes":"notes","assets":assets})
}
fn envelope(pair: &Ed25519KeyPair, m: Value) -> Value {
    let payload = serde_json::to_vec_pretty(&m).unwrap();
    json!({"key_id":"release-2026-01","schema":1,"payload":STANDARD.encode(&payload),"signature":STANDARD.encode(pair.sign(&payload).as_ref())})
}
fn server(status: &str, body: &[u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let bytes = body.to_owned();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut input = [0; 4096];
        let n = stream.read(&mut input).unwrap();
        assert!(
            String::from_utf8_lossy(&input[..n])
                .starts_with(&format!("GET /https://github.com/{REPO}/releases/"))
        );
        stream.write_all(response.as_bytes()).unwrap();
        let _ = stream.write_all(&bytes);
    });
    format!("http://{address}")
}
fn ok(bytes: &[u8]) -> String {
    server("200 OK", bytes)
}

#[test]
fn falls_back_independently_and_rechecks_cached_file_before_launch() {
    let (dir, mut c, pair) = client();
    let cancel = AtomicBool::new(false);
    let signed = envelope(&pair, release("9.8.7"));
    c.endpoints = vec![
        server("429 Too Many Requests", b""),
        ok(b"<html>"),
        ok(signed.to_string().as_bytes()),
    ];
    let candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    assert_eq!(candidate.source, c.endpoints[2]);
    c.endpoints = vec![ok(&[0; PAYLOAD.len()]), ok(PAYLOAD)];
    let mut last = 0;
    let downloaded = c.download(&candidate, &cancel, |n, _, _| last = n).unwrap();
    assert_eq!(last, PAYLOAD.len() as u64);
    assert_eq!(downloaded.source, c.endpoints[1]);
    c.endpoints.clear();
    assert_eq!(
        c.cached(InstallKind::Cli).unwrap().unwrap().path,
        downloaded.path
    );
    assert!(c.cached(InstallKind::available()[0]).unwrap().is_none());
    assert_eq!(fs::read_dir(dir.path().join("updates")).unwrap().count(), 1);
    fs::write(&downloaded.path, vec![0; PAYLOAD.len()]).unwrap();
    assert!(c.verify_download(&downloaded).is_err());
    assert!(c.cached(InstallKind::Cli).is_err());
}

#[test]
fn cleanup_on_cancel_digest_error_and_all_sources_failed() {
    let (dir, mut c, pair) = client();
    let cancel = AtomicBool::new(false);
    c.endpoints = vec![ok(envelope(&pair, release("9.8.7")).to_string().as_bytes())];
    let candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    c.endpoints = vec![ok(&[0; PAYLOAD.len()]), server("500 Error", b"")];
    assert!(c.download(&candidate, &cancel, |_, _, _| {}).is_err());
    c.endpoints = vec![ok(PAYLOAD)];
    assert!(
        c.download(&candidate, &cancel, |_, _, _| cancel
            .store(true, Ordering::Release))
            .unwrap_err()
            .contains("取消")
    );
    assert_eq!(fs::read_dir(dir.path().join("updates")).unwrap().count(), 0);
    assert!(
        c.check(InstallKind::Cli, &cancel)
            .unwrap_err()
            .contains("取消")
    );
}

#[test]
fn verifies_raw_signature_before_parsing_and_pins_release_contents() {
    let (_dir, mut c, pair) = client();
    let cancel = AtomicBool::new(false);
    let valid = envelope(&pair, release("9.8.7"));
    let mut bad = valid.clone();
    bad["payload"] = json!(STANDARD.encode(b"not a JSON document"));
    c.endpoints = vec![ok(bad.to_string().as_bytes())];
    assert!(
        c.check(InstallKind::Cli, &cancel)
            .unwrap_err()
            .contains("签名")
    );
    assert!(c.state().unwrap().last_signature_failure.is_some());
    let mut wrong = release("9.8.7");
    wrong["assets"][0]["target"] = json!("aarch64-unknown-linux-gnu");
    let mut wrong_name = release("9.8.7");
    wrong_name["assets"][1]["filename"] = json!("../bad.zip");
    let mut bad_time = release("9.8.7");
    bad_time["published_at"] = json!("not-a-timestamp");
    for m in [
        wrong,
        wrong_name,
        bad_time,
        release("1.0.0"),
        release("9.8.9-beta.1"),
    ] {
        c.endpoints = vec![ok(envelope(&pair, m).to_string().as_bytes())];
        assert!(c.check(InstallKind::Cli, &cancel).is_err());
    }
    c.endpoints = vec![ok(valid.to_string().as_bytes())];
    assert!(c.check(InstallKind::Cli, &cancel).unwrap().is_some());
    let mut altered = release("9.8.7");
    altered["release_notes"] = json!("different");
    for m in [altered, release("9.8.6")] {
        c.endpoints = vec![ok(envelope(&pair, m).to_string().as_bytes())];
        assert!(c.check(InstallKind::Cli, &cancel).is_err());
    }
}

#[test]
fn only_opted_in_https_mirrors_and_no_secrets() {
    let (dir, mut c, _pair) = client();
    for mirror in [
        "http://a",
        "https://mirror.example/token/..",
        "https://user:password@a",
        "https://a?token=123",
        "https://a/#secret",
        "https://a/secret",
    ] {
        c.settings.mirror = mirror.into();
        assert!(c.settings.save(dir.path()).is_err());
    }
    c.settings.mirror = "https://mirror.example".into();
    assert_eq!(c.source_list().unwrap().len(), 1);
    c.settings.mirrors_enabled = true;
    c.settings.save(dir.path()).unwrap();
    assert_eq!(Settings::load(dir.path()).unwrap(), c.settings);
    assert_eq!(c.source_list().unwrap().len(), 2);
}

#[test]
fn semantic_versions_and_signature_key_selection_survive_restart() {
    let (dir, mut c, pair) = client();
    let cancel = AtomicBool::new(false);
    let current = envelope(&pair, release(env!("CARGO_PKG_VERSION")));
    c.endpoints = vec![ok(current.to_string().as_bytes())];
    assert!(c.check(InstallKind::Cli, &cancel).unwrap().is_none());
    let signed = envelope(&pair, release("9.10.0"));
    let mut unknown = signed.clone();
    unknown["key_id"] = json!("attacker");
    c.endpoints = vec![ok(unknown.to_string().as_bytes())];
    assert!(c.check(InstallKind::Cli, &cancel).is_err());
    c.endpoints = vec![ok(signed.to_string().as_bytes())];
    let candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    let mut fresh = UpdateClient::new(dir.path().into(), Settings::default()).unwrap();
    fresh.key = c.key.clone();
    fresh.endpoints = vec![ok(envelope(&pair, release("9.9.9")).to_string().as_bytes())];
    assert!(fresh.check(InstallKind::Cli, &cancel).is_err());
    let mut unsafe_candidate = candidate;
    unsafe_candidate.filename = "../outside.dat".into();
    assert!(
        fresh
            .download(&unsafe_candidate, &cancel, |_, _, _| {})
            .is_err()
    );
    assert!(!dir.path().join("outside.dat").exists());
}

#[test]
fn rejects_incomplete_release_and_invalid_digests_before_download() {
    let (_dir, mut c, pair) = client();
    let mut incomplete = release("9.8.7");
    incomplete["assets"].as_array_mut().unwrap().pop();
    let mut duplicate = release("9.8.7");
    duplicate["assets"][0] = duplicate["assets"][1].clone();
    let mut digest = release("9.8.7");
    digest["assets"][0]["sha256"] = json!("z".repeat(64));
    let mut zero = release("9.8.7");
    zero["assets"][0]["size"] = json!(0);
    let mut foreign = release("9.8.7");
    foreign["repository"] = json!("other/repo");
    for m in [incomplete, duplicate, zero, digest, foreign] {
        c.endpoints = vec![ok(envelope(&pair, m).to_string().as_bytes())];
        assert!(c.check(InstallKind::Cli, &AtomicBool::new(false)).is_err());
    }
    assert!(c.state().unwrap().highest.is_empty());
}

#[test]
fn scheduler_honors_disable_and_backoff() {
    let (_dir, mut c, _pair) = client();
    assert_eq!(c.auto_delay().unwrap().as_secs(), 30);
    for n in [1800, 7200, 21600, 86400] {
        c.record_attempt(n == 86400).unwrap();
        assert!((n - 3..=n).contains(&c.auto_delay().unwrap().as_secs()));
    }
    c.settings.auto_check = false;
    assert_eq!(c.auto_delay(), None);
}
