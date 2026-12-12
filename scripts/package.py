#!/usr/bin/env python3
"""Dependency-free release staging; Python >= 3.11. See packaging/BUILDING.md."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform as sys_platform
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BINS = ("drcom-campus", "drcom-cli", "drcom-daemon")
CLI_BINS = ("drcom-cli", "drcom-daemon")
LEGAL = ("LICENSE", "NOTICE", "THIRD-PARTY-NOTICES.md")
TARGETS = {
    "x86_64-pc-windows-msvc": "windows-x86_64",
    "aarch64-apple-darwin": "macos-aarch64",
    "x86_64-apple-darwin": "macos-x86_64",
    "x86_64-unknown-linux-gnu": "linux-x86_64",
    "aarch64-unknown-linux-gnu": "linux-aarch64",
}
PLATFORM_ALIASES = {
    "windows-x64": "x86_64-pc-windows-msvc",
    "windows-x86_64": "x86_64-pc-windows-msvc",
    "windows": "x86_64-pc-windows-msvc",
    "win64": "x86_64-pc-windows-msvc",
    "macos-arm64": "aarch64-apple-darwin",
    "macos-aarch64": "aarch64-apple-darwin",
    "darwin-arm64": "aarch64-apple-darwin",
    "macos-x64": "x86_64-apple-darwin",
    "macos-x86_64": "x86_64-apple-darwin",
    "darwin-x64": "x86_64-apple-darwin",
    "linux-x64": "x86_64-unknown-linux-gnu",
    "linux-x86_64": "x86_64-unknown-linux-gnu",
    "linux": "x86_64-unknown-linux-gnu",
    "linux-arm64": "aarch64-unknown-linux-gnu",
    "linux-aarch64": "aarch64-unknown-linux-gnu",
}
CANONICAL_PLATFORMS = ("windows-x64", "macos-arm64", "macos-x64", "linux-x64", "linux-arm64")
SEMVER = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?(?:\+([0-9A-Za-z.-]+))?\Z")


def detect_host_target() -> str:
    """Map the current OS and CPU architecture to a supported Cargo target triple."""
    system = sys_platform.system().lower()
    machine = sys_platform.machine().lower()
    is_arm64 = machine in {"arm64", "aarch64"}
    is_x64 = machine in {"x86_64", "amd64"}
    if system == "windows" and is_x64:
        return "x86_64-pc-windows-msvc"
    if system == "darwin" and is_arm64:
        return "aarch64-apple-darwin"
    if system == "darwin" and is_x64:
        return "x86_64-apple-darwin"
    if system == "linux" and is_x64:
        return "x86_64-unknown-linux-gnu"
    if system == "linux" and is_arm64:
        return "aarch64-unknown-linux-gnu"
    raise ValueError(f"Unsupported host platform: {system}/{machine}")


def resolve_target(target: str | None = None, platform_name: str | None = None) -> str:
    """Resolve a Cargo target triple from either --target or --platform."""
    if target is not None:
        if target not in TARGETS:
            raise ValueError(f"Unsupported target: {target!r}")
        return target
    key = (platform_name or "host").strip().lower()
    if key == "host":
        return detect_host_target()
    if key in TARGETS:
        return key
    if key in PLATFORM_ALIASES:
        return PLATFORM_ALIASES[key]
    supported = ", ".join((*CANONICAL_PLATFORMS, "host"))
    raise ValueError(f"Unsupported platform: {platform_name!r}. Supported: {supported} (or a Cargo target triple)")


def release_dir(target: str, env: dict[str, str] | None = None) -> Path:
    """Ask Cargo to resolve environment and workspace target-dir overrides."""
    result = subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=ROOT, env=env, check=True, stdout=subprocess.PIPE,
    )
    directory = json.loads(result.stdout).get("target_directory")
    if not directory or not Path(directory).is_absolute():
        raise ValueError("Cargo did not report an absolute target_directory. Specify --bin-dir.")
    return Path(directory) / target / "release"


def version(root: Path = ROOT, tag: str | None = None) -> str:
    value = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    if not SEMVER.fullmatch(value):
        raise ValueError(f"Invalid workspace version: {value!r}")
    if tag is not None and tag != f"v{value}":
        raise ValueError(f"Tag {tag!r} does not match workspace version v{value}")
    return value


def run(args: list[str], **kwargs) -> subprocess.CompletedProcess:
    print("+", " ".join(map(str, args)), flush=True)
    return subprocess.run([str(x) for x in args], check=True, **kwargs)


def validate_binary(path: Path, target: str) -> None:
    """Reject missing binaries, wrong format and wrong architecture before publishing."""
    with path.open("rb") as stream:
        header = stream.read(64)
        if "windows" in target:
            if header[:2] != b"MZ" or len(header) < 64:
                raise ValueError(f"Not a PE binary: {path}")
            stream.seek(struct.unpack_from("<I", header, 60)[0])
            pe = stream.read(6)
            valid = pe == b"PE\0\0\x64\x86"
        elif "linux" in target:
            machine = 183 if target.startswith("aarch64") else 62
            valid = (header[:6] == b"\x7fELF\x02\x01" and len(header) >= 20
                     and struct.unpack_from("<H", header, 18)[0] == machine)
        else:
            cpu = 0x0100000C if target.startswith("aarch64") else 0x01000007
            valid = (header[:4] == b"\xcf\xfa\xed\xfe" and len(header) >= 8
                     and struct.unpack_from("<I", header, 4)[0] == cpu)
    if not valid:
        raise ValueError(f"Binary format/architecture mismatch for {target}: {path}")


def copy(source: Path, destination: Path, executable: bool = False) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(0o755 if executable else 0o644)


def write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")
    path.chmod(0o644)


def stage_common(destination: Path, root: Path, release_version: str, target: str, revision: str,
                 kind: str = "tar_gz") -> None:
    destination.mkdir(parents=True, exist_ok=True)
    for name in (*LEGAL, "drcom.ini.example"):
        copy(root / name, destination / name)
    write_text(destination / "BUILD-INFO.json", json.dumps({
        "version": release_version, "target": target, "revision": revision,
        "kind": kind,
        "source": f"https://github.com/ZincGluxx/drcom-rs/tree/{revision or 'v' + release_version}",
        "macos_signing": macos_signing_status() if "apple" in target else None,
    }, indent=2) + "\n")
    copy(root / "packaging" / "RELEASE-NOTES.txt", destination / "RELEASE-NOTES.txt")


def set_package_kind(directory: Path, kind: str) -> None:
    info = directory / "BUILD-INFO.json"
    details = json.loads(info.read_text(encoding="utf-8"))
    details["kind"] = kind
    write_text(info, json.dumps(details, indent=2) + "\n")


def stage_binaries(destination: Path, binary_dir: Path, target: str,
                   bins: tuple[str, ...] = BINS) -> None:
    for name in bins:
        filename = name + (".exe" if "windows" in target else "")
        source = binary_dir / filename
        validate_binary(source, target)
        copy(source, destination / filename, executable=True)


def cli_stage(stage: Path, binary_dir: Path, ver: str, target: str, revision: str,
              root: Path = ROOT) -> Path:
    cli_dir = stage / f"drcom-cli-{TARGETS[target]}-v{ver}"
    stage_common(cli_dir, root, ver, target, revision, "cli")
    stage_binaries(cli_dir, binary_dir, target, bins=CLI_BINS)
    return cli_dir


def zip_tree(directory: Path, output: Path) -> None:
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(directory.rglob("*")):
            if path.is_file():
                archive.write(path, path.relative_to(directory.parent).as_posix())


def tar_tree(directory: Path, output: Path) -> None:
    def normalize(info: tarfile.TarInfo) -> tarfile.TarInfo:
        info.uid = info.gid = 0
        info.uname = info.gname = "root"
        # Windows chmod cannot set POSIX execute bits; normalize archive modes
        # explicitly so archive fixtures and cross-platform staging stay correct.
        executable = Path(info.name).name in (*BINS, "install.sh")
        info.mode = 0o755 if info.isdir() or executable else 0o644
        return info
    with tarfile.open(output, "w:gz") as archive:
        archive.add(directory, arcname=directory.name, filter=normalize)


def checksum(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_checksums(assets: list[Path], output: Path) -> None:
    lines = []
    for asset in sorted(assets):
        line = f"{checksum(asset)}  {asset.name}\n"
        write_text(Path(str(asset) + ".sha256"), line)
        lines.append(line)
    write_text(output / "SHA256SUMS", "".join(lines))


def windows_package(stage: Path, out: Path, binary_dir: Path, ver: str, target: str,
                    revision: str, iscc: str | None, root: Path = ROOT) -> list[Path]:
    stem = f"drcom-campus-{TARGETS[target]}-v{ver}"
    portable = stage / stem
    stage_common(portable, root, ver, target, revision, "portable")
    stage_binaries(portable, binary_dir, target)
    zip_path = out / f"{stem}-portable.zip"
    zip_tree(portable, zip_path)
    set_package_kind(portable, "setup")
    compiler = iscc or shutil.which("ISCC.exe") or shutil.which("iscc")
    if not compiler:
        candidate = Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")) / "Inno Setup 6/ISCC.exe"
        if candidate.is_file():
            compiler = str(candidate)
    if not compiler:
        raise RuntimeError("Inno Setup 6 ISCC.exe is required; install Inno Setup or pass --iscc")
    numeric = ".".join(SEMVER.fullmatch(ver).groups()[:3])
    filename = stem + "-setup"
    run([compiler, "/Qp", f"/DMyAppVersion={ver}", f"/DMyAppFileVersion={numeric}",
         f"/DBinaryDir={portable}", f"/DPackageDir={portable}", f"/DOutputPath={out}",
         f"/DOutputName={filename}", str(root / "setup.iss")])
    installer = out / (filename + ".exe")
    if not installer.is_file():
        raise RuntimeError(f"ISCC did not create {installer}")
    cli_dir = cli_stage(stage, binary_dir, ver, target, revision, root)
    cli_zip = out / f"{cli_dir.name}.zip"
    zip_tree(cli_dir, cli_zip)
    return [zip_path, installer, cli_zip]


def macos_stage(stage: Path, binary_dir: Path, ver: str, target: str, revision: str,
                root: Path = ROOT) -> Path:
    app = stage / "DrCom Campus.app"
    contents = app / "Contents"
    stage_binaries(contents / "MacOS", binary_dir, target)
    stage_common(contents / "Resources", root, ver, target, revision, "dmg")
    info = {
        "CFBundleName": "DrCom Campus", "CFBundleDisplayName": "DrCom 校园网助手",
        "CFBundleIdentifier": "io.github.zincgluxx.drcom-campus", "CFBundlePackageType": "APPL",
        "CFBundleExecutable": "drcom-campus", "CFBundleIconFile": "AppIcon.icns",
        "CFBundleShortVersionString": ver.split("-")[0].split("+")[0],
        "CFBundleVersion": ver.split("-")[0].split("+")[0], "LSMinimumSystemVersion": "11.0",
        "NSHighResolutionCapable": True, "NSPrincipalClass": "NSApplication",
        "NSHumanReadableCopyright": "Copyright (C) 2026 ZincGlux. AGPL-3.0-or-later.",
    }
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump(info, stream)
    write_text(contents / "PkgInfo", "APPL????")
    return app


def macos_signing_status() -> str:
    if os.environ.get("DRCOM_MACOS_NOTARY_PROFILE"):
        if not os.environ.get("DRCOM_MACOS_SIGN_IDENTITY"):
            raise ValueError("Notarization requires DRCOM_MACOS_SIGN_IDENTITY")
        return "Developer ID, notarized"
    return "Developer ID, unnotarized" if os.environ.get("DRCOM_MACOS_SIGN_IDENTITY") else "ad-hoc, unnotarized"


def macos_sign(path: Path) -> None:
    identity = os.environ.get("DRCOM_MACOS_SIGN_IDENTITY")
    options = ["--timestamp", "--options", "runtime"] if identity else []
    run(["codesign", "--force", *options, "--sign", identity or "-", str(path)])


def macos_notarize(path: Path, staple: Path | None = None) -> None:
    # The profile is a reference to credentials in the operator's keychain.
    # Errors stop packaging before any checksums are emitted.
    profile = os.environ["DRCOM_MACOS_NOTARY_PROFILE"]
    run(["xcrun", "notarytool", "submit", str(path), "--keychain-profile", profile, "--wait"])
    if staple:
        run(["xcrun", "stapler", "staple", str(staple)])
        run(["xcrun", "stapler", "validate", str(staple)])


def macos_package(stage: Path, out: Path, binary_dir: Path, ver: str, target: str,
                  revision: str, root: Path = ROOT) -> list[Path]:
    stem = f"drcom-campus-{TARGETS[target]}-v{ver}"
    volume = stage / stem
    app = macos_stage(volume, binary_dir, ver, target, revision, root)
    iconset = stage / "AppIcon.iconset"
    iconset.mkdir()
    # Generate a valid native icon from the existing brand PNG; no Pillow/npm dependency.
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            suffix = "@2x" if scale == 2 else ""
            run(["sips", "-z", str(size * scale), str(size * scale),
                 str(root / "crates/drcom-gui/assets/icon-128.png"), "--out",
                 str(iconset / f"icon_{size}x{size}{suffix}.png")], stdout=subprocess.DEVNULL)
    run(["iconutil", "-c", "icns", str(iconset), "-o", str(app / "Contents/Resources/AppIcon.icns")])
    notarize = bool(os.environ.get("DRCOM_MACOS_NOTARY_PROFILE"))
    # Sign nested helper executables before the app's main executable. codesign
    # recognizes CFBundleExecutable's path as the containing app and validates
    # its nested code: Intel binaries start unsigned, unlike arm64 linker's
    # default ad-hoc signatures. Main-first therefore fails on unsigned helpers.
    for name in BINS:
        if name != "drcom-campus":
            macos_sign(app / "Contents/MacOS" / name)
    macos_sign(app)
    run(["codesign", "--verify", "--deep", "--strict", str(app)])
    if notarize:
        bundle = stage / "application.zip"
        run(["ditto", "-c", "-k", "--keepParent", str(app), str(bundle)])
        macos_notarize(bundle, app)
    (volume / "Applications").symlink_to("/Applications", target_is_directory=True)
    dmg = out / f"{stem}.dmg"
    run(["hdiutil", "create", "-volname", "DrCom Campus", "-srcfolder", str(volume),
         "-format", "UDZO", "-ov", str(dmg)])
    if os.environ.get("DRCOM_MACOS_SIGN_IDENTITY"):
        macos_sign(dmg)
    if notarize:
        macos_notarize(dmg, dmg)
    run(["hdiutil", "verify", str(dmg)])
    app_archive = out / f"{stem}.app.tar.gz"
    # tar preserves executable modes, the app layout and the code signature.
    tar_tree(app, app_archive)
    cli_dir = cli_stage(stage, binary_dir, ver, target, revision, root)
    for name in CLI_BINS:
        macos_sign(cli_dir / name)
        run(["codesign", "--verify", "--strict", str(cli_dir / name)])
    if notarize:
        cli_zip = stage / "command-line.zip"
        run(["ditto", "-c", "-k", "--keepParent", str(cli_dir), str(cli_zip)])
        macos_notarize(cli_zip)
    cli_archive = out / f"{cli_dir.name}.tar.gz"
    tar_tree(cli_dir, cli_archive)
    return [app_archive, dmg, cli_archive]


def rpm_version(ver: str) -> str:
    """RPM Version rejects '-'; normalize semver prereleases with '~'."""
    return ver.split("+", 1)[0].replace("-", "~", 1).replace("-", ".")


def linux_stage(stage: Path, binary_dir: Path, ver: str, target: str, revision: str,
                root: Path = ROOT) -> Path:
    portable = stage / f"drcom-campus-{TARGETS[target]}-v{ver}"
    stage_common(portable, root, ver, target, revision)
    stage_binaries(portable, binary_dir, target)
    copy(root / "packaging/install.sh", portable / "install.sh", executable=True)
    copy(root / "packaging/drcom-campus.desktop", portable / "drcom-campus.desktop")
    copy(root / "crates/drcom-gui/assets/icon-128.png",
         portable / "share/icons/hicolor/128x128/apps/drcom-campus.png")
    return portable


def rpm_stage_spec(stage: Path, portable: Path, ver: str, rpm_arch: str, root: Path = ROOT) -> tuple[Path, Path, str]:
    rpm_ver = rpm_version(ver)
    rpm_topdir = stage / "rpmbuild"
    for subdir in ("BUILD", "BUILDROOT", "RPMS", "SOURCES", "SPECS", "SRPMS"):
        (rpm_topdir / subdir).mkdir(parents=True, exist_ok=True)
    sources = rpm_topdir / "SOURCES"
    for name in BINS:
        copy(portable / name, sources / name, executable=True)
    copy(root / "packaging/drcom-campus.desktop", sources / "drcom-campus.desktop")
    copy(root / "crates/drcom-gui/assets/icon-128.png", sources / "drcom-campus.png")
    for name in (*LEGAL, "BUILD-INFO.json", "RELEASE-NOTES.txt", "drcom.ini.example"):
        copy(portable / name, sources / name)
    set_package_kind(sources, "rpm")
    spec_path = rpm_topdir / "SPECS/drcom-campus.spec"
    write_text(spec_path, f"""%global debug_package %{{nil}}
