use super::*;
use serde_json::json;
use std::{net::TcpListener, sync::atomic::AtomicBool, thread};
use tempfile::TempDir;

const PAYLOAD: &[u8] = b"synthetic package";

// Serve one response per expected URL. An unexpected request fails the client.
fn fixture(responses: Vec<(String, Vec<u8>)>) -> String {
    fixture_with_status(
        responses
            .into_iter()
            .map(|(path, body)| (path, 200, body))
            .collect(),
    )
}

fn fixture_with_status(responses: Vec<(String, u16, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for (path, status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            use std::io::{BufRead, BufReader};
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(&format!("GET /{path} ")));
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{address}")
}

fn api() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/latest")
}

fn asset() -> String {
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    format!("https://github.com/{REPO}/releases/download/v9.8.7/{filename}")
}

fn metadata(body: Vec<u8>) -> String {
    fixture(vec![(api(), body)])
}

fn binary(bytes: &[u8]) -> String {
    fixture(vec![(asset(), bytes.to_vec())])
}

fn release(version: &str, filename: &str) -> Vec<u8> {
    json!({
        "tag_name": format!("v{version}"),
        "draft": false,
        "prerelease": false,
        "body": "notes",
        "assets": [{
            "name": filename,
            "size": PAYLOAD.len(),
            "digest": format!("sha256:{}", hex(&Sha256::digest(PAYLOAD)))
        }]
    })
    .to_string()
    .into_bytes()
}

fn client() -> (TempDir, UpdateClient) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    (dir, UpdateClient::new(path, Settings::default()).unwrap())
}

#[test]
fn retries_gateway_failure_but_not_access_denial() {
    let (_dir, mut c) = client();
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    let cancel = AtomicBool::new(false);
    c.endpoints = vec![fixture_with_status(vec![
        (api(), 503, vec![]),
        (api(), 200, release("9.8.7", &filename)),
    ])];
    let candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    c.endpoints = vec![fixture_with_status(vec![
        (asset(), 502, vec![]),
        (asset(), 200, PAYLOAD.to_vec()),
    ])];
    c.download(&candidate, &cancel, |_, _, _| {}).unwrap();
    c.endpoints = vec![fixture_with_status(vec![(api(), 403, vec![])])];
    assert_eq!(c.check(InstallKind::Cli, &cancel).unwrap_err(), "HTTP 403");
}

#[test]
fn gateway_retries_stop_after_five_attempts() {
    let (_dir, mut c) = client();
    let mut responses = vec![(api(), 503, vec![]); 4];
    responses.push((api(), 504, vec![]));
    c.endpoints = vec![fixture_with_status(responses)];
    assert_eq!(
        c.check(InstallKind::Cli, &AtomicBool::new(false))
            .unwrap_err(),
        "HTTP 504"
    );
}

