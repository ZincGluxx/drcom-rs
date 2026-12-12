#!/usr/bin/env python3
"""Unified single-branch build helper mapping --platform names to Cargo targets."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import platform as sys_platform
import subprocess
import sys

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import package  # noqa: E402


def host_os_family() -> str:
    """Return normalized host OS family ('windows', 'macos', 'linux', or raw name)."""
    system = sys_platform.system().lower()
    if system == "darwin":
        return "macos"
    return system


def target_os_family(target: str) -> str:
    """Return OS family for a supported Cargo target triple."""
    if "windows" in target:
        return "windows"
    if "apple" in target:
        return "macos"
    if "linux" in target:
        return "linux"
    raise ValueError(f"Unknown target OS family: {target!r}")


def custom_linker_var(target: str) -> str:
    """Return Cargo's environment variable name for a target-specific linker."""
    return f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER"


def resolve_platforms(platform_arg: str, check_only: bool) -> list[str]:
    """Resolve --platform into one or more Cargo target triples."""
    if platform_arg.strip().lower() == "all":
        if not check_only:
            raise ValueError(
                "`--platform all` requires `--check` because linking native binaries "
                "across Windows, macOS, and Linux needs each OS's native SDK/toolchain "
                "(or use .github/workflows/native.yml)."
            )
        return list(package.TARGETS)
    return [package.resolve_target(platform_name=platform_arg)]


def ensure_buildable_on_host(target: str, env: dict[str, str]) -> None:
    """Reject cross-OS native linking unless a target linker is explicitly configured."""
    host_os = host_os_family()
    target_os = target_os_family(target)
    if host_os == target_os or env.get(custom_linker_var(target)):
        return
    raise ValueError(
        f"Cannot natively build/link {target} on {host_os} without `{custom_linker_var(target)}` "
        f"and the target OS SDK/libraries. Use `--check` for cross-target type checking, "
        f"or build on a native runner / GitHub Actions (.github/workflows/native.yml)."
    )


def build_env(target: str, check_only: bool, no_crt_static: bool, base_env: dict[str, str] | None = None) -> dict[str, str]:
    """Prepare environment variables, matching CI's +crt-static on Windows MSVC."""
    env = dict(os.environ if base_env is None else base_env)
    # The signing job runs package.py sign-release separately. Build scripts,
    # Cargo metadata and third-party build dependencies need only public keys.
    env.pop("DRCOM_RELEASE_PRIVATE_KEY_B64", None)
    if not check_only and not no_crt_static and target == "x86_64-pc-windows-msvc" and not env.get("RUSTFLAGS"):
        env["RUSTFLAGS"] = "-C target-feature=+crt-static"
    return env


def cargo_command(target: str, check_only: bool, debug: bool) -> list[str]:
    """Construct the locked Cargo invocation for a resolved target triple."""
    if check_only:
        return ["cargo", "check", "--locked", "--workspace", "--all-targets", "--target", target]
    cmd = ["cargo", "build", "--locked"]
    if not debug:
        cmd.append("--release")
    cmd.extend(["--workspace", "--bins", "--target", target])
    return cmd


def package_command(target: str, args: argparse.Namespace, binary_dir: Path) -> list[str]:
    """Construct the scripts/package.py command for a release target."""
    cmd = [sys.executable, str(SCRIPTS_DIR / "package.py"), "package", "--target", target]
    cmd.extend(["--bin-dir", str(binary_dir)])
    if args.out is not None:
        cmd.extend(["--out", str(args.out)])
    if args.revision:
        cmd.extend(["--revision", args.revision])
    if args.tag:
        cmd.extend(["--tag", args.tag])
    if args.iscc:
        cmd.extend(["--iscc", args.iscc])
    return cmd


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    """Parse CLI arguments for unified --platform build and packaging."""
    supported = ", ".join((*package.CANONICAL_PLATFORMS, "host", "all"))
    parser = argparse.ArgumentParser(
        description="Build (or type-check) drcom-rs from the single workspace using --platform."
    )
    parser.add_argument(
        "--platform",
        default="host",
        help=f"Target platform ({supported}, or a Cargo target triple). Default: host.",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--check",
        action="store_true",
        help="Run `cargo check --locked --workspace --all-targets` instead of linking binaries.",
    )
    mode.add_argument(
        "--debug",
        action="store_true",
        help="Build debug binaries instead of release binaries.",
    )
    parser.add_argument(
        "--package",
        action="store_true",
        help="Run scripts/package.py after building release binaries.",
    )
    parser.add_argument(
        "--no-crt-static",
        action="store_true",
        help="Do not inject `RUSTFLAGS=-C target-feature=+crt-static` for Windows MSVC.",
    )
    parser.add_argument("--out", type=Path, help="Output directory forwarded to package.py (default: dist/).")
    parser.add_argument("--revision", default="", help="Source revision forwarded to package.py.")
    parser.add_argument("--tag", help="Release tag forwarded to package.py.")
    parser.add_argument("--iscc", help="Inno Setup compiler path forwarded to package.py (Windows only).")
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print resolved target(s), environment overrides, and commands without running them.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> None:
    """Entry point for unified --platform builds."""
    args = parse_args(argv)
    if args.package and (args.check or args.debug):
        raise ValueError("`--package` requires a release build (cannot combine with `--check` or `--debug`).")

    targets = resolve_platforms(args.platform, args.check)
    for target in targets:
        env = build_env(target, args.check, args.no_crt_static)
        if not args.check and not args.dry_run:
            ensure_buildable_on_host(target, env)

        cmd = cargo_command(target, args.check, args.debug)
        if args.dry_run:
            extra = f"RUSTFLAGS={env['RUSTFLAGS']!r} " if env.get("RUSTFLAGS") != os.environ.get("RUSTFLAGS") else ""
            print(f"[dry-run] {target}: {extra}{' '.join(cmd)}")
        else:
            package.run(cmd, cwd=package.ROOT, env=env)

        if args.package:
            binary_dir = (Path("<cargo-target-dir>") / target / "release"
                          if args.dry_run else package.release_dir(target, env))
            pkg_cmd = package_command(target, args, binary_dir)
            if args.dry_run:
                print(f"[dry-run] {target}: {' '.join(pkg_cmd)}")
            else:
                package.run(pkg_cmd, cwd=package.ROOT, env=env)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Build failed: {error}", file=sys.stderr)
        sys.exit(1)