%global _build_id_links none

Name:           drcom-campus
Version:        {rpm_ver}
Release:        1
Summary:        Dr.COM campus network client (Rust + Slint)
License:        AGPL-3.0-or-later
URL:            https://github.com/ZincGluxx/drcom-rs
AutoReqProv:    no
Recommends:     xdg-utils
Suggests:       chromium, zenity, kdialog, wl-clipboard, xclip, xsel

%description
Dr.COM campus network authentication client (GUI, CLI and headless daemon).
Credentials use the desktop Secret Service. No service is enabled and no
credentials are removed during install or uninstall.

%prep

%build

%install
rm -rf "%{{buildroot}}"
mkdir -p "%{{buildroot}}/usr/bin"
mkdir -p "%{{buildroot}}/usr/share/applications"
mkdir -p "%{{buildroot}}/usr/share/icons/hicolor/128x128/apps"
mkdir -p "%{{buildroot}}/usr/share/doc/drcom-campus"
install -m 0755 "%{{_sourcedir}}/drcom-campus" "%{{buildroot}}/usr/bin/drcom-campus"
install -m 0755 "%{{_sourcedir}}/drcom-cli" "%{{buildroot}}/usr/bin/drcom-cli"
install -m 0755 "%{{_sourcedir}}/drcom-daemon" "%{{buildroot}}/usr/bin/drcom-daemon"
install -m 0644 "%{{_sourcedir}}/drcom-campus.desktop" "%{{buildroot}}/usr/share/applications/drcom-campus.desktop"
install -m 0644 "%{{_sourcedir}}/drcom-campus.png" "%{{buildroot}}/usr/share/icons/hicolor/128x128/apps/drcom-campus.png"
install -m 0644 "%{{_sourcedir}}/LICENSE" "%{{buildroot}}/usr/share/doc/drcom-campus/LICENSE"
install -m 0644 "%{{_sourcedir}}/NOTICE" "%{{buildroot}}/usr/share/doc/drcom-campus/NOTICE"
install -m 0644 "%{{_sourcedir}}/THIRD-PARTY-NOTICES.md" "%{{buildroot}}/usr/share/doc/drcom-campus/THIRD-PARTY-NOTICES.md"
install -m 0644 "%{{_sourcedir}}/BUILD-INFO.json" "%{{buildroot}}/usr/share/doc/drcom-campus/BUILD-INFO.json"
install -m 0644 "%{{_sourcedir}}/RELEASE-NOTES.txt" "%{{buildroot}}/usr/share/doc/drcom-campus/RELEASE-NOTES.txt"
install -m 0644 "%{{_sourcedir}}/drcom.ini.example" "%{{buildroot}}/usr/share/doc/drcom-campus/drcom.ini.example"

