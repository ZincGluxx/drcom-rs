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
- Only a stable `v<workspace.package.version>` tag push can enter the protected `release` signing environment. The workflow checks the tag and pinned public key before building. It verifies every primary asset and sidecar, creates `SHA256SUMS` and signs the raw UTF-8 payload in `update-v1.json` with Ed25519.
- A separate publishing job rechecks the 36 files, signature, Git revision, version, release notes, targets and hashes. This job alone has write access. An existing release blocks publication.

### Key provisioning

Use OpenSSL 3 for release signing and verification. Configure the repository variable `DRCOM_RELEASE_PUBLIC_KEY_B64` with the base64-encoded raw 32-byte Ed25519 public key. Pin the same value in the `release_key_b64` assignment in the root `install.sh`. Leave the placeholder empty on development branches until a release key has been provisioned. Without a pinned key the updater and signed installation fail closed.

Configure `DRCOM_RELEASE_PRIVATE_KEY_B64` only as a secret of the protected `release` environment. It holds a base64-encoded PKCS#8 DER private key. Restrict deployment to trusted version tags and require review. Keep this secret out of build environments, artifacts and logs. The signing step alone receives it. Tests generate temporary keys locally.

The current signing key ID is `release-2026-01`. To prepare for rotation, optionally pre-embed the next raw public key as `DRCOM_RELEASE_NEXT_PUBLIC_KEY_B64` in a build signed with the current key. Before switching signing keys to `release-2027-01`, coordinate the key ID, public key pin in `install.sh` and protected signing job. No runtime config can replace a pinned public key.

### Optional macOS release credentials

The hosted matrix uses ad-hoc signing. On a trusted native Mac, set `DRCOM_MACOS_SIGN_IDENTITY` to an installed Developer ID Application certificate identity for timestamped signing with the hardened runtime. For notarization, additionally set `DRCOM_MACOS_NOTARY_PROFILE` to an existing keychain profile. Packaging submits the app, DMG and CLI to `notarytool`, waits for acceptance, and staples and validates the app and DMG. Keep Apple credentials in the keychain. The default path needs no Apple account.

## Release assets

The 17 primary assets cover all five targets.

- Windows x64 receives a setup EXE, portable ZIP and standalone CLI ZIP.
- macOS arm64 and x64 each receive an `.app.tar.gz`, DMG and standalone CLI TAR.GZ.
- Linux x64 and arm64 each receive a portable TAR.GZ, DEB (`amd64` or `arm64`), RPM (`x86_64` or `aarch64`) and standalone CLI TAR.GZ.

Each asset gets a `.sha256` sidecar. The aggregate `SHA256SUMS` and signed `update-v1.json` complete the 36-file release. All archives, app bundles and installers include LICENSE, NOTICE, THIRD-PARTY-NOTICES.md, `drcom.ini.example`, `BUILD-INFO.json` and `RELEASE-NOTES.txt`.

## Linux installation

The root `install.sh` detects x86_64 or aarch64 and fetches the corresponding `drcom-campus-linux-<ARCH>-v<VERSION>.tar.gz`. It uses GitHub first. An explicit `--mirror` adds a fallback HTTPS origin without credentials, paths or tokens. Use `--no-mirror` to disable it. Use `DRCOM_INSTALL_BASE_URL` and an explicit `--version` to test a private HTTPS directory. The downloader needs Bash, curl, tar, SHA256, Python 3 and OpenSSL 3. It checks the signed release manifest, size and SHA256 before extracting. Explicit versions older than 1.6.0 retain legacy SHA256-only verification with a warning. The latest release always requires a signature.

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
# Verify all 36 signed release files against the checked-out revision
python scripts/package.py verify-signed --out release-assets --tag v1.6.0 --revision "$(git rev-parse HEAD)"
```

Portable tests cover package layouts, supported targets, binary architecture checks and tampering. Native macOS DMG/codesign and Linux dpkg/rpmbuild checks run on their corresponding GitHub runners. A credentialed Mac is needed to verify Developer ID signing and notarization.
