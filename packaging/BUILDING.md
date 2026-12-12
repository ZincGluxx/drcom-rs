# Native packaging and release operator notes

No extra Rust packaging crate/framework is used. `scripts/package.py` requires
Python **3.11+** and only its standard library. It packages **already built**
`drcom-campus`, `drcom-cli` and `drcom-daemon`, validates native file headers and
architecture, copies legal notices/config template, then emits checksums.

## Required native tools

- Windows x64: MSVC/Windows SDK for Rust, **Inno Setup 6** (`ISCC.exe`). The
  script auto-detects the normal installation path or accepts `--iscc PATH`.
  CI sets `-C target-feature=+crt-static` so portable builds do not depend on a
  separately installed Visual C++ runtime. To match CI locally, set `RUSTFLAGS`
  to that value before building.
- macOS: Xcode command-line tools plus the OS `sips`, `iconutil`, `codesign`,
  `hdiutil`. No Developer ID certificate, Apple account or secrets are required.
  Default builds use ad-hoc signing without notarization. Icons are generated from the
  existing GUI PNG with native tools; all executables are in `Contents/MacOS`.
- Linux x64 / arm64: GCC/Clang, `pkg-config`, GTK3, Ayatana AppIndicator, libxdo,
  D-Bus, X11/Wayland/xkbcommon, udev, fontconfig/freetype development packages.
  `.deb` needs `dpkg-dev` (`dpkg-shlibdeps`, `dpkg-deb`) and
  `desktop-file-utils`; `.rpm` needs `rpm` (`rpmbuild`, `rpm`). The workflow
  installs the exact apt list. `.deb` runtime linked library versions are
  calculated by `dpkg-shlibdeps` (`ubuntu-22.04` for x86_64, `ubuntu-24.04-arm`
  for aarch64), with dynamically loaded desktop/tray dependencies declared
  explicitly; `.rpm` uses `AutoReqProv: no` for cross-distro compatibility. A
  Secret Service provider is recommended. These are **not AppImages** and not
  static.

## Local builds

Run at the workspace root. You can use the unified `--platform` wrapper (which maps
friendly names to Cargo `--target` triples and sets `+crt-static` for Windows MSVC
by default) or invoke Cargo and `scripts/package.py` directly with the **same target
triple**:

```sh
# Unified --platform build (+ --package to invoke scripts/package.py):
python3 scripts/build.py --platform windows-x64 --package
python3 scripts/build.py --platform macos-arm64 --package
python3 scripts/build.py --platform macos-x64 --package
python3 scripts/build.py --platform linux-x64 --package
python3 scripts/build.py --platform linux-arm64 --package

# Cross-target type checking only (no linking):
python3 scripts/build.py --platform all --check

# Direct Cargo + package.py commands (--platform is also accepted by package.py):
cargo build --locked --release --workspace --bins --target x86_64-pc-windows-msvc
python scripts/package.py package --target x86_64-pc-windows-msvc

cargo build --locked --release --workspace --bins --target aarch64-apple-darwin
python3 scripts/package.py package --target aarch64-apple-darwin

cargo build --locked --release --workspace --bins --target x86_64-apple-darwin
python3 scripts/package.py package --target x86_64-apple-darwin

cargo build --locked --release --workspace --bins --target x86_64-unknown-linux-gnu
python3 scripts/package.py package --target x86_64-unknown-linux-gnu

cargo build --locked --release --workspace --bins --target aarch64-unknown-linux-gnu
python3 scripts/package.py package --target aarch64-unknown-linux-gnu
```

Both scripts use `cargo metadata` to locate release binaries, including
`CARGO_TARGET_DIR` and Cargo configuration overrides. Pass an explicit
`--bin-dir` to `package.py package` to package without Cargo installed.
Use `--bin-dir target/release` for an ordinary local release build without
`--target`. `--out DIRECTORY` changes output (default `dist/`). `--revision SHA`
records source provenance. Optional `--tag v1.6.0` rejects workspace/tag mismatch.
The macOS packaging command must run natively for the selected architecture;
there is no cross-compilation or universal binary claim.

Plain `ISCC.exe setup.iss` remains supported after a local release build: version
comes from the GUI executable's Cargo version resource, binaries from
`target/release`, legal files from the repo root and output goes to `dist`.
CI overrides version, numeric file version, binary/staging/output directories
using preprocessor `/D` options. No hard-coded version needs updating in ISS.