#[test]
fn checks_github_release_without_a_signature() {
    let (dir, mut client) = client();
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    client.endpoints = vec![metadata(release("9.8.7", &filename))];
    let candidate = client
        .check(InstallKind::Cli, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    assert_eq!(candidate.package.sha256, hex(&Sha256::digest(PAYLOAD)));
    assert!(!candidate.from_cache);
    assert_eq!(candidate.source, client.endpoints[0]);
    assert!(dir.path().join("update-state.json").exists());
}

#[test]
fn downloads_and_rejects_tampering() {
    let (dir, mut client) = client();
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    client.endpoints = vec![metadata(release("9.8.7", &filename))];
    let candidate = client
        .check(InstallKind::Cli, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    client.endpoints = vec![binary(&[0; PAYLOAD.len()]), binary(PAYLOAD)];
    let download = client
        .download(&candidate, &AtomicBool::new(false), |_, _, _| {})
        .unwrap();
    assert_eq!(download.source, client.endpoints[1]);
    assert_eq!(std::fs::read(&download.path).unwrap(), PAYLOAD);
    std::fs::write(&download.path, b"tampered").unwrap();
    assert!(client.verify_download(&download).is_err());
    assert_eq!(
        std::fs::read_dir(dir.path().join("updates"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn cached_packages_require_a_fresh_github_check_before_install() {
    let (_dir, mut client) = client();
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    client.endpoints = vec![metadata(release("9.8.7", &filename))];
    let candidate = client
        .check(InstallKind::Cli, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    client.endpoints = vec![binary(PAYLOAD)];
    let download = client
        .download(&candidate, &AtomicBool::new(false), |_, _, _| {})
        .unwrap();
    let mut restarted = UpdateClient::new(client.dir.clone(), Settings::default()).unwrap();
    restarted.endpoints = vec![metadata(release("9.8.7", &filename))];
    let cached = restarted.cached(InstallKind::Cli).unwrap().unwrap();
    assert!(cached.candidate.from_cache);
    assert!(restarted.launch(&cached).is_err());
    let fresh = restarted
        .prepare_install(cached, &AtomicBool::new(false))
        .unwrap();
    assert!(!fresh.candidate.from_cache);
    assert_eq!(fresh.path, download.path);
}

#[test]
fn rejects_unstable_versions_and_invalid_sizes() {
    let (_dir, mut client) = client();
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    let mut draft: serde_json::Value =
        serde_json::from_slice(&release("9.8.7", &filename)).unwrap();
    draft["draft"] = json!(true);
    for body in [
        draft.to_string().into_bytes(),
        release(
            "9.8.7-beta.1",
            &InstallKind::Cli.filename(TARGET, "9.8.7-beta.1").unwrap(),
        ),
        release(
            "9.8.7+build",
            &InstallKind::Cli.filename(TARGET, "9.8.7+build").unwrap(),
        ),
    ] {
        client.endpoints = vec![metadata(body)];
        assert!(
            client
                .check(InstallKind::Cli, &AtomicBool::new(false))
                .is_err()
        );
    }
    draft["draft"] = json!(false);
    for size in [0, 512 * 1024 * 1024 + 1] {
        draft["assets"][0]["size"] = json!(size);
        client.endpoints = vec![metadata(draft.to_string().into_bytes())];
        assert!(
            client
                .check(InstallKind::Cli, &AtomicBool::new(false))
                .is_err()
        );
    }
}

#[test]
fn stale_cached_package_is_not_silently_replaced_at_install() {
    let (_dir, mut c) = client();
    let cancel = AtomicBool::new(false);
    let filename = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    c.endpoints = vec![metadata(release("9.8.7", &filename))];
    let candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    c.endpoints = vec![binary(PAYLOAD)];
    c.download(&candidate, &cancel, |_, _, _| {}).unwrap();
    let cached = c.cached(InstallKind::Cli).unwrap().unwrap();
    let newer = InstallKind::Cli.filename(TARGET, "9.9.0").unwrap();
    c.endpoints = vec![metadata(release("9.9.0", &newer))];
    assert!(c.prepare_install(cached, &cancel).is_err());
    assert!(c.cached(InstallKind::Cli).unwrap().is_none());
}

#[test]
fn fallback_digest_is_bound_to_the_official_filename() {
    let (_dir, mut c) = client();
    let name = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    let mut data: serde_json::Value = serde_json::from_slice(&release("9.8.7", &name)).unwrap();
    data["assets"][0]["digest"] = json!(null);
    for file in ["evil.zip", &name] {
        let line = format!("{}  {file}", hex(&Sha256::digest(PAYLOAD)));
        c.endpoints = vec![fixture(vec![
            (api(), data.to_string().into_bytes()),
            (format!("{}.sha256", asset()), line.into_bytes()),
        ])];
        let result = c.check(InstallKind::Cli, &AtomicBool::new(false));
        assert_eq!(result.is_ok(), file == name);
    }
}

#[test]
fn invalid_official_metadata_never_falls_back_to_a_mirror() {
    let (_dir, mut c) = client();
    let name = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    let original: serde_json::Value = serde_json::from_slice(&release("9.8.7", &name)).unwrap();
    let mut bad = original.clone();
    bad["assets"][0]["digest"] = json!("sha256:broken");
    let mut duplicate = original.clone();
    duplicate["assets"]
        .as_array_mut()
        .unwrap()
        .push(original["assets"][0].clone());
    let mut prerelease = original.clone();
    prerelease["prerelease"] = json!(true);
    for body in [
        b"<html>".to_vec(),
        release("9.8.7", "../wrong.zip"),
        duplicate.to_string().into_bytes(),
        prerelease.to_string().into_bytes(),
        bad.to_string().into_bytes(),
    ] {
        c.endpoints = vec![metadata(body), "http://127.0.0.1:0".into()];
        let error = c
            .check(InstallKind::Cli, &AtomicBool::new(false))
            .unwrap_err();
        assert!(!error.contains(&c.endpoints[1]));
    }
    assert!(c.state().unwrap().highest.is_empty());
}

#[test]
fn handles_newer_local_build_and_pins_version_and_hash_across_restart() {
    let (dir, mut c) = client();
    let cancel = AtomicBool::new(false);
    for version in ["1.0.0", env!("CARGO_PKG_VERSION")] {
        c.endpoints = vec![metadata(release(version, "legacy.zip"))];
        assert!(c.check(InstallKind::Cli, &cancel).unwrap().is_none());
    }
    let name = InstallKind::Cli.filename(TARGET, "9.10.0").unwrap();
    c.endpoints = vec![metadata(release("9.10.0", &name))];
    let mut candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    candidate.filename = "../outside.dat".into();
    assert!(c.download(&candidate, &cancel, |_, _, _| {}).is_err());
    let mut restarted = UpdateClient::new(dir.path().into(), Settings::default()).unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&release("9.10.0", &name)).unwrap();
    changed["assets"][0]["digest"] = json!(format!("sha256:{}", "a".repeat(64)));
    for body in [
        release(
            "9.9.9",
            &InstallKind::Cli.filename(TARGET, "9.9.9").unwrap(),
        ),
        changed.to_string().into_bytes(),
    ] {
        restarted.endpoints = vec![metadata(body)];
        assert!(restarted.check(InstallKind::Cli, &cancel).is_err());
    }
}

#[test]
fn cancelled_or_corrupt_download_leaves_no_partial_file() {
    let (dir, mut c) = client();
    let cancel = AtomicBool::new(false);
    let name = InstallKind::Cli.filename(TARGET, "9.8.7").unwrap();
    c.endpoints = vec![metadata(release("9.8.7", &name))];
    let candidate = c.check(InstallKind::Cli, &cancel).unwrap().unwrap();
    c.endpoints = vec![binary(&[0; PAYLOAD.len()])];
    assert!(c.download(&candidate, &cancel, |_, _, _| {}).is_err());
    c.endpoints = vec![binary(PAYLOAD)];
    assert!(
        c.download(&candidate, &cancel, |_, _, _| cancel
            .store(true, std::sync::atomic::Ordering::Release))
            .unwrap_err()
            .contains("取消")
    );
    assert_eq!(fs::read_dir(dir.path().join("updates")).unwrap().count(), 0);
}

#[test]
fn only_opted_in_https_mirrors_and_no_secrets() {
    let (dir, mut c) = client();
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
fn scheduler_honors_disable_and_backoff() {
    let (_dir, mut c) = client();
    assert_eq!(c.auto_delay().unwrap().as_secs(), 30);
    for n in [1800, 7200, 21600, 86400] {
        c.record_attempt(n == 86400).unwrap();
        assert!((n - 3..=n).contains(&c.auto_delay().unwrap().as_secs()));
    }
    c.settings.auto_check = false;
    assert_eq!(c.auto_delay(), None);
}
