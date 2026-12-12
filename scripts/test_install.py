#!/usr/bin/env python3
"""Linux-only offline installer integration test; never touches the real HOME."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import os
import re
from pathlib import Path
import subprocess
import tempfile
import threading
import ssl
import shutil
from unittest.mock import patch
from test_update_release import generate_key

import package


def main():
    if not os.sys.platform.startswith("linux"):
        raise SystemExit("Run this integration test on Linux")
    with tempfile.TemporaryDirectory(prefix="drcom-install-test-") as temp:
        root = Path(temp)
        assets = root / "assets"
        assets.mkdir()
        arch = os.uname().machine
        stem = f"drcom-campus-linux-{arch}-v9.8.7"
        stage = root / stem
        stage.mkdir()
        for binary in package.BINS:
            package.write_text(stage / binary, "#!/bin/sh\nexit 0\n")
            (stage / binary).chmod(0o755)
        package.copy(package.ROOT / "packaging/install.sh", stage / "install.sh", executable=True)
        package.copy(package.ROOT / "packaging/drcom-campus.desktop", stage / "drcom-campus.desktop")
        package.copy(package.ROOT / "crates/drcom-gui/assets/icon-128.png",
                     stage / "share/icons/hicolor/128x128/apps/drcom-campus.png")
        package.stage_common(stage, package.ROOT, "9.8.7", f"{arch}-unknown-linux-gnu", "a" * 40)
        archive = assets / (stem + ".tar.gz")
        package.tar_tree(stage, archive)
        for name in package.expected_assets("9.8.7"):
            if name != archive.name:
                (assets / name).write_bytes(name.encode())
        package.write_checksums(list(assets.iterdir()), assets)
        keys = generate_key()
        with patch.dict(os.environ, keys):
            package.signed_manifest(assets, "9.8.7", "a" * 40, True)
        # Pin the ephemeral fixture's public key in a private copy of the script.
        key = keys["DRCOM_RELEASE_PUBLIC_KEY_B64"]
        script = root / "install.sh"
        script.write_text(re.sub(r"(?m)^release_key_b64='[^']*'$", f"release_key_b64='{key}'",
                                 (package.ROOT / "install.sh").read_text()))
        cert, private = root / "cert.pem", root / "key.pem"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                        "-days", "1", "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
                        "-keyout", str(private), "-out", str(cert)], check=True, stderr=subprocess.DEVNULL)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(str(cert), str(private))
        handler = partial(SimpleHTTPRequestHandler, directory=str(assets))
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        home = root / "home with spaces"
        home.mkdir()
        env = {**os.environ, "HOME": str(home), "XDG_DATA_HOME": str(home / "data"),
               "XDG_CONFIG_HOME": str(home / "config"), "XDG_BIN_HOME": str(home / "bin"),
               "CURL_CA_BUNDLE": str(cert), "NO_PROXY": "127.0.0.1",
               "DRCOM_INSTALL_BASE_URL": f"https://127.0.0.1:{server.server_port}"}
        installer = ["bash", str(script), "--version", "9.8.7", "--no-modify-path"]
        try:
            subprocess.run(installer + ["--autostart"], env=env, check=True)
            for binary in package.BINS:
                assert (home / "bin" / binary).is_file(), binary
            marker = home / "bin/drcom-campus.build-info.json"
            assert marker.read_bytes() == (stage / "BUILD-INFO.json").read_bytes()
            entry = home / "data/applications/drcom-campus.desktop"
            assert f'Exec="{home}/bin/drcom-campus"' in entry.read_text()
            if os.environ.get("GITHUB_ACTIONS") or shutil.which("desktop-file-validate"):
                subprocess.run(["desktop-file-validate", str(entry)], check=True)
            else:
                print("Skipping desktop-file-validate (not installed)")
            assert (home / "config/autostart/drcom-campus.desktop").is_file()
            # Installing twice is safe. --no-autostart must not delete an existing entry.
            subprocess.run(installer + ["--no-autostart"], env=env, check=True)
            assert (home / "config/autostart/drcom-campus.desktop").is_file()
            autostart = home / "config/autostart/drcom-campus.desktop"
            autostart.write_text(autostart.read_text() + "Hidden=true\nX-GNOME-Autostart-enabled=false\n")
            disabled = autostart.read_bytes()
            subprocess.run(installer, env=env, check=True)
            assert autostart.read_bytes() == disabled, "Normal upgrade re-enabled disabled autostart"
            credentials = home / "data/drcom-campus/preferences.dat"
            package.write_text(credentials, "retained test credential placeholder")
            subprocess.run(["bash", str(package.ROOT / "install.sh"), "--uninstall"], env=env, check=True)
            assert credentials.is_file()
            assert not any((home / "bin" / binary).exists() for binary in package.BINS)
            assert not marker.exists()
            # Tampering must stop before install; missing manifest is also a hard failure.
            archive.write_bytes(b"tampered archive")
            assert subprocess.run(installer, env=env).returncode != 0
            assert not (home / "bin/drcom-campus").exists()
            (assets / "update-v1.json").unlink()
            assert subprocess.run(installer, env=env).returncode != 0
            assert subprocess.run(installer, env={**env, "DRCOM_INSTALL_BASE_URL": "http://127.0.0.1"}).returncode != 0
            legacy_stage = stage.rename(root / stem.replace("9.8.7", "1.5.1"))
            legacy_archive = assets / (legacy_stage.name + ".tar.gz")
            package.tar_tree(legacy_stage, legacy_archive)
            package.write_checksums([legacy_archive], assets)
            legacy = [s.replace("9.8.7", "1.5.1") for s in installer]
            result = subprocess.run(legacy, env=env, check=True, text=True, capture_output=True)
            assert "no signed manifest" in result.stderr
            legacy_archive.write_bytes(b"changed legacy package")
            assert subprocess.run(legacy, env=env).returncode != 0
            print("Installer integration passed: install/upgrade/uninstall/retention/checksum hard failures")
        finally:
            server.shutdown()
            server.server_close()
            thread.join()


if __name__ == "__main__":
    main()