The old `bash scripts/package-linux.sh` local command remains a wrapper around
locked workspace build + the new Python packager.

## CI, manual artifacts and release safety

`.github/workflows/native.yml` runs format, Clippy (`-D warnings`), locked native
workspace tests and package unit tests on Windows x64, macOS arm64, macOS x64,
Linux x64 (`ubuntu-22.04`), and Linux arm64 (`ubuntu-24.04-arm`). Every Cargo
build/test/Clippy command uses `--locked`; `Cargo.lock` is checked for changes.
Rust is pinned to 1.98.0 with rustfmt/Clippy.

- Ordinary branch pushes run formatting and portable Python tests. Pull requests run the five-target matrix with read-only permissions.
- Pushes to `main` and manual dispatch also build all five package sets. These artifacts expire in 14 days. Manual dispatch only produces artifacts, even on a tag.
- A stable `v<workspace.package.version>` tag push must match the workspace version. Once all five native jobs succeed, the release job verifies all 17 primary assets and their individual checksums, generates `SHA256SUMS`, then publishes the 35 files and `packaging/RELEASE-NOTES.txt` as the release description. This job alone has write access. An existing release blocks publication.
- The desktop and CLI check GitHub Releases directly. No separate update service or publisher keys need to be provisioned. Release integrity depends on the security of the GitHub project, its build pipeline and HTTPS.

### Optional macOS release credentials

The hosted matrix uses ad-hoc signing. On a trusted native Mac, set `DRCOM_MACOS_SIGN_IDENTITY` to an installed Developer ID Application certificate identity for timestamped signing with the hardened runtime. For notarization, additionally set `DRCOM_MACOS_NOTARY_PROFILE` to an existing keychain profile. Packaging submits the app, DMG and CLI to `notarytool`, waits for acceptance, and staples and validates the app and DMG. Keep Apple credentials in the keychain. The default path needs no Apple account.

## Release assets

The 17 primary assets cover all five targets.

- Windows x64 receives a setup EXE, portable ZIP and standalone CLI ZIP.
- macOS arm64 and x64 each receive an `.app.tar.gz`, DMG and standalone CLI TAR.GZ.
- Linux x64 and arm64 each receive a portable TAR.GZ, DEB (`amd64` or `arm64`), RPM (`x86_64` or `aarch64`) and standalone CLI TAR.GZ.

Each asset gets a `.sha256` sidecar. The aggregate `SHA256SUMS` completes the 35-file release. All archives, app bundles and installers include LICENSE, NOTICE, THIRD-PARTY-NOTICES.md, `drcom.ini.example`, `BUILD-INFO.json` and `RELEASE-NOTES.txt`.

## Linux installation

The root `install.sh` detects x86_64 or aarch64. With no version argument, it resolves GitHub's `releases/latest` link and checks the project and stable version in the resulting URL. You may specify `--version vX.Y.Z` for an earlier release.

The downloader needs Bash 4+, curl, tar, and sha256sum or shasum. It requires the matching GitHub `.sha256` sidecar for every version and downloads the archive from GitHub first. An explicit `--mirror` adds a fallback HTTPS origin without credentials, paths or tokens. Use `--no-mirror` to disable it. With an explicit version, `DRCOM_INSTALL_BASE_URL` may instead supply a fallback HTTPS directory for the archive. Both fallbacks use the checksum fetched from GitHub. If GitHub's release metadata or checksum is unavailable, installation stops.

After extraction `packaging/install.sh` installs GUI, CLI and daemon at user level. Only `--autostart` enables startup. Existing startup settings survive a normal upgrade. `--uninstall` removes programs and launchers and retains account data. No daemon service is enabled.

## Self-tests

```sh
python -m unittest discover -s scripts -p 'test_*.py' -v
cargo test --locked -p drcom-update
for script in install.sh packaging/install.sh scripts/package-linux.sh; do bash -n "$script"; done
shellcheck install.sh packaging/install.sh scripts/package-linux.sh
# Linux only, isolated HOME and a local HTTPS server
python3 scripts/test_install.py
# Check the 17 packages and 17 individual checksums and merge SHA256SUMS
python scripts/package.py verify-release --out release-assets --tag v1.6.0
```

Portable tests cover package layouts, supported targets, binary architecture checks and tampering. Native macOS DMG/codesign and Linux dpkg/rpmbuild checks run on their corresponding GitHub runners. A credentialed Mac is needed to verify Developer ID signing and notarization.
