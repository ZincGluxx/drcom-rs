#!/usr/bin/env python3
"""Linux-only offline installer integration test; never touches the real HOME."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import ssl
import shutil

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
        package.write_checksums([archive], assets)
        sidecar = assets / (archive.name + ".sha256")
        requests = []
        latest = "/releases/tag/v9.8.7"
        mirror_archive = root / "mirror.tar.gz"

        class Fixture(SimpleHTTPRequestHandler):
            def do_HEAD(self):
                requests.append(self.path)
                if self.path == "/releases/latest":
                    self.send_response(302)
                    self.send_header("Location", latest)
                else:
                    self.send_response(200)
                self.end_headers()

            def do_GET(self):
                requests.append(self.path)
                name = self.path.rsplit("/", 1)[-1]
                if self.path.startswith("/https://") or self.path.startswith("/fallback/"):
                    self.path = "/mirror.tar.gz"
                elif self.path.startswith("/releases/download/"):
                    self.path = "/assets/" + name
                else:
                    self.send_error(404)
                    return
                super().do_GET()

            def log_message(self, *args):
                pass

        # The ephemeral certificate authenticates the localhost HTTPS server.
        cert, private = root / "cert.pem", root / "key.pem"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                        "-days", "1", "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
                        "-keyout", str(private), "-out", str(cert)], check=True, stderr=subprocess.DEVNULL)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(str(cert), str(private))
        handler = partial(Fixture, directory=str(root))
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        home = root / "home with spaces"
        home.mkdir()
        origin = f"https://127.0.0.1:{server.server_port}"
        # The production downloader always obtains metadata from GitHub. Only
        # this private test copy points the fixed releases URL at localhost.
        script = root / "install.sh"
        production = (package.ROOT / "install.sh").read_text()
        releases = "https://github.com/ZincGluxx/drcom-rs/releases"
        assert production.count(releases) == 1
        script.write_text(production.replace(releases, origin + "/releases"))
        env = {**os.environ, "HOME": str(home), "XDG_DATA_HOME": str(home / "data"),
               "XDG_CONFIG_HOME": str(home / "config"), "XDG_BIN_HOME": str(home / "bin"),
               "CURL_CA_BUNDLE": str(cert), "NO_PROXY": "127.0.0.1", "DRCOM_INSTALL_BASE_URL": ""}
        installer = ["bash", str(script), "--no-modify-path"]
        explicit = installer + ["--version", "v9.8.7"]
        archive_url = "/releases/download/v9.8.7/" + archive.name

        def reject(command, **extra):
            result = subprocess.run(command, env={**env, **extra}, capture_output=True)
            assert result.returncode != 0, command
            assert not (home / "bin/drcom-campus").exists()

        try:
            subprocess.run(installer + ["--autostart", "--mirror", origin], env=env, check=True)
            assert requests == ["/releases/latest", latest, archive_url + ".sha256", archive_url]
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
            mirror_archive.write_bytes(archive.read_bytes())
            archive.write_bytes(b"tampered archive")
            reject(explicit)
            reject(explicit + ["--mirror", origin, "--no-mirror"])
            reject(explicit + ["--no-mirror"], DRCOM_INSTALL_BASE_URL=origin + "/fallback")
            reject(explicit, DRCOM_INSTALL_BASE_URL="http://127.0.0.1")
            reject(explicit + ["--mirror", "https://test:token@127.0.0.1"])
            for latest in ["/other/tag/v9.8.7", "/releases/tag/v9.8.7-beta.1"]:
                reject(installer + ["--mirror", origin])

            # A tampered official archive may be recovered from the mirror.
            # Only the official sidecar can authorize that fallback.
            requests.clear()
            subprocess.run(explicit + ["--mirror", origin], env=env, check=True)
            assert requests == [archive_url + ".sha256", archive_url, "/" + origin + archive_url]
            subprocess.run(installer + ["--uninstall"], env=env, check=True)
            subprocess.run(explicit, env={**env, "DRCOM_INSTALL_BASE_URL": origin + "/fallback"}, check=True)
            subprocess.run(installer + ["--uninstall"], env=env, check=True)
            mirror_archive.write_bytes(b"tampered mirror")
            reject(explicit + ["--mirror", origin])
            line = sidecar.read_text()
            for bad in [line * 2, "malformed", line.replace(archive.name, "different.tar.gz"), None]:
                if bad is None:
                    sidecar.unlink()
                else:
                    sidecar.write_text(bad)
                requests.clear()
                reject(explicit + ["--mirror", origin])
                assert requests == [archive_url + ".sha256"]

            legacy_stage = stage.rename(root / stem.replace("9.8.7", "1.5.1"))
            legacy_archive = assets / (legacy_stage.name + ".tar.gz")
            package.tar_tree(legacy_stage, legacy_archive)
            package.write_checksums([legacy_archive], assets)
            legacy = installer + ["--version", "1.5.1"]
            subprocess.run(legacy, env=env, check=True)
            subprocess.run(installer + ["--uninstall"], env=env, check=True)
            legacy_archive.write_bytes(b"changed legacy package")
            reject(legacy)
            print("Installer integration passed: latest/version, official SHA256, mirror fallback and retention")
        finally:
            server.shutdown()
            server.server_close()
            thread.join()


if __name__ == "__main__":
    main()
