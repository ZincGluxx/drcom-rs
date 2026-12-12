"""Unit tests for the unified --platform build script (no Cargo execution)."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import build  # noqa: E402
import package  # noqa: E402


class BuildTests(unittest.TestCase):
    def test_build_environment_excludes_signing_key(self):
        env = build.build_env("aarch64-apple-darwin", False, False, {
            "DRCOM_RELEASE_PUBLIC_KEY_B64": "public",
            "DRCOM_RELEASE_PRIVATE_KEY_B64": "fixture",
        })
        self.assertEqual(env, {"DRCOM_RELEASE_PUBLIC_KEY_B64": "public"})

    def test_platform_aliases_and_triples(self):
        cases = {
            "windows-x64": "x86_64-pc-windows-msvc",
            "windows": "x86_64-pc-windows-msvc",
            "macos-arm64": "aarch64-apple-darwin",
            "macos-x64": "x86_64-apple-darwin",
            "linux-x64": "x86_64-unknown-linux-gnu",
            "linux-arm64": "aarch64-unknown-linux-gnu",
            "x86_64-pc-windows-msvc": "x86_64-pc-windows-msvc",
        }
        for alias, expected in cases.items():
            self.assertEqual(package.resolve_target(platform_name=alias), expected)

        with self.assertRaisesRegex(ValueError, "Unsupported platform"):
            package.resolve_target(platform_name="freebsd-x64")

    def test_all_requires_check(self):
        with self.assertRaisesRegex(ValueError, "--check"):
            build.resolve_platforms("all", check_only=False)
        self.assertEqual(build.resolve_platforms("all", check_only=True), list(package.TARGETS))

    def test_windows_crt_static_default_and_opt_out(self):
        env_default = build.build_env("x86_64-pc-windows-msvc", check_only=False, no_crt_static=False, base_env={})
        self.assertEqual(env_default.get("RUSTFLAGS"), "-C target-feature=+crt-static")

        env_opt_out = build.build_env("x86_64-pc-windows-msvc", check_only=False, no_crt_static=True, base_env={})
        self.assertNotIn("RUSTFLAGS", env_opt_out)

        env_custom = build.build_env(
            "x86_64-pc-windows-msvc",
            check_only=False,
            no_crt_static=False,
            base_env={"RUSTFLAGS": "-C target-cpu=native"},
        )
        self.assertEqual(env_custom["RUSTFLAGS"], "-C target-cpu=native")

    def test_cross_os_guard_rejects_unconfigured_foreign_build(self):
        with patch.object(build, "host_os_family", return_value="windows"):
            build.ensure_buildable_on_host("x86_64-pc-windows-msvc", {})
            with self.assertRaisesRegex(ValueError, "CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER"):
                build.ensure_buildable_on_host("aarch64-apple-darwin", {})
            build.ensure_buildable_on_host(
                "x86_64-unknown-linux-gnu",
                {"CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER": "x86_64-linux-gnu-gcc"},
            )

    def test_macos_host_allows_both_apple_architectures(self):
        with patch.object(build, "host_os_family", return_value="macos"):
            build.ensure_buildable_on_host("aarch64-apple-darwin", {})
            build.ensure_buildable_on_host("x86_64-apple-darwin", {})

    def test_main_dry_run_and_package_dispatch(self):
        with patch.object(package, "run") as mock_run:
            build.main(["--platform", "macos-arm64", "--check", "--dry-run"])
            mock_run.assert_not_called()

        custom_dir = package.ROOT / "custom build" / "x86_64-pc-windows-msvc" / "release"
        with (patch.object(build, "host_os_family", return_value="windows"),
              patch.object(package, "release_dir", return_value=custom_dir) as resolve,
              patch.object(package, "run") as mock_run):
            build.main(["--platform", "windows-x64", "--package", "--tag", "v1.5.0"])
            self.assertEqual(mock_run.call_count, 2)
            cargo_cmd = mock_run.call_args_list[0].args[0]
            pkg_cmd = mock_run.call_args_list[1].args[0]
            resolve.assert_called_once_with("x86_64-pc-windows-msvc", mock_run.call_args_list[0].kwargs["env"])
            self.assertEqual(pkg_cmd[pkg_cmd.index("--bin-dir") + 1], str(custom_dir))
            self.assertEqual(
                cargo_cmd,
                ["cargo", "build", "--locked", "--release", "--workspace", "--bins", "--target", "x86_64-pc-windows-msvc"],
            )
            self.assertIn("--target", pkg_cmd)
            self.assertIn("x86_64-pc-windows-msvc", pkg_cmd)
            self.assertIn("--tag", pkg_cmd)
            self.assertIn("v1.5.0", pkg_cmd)

    def test_dry_run_does_not_require_cargo(self):
        with patch.object(build.subprocess, "run") as run:
            build.main(["--platform", "linux-x64", "--package", "--dry-run"])
            run.assert_not_called()

    def test_package_cannot_combine_with_check_or_debug(self):
        with self.assertRaisesRegex(ValueError, "--package"):
            build.main(["--platform", "windows-x64", "--check", "--package"])
        with self.assertRaisesRegex(ValueError, "--package"):
            build.main(["--platform", "windows-x64", "--debug", "--package"])


if __name__ == "__main__":
    unittest.main()