%files
%defattr(-,root,root,-)
%attr(0755,root,root) /usr/bin/drcom-campus
%attr(0755,root,root) /usr/bin/drcom-cli
%attr(0755,root,root) /usr/bin/drcom-daemon
%attr(0644,root,root) /usr/share/applications/drcom-campus.desktop
%attr(0644,root,root) /usr/share/icons/hicolor/128x128/apps/drcom-campus.png
%dir /usr/share/doc/drcom-campus
/usr/share/doc/drcom-campus/*
""")
    rpm_name = f"drcom-campus-{rpm_ver}-1.{rpm_arch}.rpm"
    return rpm_topdir, spec_path, rpm_name


def linux_package(stage: Path, out: Path, binary_dir: Path, ver: str, target: str,
                  revision: str, root: Path = ROOT) -> list[Path]:
    portable = linux_stage(stage, binary_dir, ver, target, revision, root)
    tarball = out / (portable.name + ".tar.gz")
    tar_tree(portable, tarball)
    cli_dir = cli_stage(stage, binary_dir, ver, target, revision, root)
    cli_archive = out / f"{cli_dir.name}.tar.gz"
    tar_tree(cli_dir, cli_archive)
    deb_arch = "arm64" if target.startswith("aarch64") else "amd64"
    rpm_arch = "aarch64" if target.startswith("aarch64") else "x86_64"
    debroot = stage / "deb"
    for name in BINS:
        copy(portable / name, debroot / "usr/bin" / name, executable=True)
    copy(root / "packaging/drcom-campus.desktop", debroot / "usr/share/applications/drcom-campus.desktop")
    copy(root / "crates/drcom-gui/assets/icon-128.png",
         debroot / "usr/share/icons/hicolor/128x128/apps/drcom-campus.png")
    for name in (*LEGAL, "BUILD-INFO.json", "RELEASE-NOTES.txt", "drcom.ini.example"):
        copy(portable / name, debroot / "usr/share/doc/drcom-campus" / name)
    set_package_kind(debroot / "usr/share/doc/drcom-campus", "deb")
    copy(root / "LICENSE", debroot / "usr/share/doc/drcom-campus/copyright")
    # Derive linked-library versions on the actual build host, not a guessed libc minimum.
    # AppIndicator/Wayland/X11 are also loaded dynamically, so declare them explicitly.
    write_text(stage / "debian/control", f"Source: drcom-campus\n\nPackage: drcom-campus\nArchitecture: {deb_arch}\n")
    result = run(["dpkg-shlibdeps", "-O", *[f"-e{debroot / 'usr/bin' / name}" for name in BINS]],
                 cwd=stage, stdout=subprocess.PIPE, text=True)
    linked = next(line.removeprefix("shlibs:Depends=") for line in result.stdout.splitlines()
                  if line.startswith("shlibs:Depends="))
    deps = linked + ", libdbus-1-3, libgtk-3-0, libayatana-appindicator3-1, libxdo3, libxkbcommon0, libx11-6, libxcb1, libwayland-client0"
    deb_version = ver.replace("-", "~", 1)
    write_text(debroot / "DEBIAN/control", f"""Package: drcom-campus
Version: {deb_version}
Section: net
Priority: optional
Architecture: {deb_arch}
Maintainer: ZincGluxx <noreply@github.com>
Homepage: https://github.com/ZincGluxx/drcom-rs
Depends: {deps}
Recommends: gnome-keyring | keepassxc, iproute2, iputils-ping, curl, fonts-noto-cjk, zenity | kdialog, xdg-utils
Suggests: network-manager, pkexec | policykit-1, wl-clipboard, xclip | xsel, gnome-shell-extension-appindicator, libcap2-bin, chromium
Description: Dr.COM campus network client (Rust + Slint)
 GUI, CLI and headless daemon. Credentials use the desktop Secret Service.
 No service is enabled and no credentials are removed during install or uninstall.
""")
    deb = out / f"drcom-campus_{deb_version}_{deb_arch}.deb"
    run(["dpkg-deb", "--root-owner-group", "--build", str(debroot), str(deb)])
    run(["dpkg-deb", "--info", str(deb)])
    run(["desktop-file-validate", str(debroot / "usr/share/applications/drcom-campus.desktop")])
    rpm_topdir, spec_path, rpm_name = rpm_stage_spec(stage, portable, ver, rpm_arch, root)
    run(["rpmbuild", "-bb", "--define", f"_topdir {rpm_topdir}", "--target", rpm_arch, str(spec_path)])
    rpm_built = rpm_topdir / "RPMS" / rpm_arch / rpm_name
    if not rpm_built.is_file():
        raise RuntimeError(f"rpmbuild did not create {rpm_built}")
    rpm_out = out / rpm_name
    copy(rpm_built, rpm_out)
    run(["rpm", "-qip", str(rpm_out)])
    run(["rpm", "-qlp", str(rpm_out)])
    return [tarball, deb, rpm_out, cli_archive]


def release_assets(ver: str) -> dict[str, tuple[str, str]]:
    deb_ver = ver.replace("-", "~", 1)
    rpm_ver = rpm_version(ver)
    win = "x86_64-pc-windows-msvc"
    names = {
        f"drcom-campus-windows-x86_64-v{ver}-portable.zip": (win, "portable"),
        f"drcom-campus-windows-x86_64-v{ver}-setup.exe": (win, "setup"),
        f"drcom-cli-windows-x86_64-v{ver}.zip": (win, "cli"),
    }
    for arch in ("aarch64", "x86_64"):
        mac, linux = f"{arch}-apple-darwin", f"{arch}-unknown-linux-gnu"
        deb_arch = "arm64" if arch == "aarch64" else "amd64"
        names.update({
            f"drcom-campus-macos-{arch}-v{ver}.app.tar.gz": (mac, "app_tar_gz"),
            f"drcom-campus-macos-{arch}-v{ver}.dmg": (mac, "dmg"),
            f"drcom-cli-macos-{arch}-v{ver}.tar.gz": (mac, "cli"),
            f"drcom-campus-linux-{arch}-v{ver}.tar.gz": (linux, "tar_gz"),
            f"drcom-cli-linux-{arch}-v{ver}.tar.gz": (linux, "cli"),
            f"drcom-campus-{rpm_ver}-1.{arch}.rpm": (linux, "rpm"),
            f"drcom-campus_{deb_ver}_{deb_arch}.deb": (linux, "deb"),
        })
    return names


def expected_assets(ver: str) -> set[str]:
    return set(release_assets(ver))


def verify_release(out: Path, ver: str) -> None:
    expected = expected_assets(ver)
    allowed = expected | {name + ".sha256" for name in expected} | {"SHA256SUMS"}
    entries = list(out.iterdir())
    unsafe = [p.name for p in entries if not p.is_file() or p.is_symlink() or p.name not in allowed]
    actual = {p.name for p in entries if p.name in expected and p.is_file()}
    if actual != expected or unsafe:
        raise ValueError(f"Release asset mismatch. Missing={expected - actual}; unexpected={unsafe}")
    lines = []
    for name in sorted(expected):
        path = out / name
        if not 0 < path.stat().st_size <= 512 * 1024 * 1024:
            raise ValueError(f"Empty or oversized release asset: {name}")
        sidecar = Path(str(path) + ".sha256")
        if not sidecar.is_file() or sidecar.stat().st_size > 4096:
            raise ValueError(f"Missing or oversized checksum: {name}")
        line = f"{checksum(path)}  {name}\n"
        if sidecar.read_text(encoding="utf-8") != line:
            raise ValueError(f"Checksum mismatch: {name}")
        lines.append(line)
    sums = out / "SHA256SUMS"
    content = "".join(lines)
    if sums.exists():
        if sums.read_text(encoding="utf-8") != content:
            raise ValueError("SHA256SUMS differs from verified assets")
    else:
        write_text(sums, content)
    print(f"Verified {len(expected)} assets across {len(TARGETS)} native targets.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    ver = commands.add_parser("version", help="Print workspace version; optionally verify v* tag")
    ver.add_argument("--tag")
    package = commands.add_parser("package", help="Package already-built native binaries (does not compile)")
    target_group = package.add_mutually_exclusive_group(required=True)
    target_group.add_argument("--target", choices=TARGETS)
    target_group.add_argument(
        "--platform",
        help=f"Friendly platform name ({', '.join((*CANONICAL_PLATFORMS, 'host'))})",
    )
    package.add_argument("--bin-dir", type=Path, help="Default: Cargo target directory/<triple>/release")
    package.add_argument("--out", type=Path, default=ROOT / "dist")
    package.add_argument("--revision", default="")
    package.add_argument("--tag")
    package.add_argument("--iscc", help="Inno Setup compiler path (Windows only)")
    verify = commands.add_parser("verify-release", help="Verify exact five-target asset set and merge SHA256SUMS")
    verify.add_argument("--out", type=Path, required=True)
    verify.add_argument("--tag", required=True)
    args = parser.parse_args()
    release_version = version(tag=args.tag)
    if args.command == "version":
        print(release_version)
    elif args.command == "verify-release":
        verify_release(args.out.resolve(), release_version)
    else:
        target = resolve_target(target=args.target, platform_name=args.platform)
        out = args.out.resolve()
        out.mkdir(parents=True, exist_ok=True)
        binary_dir = (args.bin_dir or release_dir(target)).resolve()
        # Only a newly-created temporary directory is cleaned; never recursively delete user paths.
        with tempfile.TemporaryDirectory(prefix=".package-", dir=out) as temp:
            stage = Path(temp)
            if "windows" in target:
                assets = windows_package(stage, out, binary_dir, release_version, target, args.revision, args.iscc)
            elif "apple" in target:
                assets = macos_package(stage, out, binary_dir, release_version, target, args.revision)
            else:
                assets = linux_package(stage, out, binary_dir, release_version, target, args.revision)
            write_checksums(assets, out)
            for asset in assets:
                print(f"{asset} ({asset.stat().st_size} bytes)")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError, StopIteration) as error:
        print(f"Packaging failed: {error}", file=sys.stderr)
        sys.exit(1)
