"""Offline checks of the GitHub release files produced by the five native jobs."""
from pathlib import Path
import tempfile
import unittest

import package


class UpdateReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)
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

    def test_release_has_exactly_35_files_after_merge(self):
        sums = self.out / "SHA256SUMS"
        sums.unlink()  # The native workflow uploads only packages and sidecars.
        package.verify_release(self.out, self.ver)
        expected = package.expected_assets(self.ver)
        self.assertEqual({p.name for p in self.out.iterdir()},
                         expected | {name + ".sha256" for name in expected} | {"SHA256SUMS"})
        self.assertEqual(len(list(self.out.iterdir())), 35)
        self.assertEqual(sums.read_text(),
                         "".join((self.out / (name + ".sha256")).read_text() for name in sorted(expected)))
        package.verify_release(self.out, self.ver)
        sums.write_text("tampered")
        with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
            package.verify_release(self.out, self.ver)

    def test_missing_sidecar_cannot_be_reconstructed_from_download(self):
        target = next(self.out.glob("*.sha256"))
        target.unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            package.verify_release(self.out, self.ver)
        self.assertFalse(target.exists())

    def test_wrong_filename_and_extra_entries_are_rejected(self):
        sidecar = next(self.out.glob("*.sha256"))
        line = sidecar.read_text()
        for changed in (line.split()[0] + "  unexpected.tar.gz\n", line * 2):
            sidecar.write_text(changed)
            with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
                package.verify_release(self.out, self.ver)
