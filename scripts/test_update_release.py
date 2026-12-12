"""Offline release fixtures. Only temporary keys generated in this test may sign them."""
import base64
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import package


def generate_key():
    private = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519", "-outform", "DER"])
    public = subprocess.check_output(["openssl", "pkey", "-pubout", "-inform", "DER", "-outform", "DER"],
                                     input=private)
    return {"DRCOM_RELEASE_PRIVATE_KEY_B64": base64.b64encode(private).decode(),
            "DRCOM_RELEASE_PUBLIC_KEY_B64": base64.b64encode(public[-32:]).decode()}


class UpdateReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)
        self.rev = "a" * 40
        self.ver = "1.6.0"
        assets = []
        for name in package.expected_assets(self.ver):
            item = self.out / name
            item.write_bytes(name.encode())
            assets.append(item)
        package.write_checksums(assets, self.out)

    def test_all_formats_map_uniquely_to_targets(self):
        assets = package.release_assets(self.ver)
        self.assertEqual(len(set(assets.values())), 17)
        self.assertEqual(assets["drcom-campus_1.6.0_arm64.deb"], ("aarch64-unknown-linux-gnu", "deb"))
        self.assertEqual(assets["drcom-campus-1.6.0-1.x86_64.rpm"], ("x86_64-unknown-linux-gnu", "rpm"))

    def test_missing_signing_material_fails_closed(self):
        with patch.dict(os.environ, {"DRCOM_RELEASE_PUBLIC_KEY_B64": "", "DRCOM_RELEASE_PRIVATE_KEY_B64": ""}):
            with self.assertRaisesRegex(ValueError, "PUBLIC_KEY"):
                package.signed_manifest(self.out, self.ver, self.rev, True)
        self.assertFalse((self.out / "update-v1.json").exists())

    def test_release_requires_one_matching_script_pin(self):
        public = base64.b64encode(b"x" * 32).decode()
        with patch.dict(os.environ, {"DRCOM_RELEASE_PUBLIC_KEY_B64": public}), patch.object(package, "ROOT", self.out):
            script = self.out / "install.sh"
            for pin in ["", "wrong"]:
                script.write_text(f"release_key_b64='{pin}'\n")
                with self.assertRaisesRegex(ValueError, "Pin the public"):
                    package.check_pinned_key()
            script.write_text(f"release_key_b64='{public}'\n")
            package.check_pinned_key()
            script.write_text(script.read_text() * 2)
            with self.assertRaisesRegex(ValueError, "Pin the public"):
                package.check_pinned_key()

    @unittest.skipUnless(shutil.which("openssl") and subprocess.check_output(
        ["openssl", "version"]).startswith(b"OpenSSL 3."), "Requires OpenSSL 3")
    def test_36_signed_assets_reverify_and_detect_tampering(self):
        with patch.dict(os.environ, generate_key()):
            package.signed_manifest(self.out, self.ver, self.rev, True)
            self.assertEqual(len(list(self.out.iterdir())), 36)
            self.assertNotIn("DRCOM_RELEASE_PRIVATE_KEY_B64", os.environ)
            envelope = json.loads((self.out / "update-v1.json").read_bytes())
            self.assertEqual(envelope["schema"], 1)
            self.assertEqual(envelope["key_id"], "release-2026-01")
            signed = json.loads(base64.b64decode(envelope["payload"]))
            self.assertEqual(signed["version"], self.ver)
            self.assertEqual(signed["revision"], self.rev)
            self.assertEqual(len(signed["assets"]), 17)
            # The embedded Linux verifier is standalone. Test the exact code
            # on either architecture and on Windows without running an installer.
            source = (package.ROOT / "install.sh").read_text()
            code = source.split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
            with tempfile.TemporaryDirectory() as temp:
                manifest = Path(temp) / "manifest"
                manifest.write_bytes((self.out / "update-v1.json").read_bytes())
                check = [sys.executable, "-I", "-", temp, os.environ["DRCOM_RELEASE_PUBLIC_KEY_B64"],
                         "ZincGluxx/drcom-rs", self.ver]
                for arch in ["aarch64", "x86_64"]:
                    validated = subprocess.check_output(check + [arch], input=code, text=True)
                    asset = self.out / f"drcom-campus-linux-{arch}-v{self.ver}.tar.gz"
                    self.assertEqual(validated.split(), [self.ver, package.checksum(asset), str(asset.stat().st_size)])
                envelope["payload"] = base64.b64encode(b"tampered").decode()
                manifest.write_text(json.dumps(envelope))
                self.assertNotEqual(subprocess.run(check + ["aarch64"], text=True, input=code,
                                                   capture_output=True).returncode, 0)
            with self.assertRaisesRegex(ValueError, "differs"):
                package.signed_manifest(self.out, self.ver, "b" * 40, False)
            (self.out / "SHA256SUMS").write_text("invalid")
            with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
                package.signed_manifest(self.out, self.ver, self.rev, False)
