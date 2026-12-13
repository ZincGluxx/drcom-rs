"""Portable unit tests: fake executable headers, real archives, no native tools needed."""
from pathlib import Path
import os
import json
import plistlib
import struct
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import package


class PackageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.binaries = self.root / "binaries"
        self.binaries.mkdir()

    def fixture(self, target):
        if "windows" in target:
            data = bytearray(128)
            data[:2] = b"MZ"
            struct.pack_into("<I", data, 60, 64)
            data[64:70] = b"PE\0\0\x64\x86"
            extension = ".exe"
        elif "linux" in target:
            data = bytearray(64)
            data[:6] = b"\x7fELF\x02\x01"
            machine = 183 if target.startswith("aarch64") else 62
            struct.pack_into("<H", data, 18, machine)
            extension = ""
        else:
            data = bytearray(64)
            data[:4] = b"\xcf\xfa\xed\xfe"
            struct.pack_into("<I", data, 4, 0x0100000C if target.startswith("aarch64") else 0x01000007)
            extension = ""
        for binary in package.BINS:
            (self.binaries / (binary + extension)).write_bytes(data)

    def test_cargo_target_directory_never_falls_back_to_stale_binaries(self):
        target = "aarch64-apple-darwin"
        env = {"CARGO_TARGET_DIR": "custom"}
        with patch.object(package.subprocess, "run") as run:
            run.return_value.stdout = json.dumps({"target_directory": str(self.binaries)})
            self.assertEqual(package.release_dir(target, env), self.binaries / target / "release")
            self.assertEqual(run.call_args.kwargs["cwd"], package.ROOT)
            self.assertEqual(run.call_args.kwargs["env"], env)
            run.return_value.stdout = "{}"
            with self.assertRaisesRegex(ValueError, "target_directory"):
                package.release_dir(target)

    def test_workspace_version_and_tag_guard(self):
        value = package.version()
        self.assertEqual(package.version(tag="v" + value), value)
        with self.assertRaisesRegex(ValueError, "does not match"):
            package.version(tag="v999.0.0")
        with self.assertRaises(ValueError):
            package.version(tag=value)

    def test_every_native_format_and_wrong_architecture(self):
        for target in package.TARGETS:
            self.fixture(target)
            filename = "drcom-campus" + (".exe" if "windows" in target else "")
            package.validate_binary(self.binaries / filename, target)
        self.fixture("x86_64-unknown-linux-gnu")
        with self.assertRaises(ValueError):
            package.validate_binary(self.binaries / "drcom-campus", "aarch64-apple-darwin")
        with self.assertRaises(ValueError):
            package.validate_binary(self.binaries / "drcom-campus", "aarch64-unknown-linux-gnu")
        self.fixture("aarch64-unknown-linux-gnu")
        with self.assertRaises(ValueError):
            package.validate_binary(self.binaries / "drcom-campus", "x86_64-unknown-linux-gnu")

    def test_linux_archive_contains_three_binaries_legal_and_legacy_layout(self):
        for target in ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"):
            self.fixture(target)
            stage = package.linux_stage(self.root / ("stage-" + target), self.binaries, "1.2.3", target, "abc")
            self.assertEqual(stage.name, f"drcom-campus-{package.TARGETS[target]}-v1.2.3")
            for name in (*package.BINS, *package.LEGAL, "install.sh", "drcom-campus.desktop",
                         "share/icons/hicolor/128x128/apps/drcom-campus.png"):
                self.assertTrue((stage / name).is_file(), name)
            archive = self.root / f"{target}.tar.gz"
            package.tar_tree(stage, archive)
            with package.tarfile.open(archive) as contents:
                for binary in package.BINS:
                    item = contents.getmember(stage.name + "/" + binary)
                    self.assertEqual(item.mode & 0o777, 0o755)
                self.assertFalse(any(item.issym() or item.islnk() for item in contents.getmembers()))

    def test_macos_bundle_relative_executable_and_legal(self):
        for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
            self.fixture(target)
            app = package.macos_stage(self.root / target, self.binaries, "1.2.3-beta.1", target, "abc")
            with (app / "Contents/Info.plist").open("rb") as stream:
                info = plistlib.load(stream)
            self.assertEqual(info["CFBundleExecutable"], "drcom-campus")
            self.assertEqual(info["CFBundleShortVersionString"], "1.2.3")
            for binary in package.BINS:
                self.assertTrue((app / "Contents/MacOS" / binary).is_file())
            for name in package.LEGAL:
                self.assertTrue((app / "Contents/Resources" / name).is_file())

    def test_macos_signs_unsigned_helpers_and_standalone_cli(self):
        target = "x86_64-apple-darwin"
        self.fixture(target)
        stage = self.root / "stage"
        out = self.root / "out"
        stage.mkdir()
        out.mkdir()
        with patch.object(package, "run") as native:
            assets = package.macos_package(stage, out, self.binaries, "1.2.3", target, "abc")
        self.assertEqual([p.name for p in assets], [
            "drcom-campus-macos-x86_64-v1.2.3.app.tar.gz",
            "drcom-campus-macos-x86_64-v1.2.3.dmg",
            "drcom-cli-macos-x86_64-v1.2.3.tar.gz",
        ])
        commands = [call.args[0] for call in native.call_args_list]
        signing = [args for args in commands if args[0] == "codesign" and "--sign" in args]
        self.assertEqual([Path(args[-1]).name for args in signing],
                         ["drcom-cli", "drcom-daemon", "DrCom Campus.app", "drcom-cli", "drcom-daemon"])
        self.assertTrue(any(args[:4] == ["codesign", "--verify", "--deep", "--strict"]
                            for args in commands))
        self.assertEqual(sum(1 for args in commands if args[:3] == ["codesign", "--verify", "--strict"]), 2)
        with package.tarfile.open(assets[2]) as contents:
            members = {m.name: m for m in contents.getmembers()}
            prefix = "drcom-cli-macos-x86_64-v1.2.3/"
            for binary in package.CLI_BINS:
                self.assertEqual(members[prefix + binary].mode & 0o777, 0o755)
            for name in (*package.LEGAL, "drcom.ini.example", "BUILD-INFO.json", "RELEASE-NOTES.txt"):
                self.assertIn(prefix + name, members)
            self.assertNotIn(prefix + "drcom-campus", members)

    def test_macos_notarization_uses_existing_keychain_profile(self):
        target = "aarch64-apple-darwin"
        self.fixture(target)
        stage, out = self.root / "stage", self.root / "out"
        out.mkdir()
        with patch.dict(os.environ, {"DRCOM_MACOS_SIGN_IDENTITY": "",
                                     "DRCOM_MACOS_NOTARY_PROFILE": "fixture-profile"}):
            with self.assertRaisesRegex(ValueError, "requires"):
                package.macos_signing_status()
            os.environ["DRCOM_MACOS_SIGN_IDENTITY"] = "fixture-identity"
            with patch.object(package, "run") as native:
                package.macos_package(stage, out, self.binaries, "1.6.0", target, "abc")
        commands = [call.args[0] for call in native.call_args_list]
        signatures = [args for args in commands if args[0] == "codesign" and "--sign" in args]
        self.assertEqual(len(signatures), 6)
        self.assertTrue(all("fixture-identity" in args and "--timestamp" in args for args in signatures))
        submissions = [args for args in commands if args[:3] == ["xcrun", "notarytool", "submit"]]
        self.assertEqual(len(submissions), 3)
        self.assertTrue(all("fixture-profile" in args and "--wait" in args for args in submissions))
        checks = [args for args in commands if args[:3] == ["xcrun", "stapler", "validate"]]
        self.assertEqual(len(checks), 2)

    def test_windows_zip_installer_and_standalone_cli_with_spaces(self):
        target = "x86_64-pc-windows-msvc"
        self.fixture(target)
        out = self.root / "output with spaces"
        out.mkdir()
        stage = self.root / "stage with spaces"
        def compiler(args, **kwargs):
            name = next(a.removeprefix("/DOutputName=") for a in args if a.startswith("/DOutputName="))
            directory = next(a.removeprefix("/DPackageDir=") for a in args if a.startswith("/DPackageDir="))
            self.assertEqual(json.loads((Path(directory) / "BUILD-INFO.json").read_text())["kind"], "setup")
            (out / (name + ".exe")).write_bytes(b"installer fixture")
        with patch.object(package, "run", side_effect=compiler) as call:
            assets = package.windows_package(stage, out, self.binaries, "1.2.3-beta.1", target, "abc", "ISCC.exe")
        self.assertEqual([p.name for p in assets], [
            "drcom-campus-windows-x86_64-v1.2.3-beta.1-portable.zip",
            "drcom-campus-windows-x86_64-v1.2.3-beta.1-setup.exe",
            "drcom-cli-windows-x86_64-v1.2.3-beta.1.zip",
        ])
        self.assertIn("/DMyAppVersion=1.2.3-beta.1", call.call_args.args[0])
        self.assertIn("/DMyAppFileVersion=1.2.3", call.call_args.args[0])
        with zipfile.ZipFile(assets[0]) as archive:
            metadata = next(n for n in archive.namelist() if n.endswith("/BUILD-INFO.json"))
            self.assertEqual(json.loads(archive.read(metadata))["kind"], "portable")
            names = {Path(name).name for name in archive.namelist()}
            self.assertTrue(set(package.LEGAL) <= names)
            self.assertTrue({name + ".exe" for name in package.BINS} <= names)
        with zipfile.ZipFile(assets[2]) as archive:
            names = {Path(name).name for name in archive.namelist()}
            self.assertEqual(names, {
                "drcom-cli.exe", "drcom-daemon.exe", *package.LEGAL,
                "drcom.ini.example", "BUILD-INFO.json", "RELEASE-NOTES.txt",
            })

    def test_exact_release_set_and_tampering(self):
        out = self.root / "assets"
        out.mkdir()
        ver = "1.2.3-rc.1"
        assets = []
        for name in package.expected_assets(ver):
            path = out / name
            path.write_bytes(name.encode())
            assets.append(path)
        self.assertEqual(len(assets), 17)
        self.assertIn("drcom-campus-1.2.3~rc.1-1.x86_64.rpm", {p.name for p in assets})
        self.assertIn("drcom-campus-1.2.3~rc.1-1.aarch64.rpm", {p.name for p in assets})
        self.assertIn("drcom-campus_1.2.3~rc.1_arm64.deb", {p.name for p in assets})
        self.assertIn("drcom-cli-windows-x86_64-v1.2.3-rc.1.zip", {p.name for p in assets})
        with patch.object(package, "checksum", wraps=package.checksum) as digest:
            package.write_checksums(assets, out)
            self.assertEqual(digest.call_count, len(assets))
        package.verify_release(out, ver)
        self.assertEqual(len((out / "SHA256SUMS").read_text().splitlines()), 17)
        extra = out / "unexpected.sha256"
        extra.write_text("untrusted metadata")
        with self.assertRaisesRegex(ValueError, "unexpected"):
            package.verify_release(out, ver)
        extra.unlink()
        assets[0].write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
            package.verify_release(out, ver)
        assets[0].unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            package.verify_release(out, ver)

    def test_deb_rpm_and_cli_staging_for_both_linux_arches(self):
        for target, deb_arch, rpm_arch in (
            ("x86_64-unknown-linux-gnu", "amd64", "x86_64"),
            ("aarch64-unknown-linux-gnu", "arm64", "aarch64"),
        ):
            self.fixture(target)
            stage = self.root / ("stage-" + target)
            out = self.root / ("out-" + target)
            stage.mkdir()
            out.mkdir()
            def native_tool(args, **kwargs):
                if args[0] == "dpkg-shlibdeps":
                    return package.subprocess.CompletedProcess(args, 0, "shlibs:Depends=libc6 (>= 2.34), libgcc-s1 (>= 3.0)\n")
                if args[0] == "dpkg-deb" and "--build" in args:
                    Path(args[-1]).write_bytes(b"deb fixture")
                if args[0] == "rpmbuild":
                    topdir = Path(args[args.index("--define") + 1].removeprefix("_topdir "))
                    arch = args[args.index("--target") + 1]
                    rpm_file = topdir / "RPMS" / arch / f"drcom-campus-1.2.3~beta.1-1.{arch}.rpm"
                    rpm_file.parent.mkdir(parents=True, exist_ok=True)
                    rpm_file.write_bytes(b"rpm fixture")
                return package.subprocess.CompletedProcess(args, 0)
            with patch.object(package, "run", side_effect=native_tool) as mock_run:
                assets = package.linux_package(stage, out, self.binaries, "1.2.3-beta.1", target, "abc")
            self.assertEqual([p.name for p in assets], [
                f"drcom-campus-linux-{rpm_arch}-v1.2.3-beta.1.tar.gz",
                f"drcom-campus_1.2.3~beta.1_{deb_arch}.deb",
                f"drcom-campus-1.2.3~beta.1-1.{rpm_arch}.rpm",
                f"drcom-cli-linux-{rpm_arch}-v1.2.3-beta.1.tar.gz",
            ])
            control = (stage / "deb/DEBIAN/control").read_text()
            for kind, root in (("deb", "deb/usr/share/doc/drcom-campus"), ("rpm", "rpmbuild/SOURCES")):
                self.assertEqual(json.loads((stage / root / "BUILD-INFO.json").read_text())["kind"], kind)
            self.assertIn(f"Architecture: {deb_arch}", control)
            self.assertIn("libc6 (>= 2.34)", control)
            self.assertIn("libdbus-1-3", control)
            self.assertIn("gnome-keyring | keepassxc", control)
            self.assertIn("fonts-noto-cjk, zenity | kdialog, xdg-utils", control)
            self.assertIn("libcap2-bin, chromium", control)
            self.assertIn("network-manager, pkexec | policykit-1", control)
            self.assertIn("wl-clipboard, xclip | xsel", control)
            self.assertIn("libcap2-bin", control)
            for binary in package.BINS:
                self.assertTrue((stage / "deb/usr/bin" / binary).is_file())
            for name in package.LEGAL:
                self.assertTrue((stage / "deb/usr/share/doc/drcom-campus" / name).is_file())
            self.assertEqual([p.name for p in (stage / "deb/DEBIAN").iterdir()], ["control"])
            spec = (stage / "rpmbuild/SPECS/drcom-campus.spec").read_text()
            self.assertIn("Version:        1.2.3~beta.1", spec)
            self.assertIn("Release:        1", spec)
            self.assertIn("AutoReqProv:    no", spec)
            self.assertIn("Recommends:     xdg-utils", spec)
            self.assertIn("Suggests:       chromium, zenity, kdialog, wl-clipboard, xclip, xsel", spec)
            for expected_file in (
                "/usr/bin/drcom-campus",
                "/usr/bin/drcom-cli",
                "/usr/bin/drcom-daemon",
                "/usr/share/applications/drcom-campus.desktop",
                "/usr/share/icons/hicolor/128x128/apps/drcom-campus.png",
                "/usr/share/doc/drcom-campus/*",
            ):
                self.assertIn(expected_file, spec)
            commands = [call.args[0] for call in mock_run.call_args_list]
            self.assertTrue(any(c[0] == "rpmbuild" and "--target" in c and rpm_arch in c for c in commands))
            self.assertTrue(any(c[:2] == ["rpm", "-qip"] for c in commands))
            self.assertTrue(any(c[:2] == ["rpm", "-qlp"] for c in commands))
            with package.tarfile.open(assets[3]) as contents:
                members = {m.name: m for m in contents.getmembers()}
                prefix = f"drcom-cli-linux-{rpm_arch}-v1.2.3-beta.1/"
                for binary in package.CLI_BINS:
                    self.assertEqual(members[prefix + binary].mode & 0o777, 0o755)
                for name in (*package.LEGAL, "drcom.ini.example", "BUILD-INFO.json", "RELEASE-NOTES.txt"):
                    self.assertIn(prefix + name, members)
                self.assertNotIn(prefix + "drcom-campus", members)
                self.assertNotIn(prefix + "install.sh", members)

    def test_missing_binary_fails(self):
        with self.assertRaises(FileNotFoundError):
            package.stage_binaries(self.root / "stage", self.binaries, "x86_64-unknown-linux-gnu")

    def test_platform_alias_resolution(self):
        self.assertEqual(package.resolve_target(platform_name="windows-x64"), "x86_64-pc-windows-msvc")
        self.assertEqual(package.resolve_target(platform_name="macos-arm64"), "aarch64-apple-darwin")
        self.assertEqual(package.resolve_target(platform_name="macos-x64"), "x86_64-apple-darwin")
        self.assertEqual(package.resolve_target(platform_name="linux-x64"), "x86_64-unknown-linux-gnu")
        self.assertEqual(package.resolve_target(platform_name="linux-arm64"), "aarch64-unknown-linux-gnu")
        self.assertEqual(package.resolve_target(target="x86_64-pc-windows-msvc"), "x86_64-pc-windows-msvc")


if __name__ == "__main__":
    unittest.main()
