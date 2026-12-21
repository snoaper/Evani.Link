"""Offline release checks. No system keychain, network or signing key."""
import io
from pathlib import Path
import plistlib
import stat
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import distribution as release


class DistributionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_driver_transport_only_accepts_the_three_package_files(self):
        driver = self.root / release.DRIVER
        for name in release.DRIVER_FILES:
            path = driver / name
            path.parent.mkdir(parents=True, exist_ok=True)
            data = (release.MAC / "microphone/Info.plist").read_bytes() if name.endswith("Info.plist") else b"fixture"
            path.write_bytes(data)
        out = self.root / "driver.zip"
        release.driver_archive(driver, out)
        check = release.unpack_driver(out.read_bytes(), self.root / "check")
        self.assertEqual((check / "Contents/MacOS/EvaniLinkMicrophone").read_bytes(), b"fixture")
        (driver / "extra").write_bytes(b"keep")
        with self.assertRaises(ValueError):
            release.driver_archive(driver, self.root / "bad.zip")
        with zipfile.ZipFile(out, "a") as z:
            z.writestr(release.DRIVER + "/extra", b"unrelated")
        with self.assertRaises(ValueError):
            release.unpack_driver(out.read_bytes(), self.root / "other")

    def test_archive_roundtrip_preserves_version_identity_and_executable_bits(self):
        folder = self.root / "Evani Link"
        app = folder / release.APP / "Contents"
        (app / "MacOS").mkdir(parents=True)
        (app / "Resources").mkdir()
        info = {"CFBundleIdentifier": "app.evani.link", "CFBundleExecutable": "evani-link-tray",
                "CFBundleVersion": release.VERSION}
        (app / "Info.plist").write_bytes(plistlib.dumps(info))
        (app / "Resources" / release.MIC).write_bytes(b"microphone")
        (app / "CodeResources").write_bytes(b"notary ticket fixture")
        for tool in release.PACK["PROGRAMS"]:
            (app / "MacOS" / tool).write_bytes(bytes.fromhex("cffaedfe0c000001") + b"fixture")
        release.PACK["write_archive"](folder, self.root / "out")
        archive, = (self.root / "out").glob("*.zip")
        with zipfile.ZipFile(archive) as z:
            for info in z.infolist():
                if "/MacOS/" in info.filename:
                    self.assertTrue(info.external_attr >> 16 & 0o111)
        dest = self.root / "unpacked"
        release.unpack_preview(archive, dest)
        self.assertEqual((dest / "Evani Link" / release.APP / "Contents/CodeResources").read_bytes(),
                         b"notary ticket fixture")
        with self.assertRaises(ValueError):
            release.unpack_preview(archive, dest)
        with patch.object(release, "VERSION", "0.0.0"), self.assertRaises(ValueError):
            release.unpack_preview(archive, self.root / "wrong")
        (app / "MacOS" / "unknown").write_bytes(b"fixture")
        release.PACK["write_archive"](folder, self.root / "changed")
        altered, = (self.root / "changed").glob("*.zip")
        with self.assertRaises(ValueError):
            release.unpack_preview(altered, self.root / "invalid")

    def test_wrong_team_adhoc_and_per_build_requirements_fail(self):
        identifier = "app.evani.link"
        report = f"TeamIdentifier={release.TEAM}\nAuthority=Developer ID Application: Example\nTimestamp=now\nruntime"
        rule = f'designated => identifier "{identifier}" and anchor apple generic and certificate leaf[subject.OU] = "{release.TEAM}"'
        with patch.object(release.subprocess, "run") as verify:
            for details, requirements in [(report.replace(release.TEAM, "OTHER"), rule),
                                          ("Signature=adhoc", rule), (report, "designated => cdhash abc"),
                                          (report, rule + " and cdhash xyz"), (report, "missing")]:
                with patch.object(release, "output", side_effect=[details, requirements]), self.assertRaises(ValueError):
                    release.check_identity(self.root, identifier)
            with patch.object(release, "output", side_effect=[report, rule]):
                release.check_identity(self.root, identifier)
            command = verify.call_args.args[0]
            self.assertIn("--strict", command)
            self.assertIn("1.2.840.113635.100.6.1.13", command[-2])
            self.assertIn(release.TEAM, command[-2])

    def test_nonregular_duplicate_and_out_of_scope_entries_rejected(self):
        for name, mode in [("Evani Link/../escape", stat.S_IFREG),
                           ("Evani Link/alias", stat.S_IFLNK),
                           ("Other/name", stat.S_IFREG),
                           ("Evani Link/NAME", stat.S_IFREG),
                           ("Evani Link/dir:stream", stat.S_IFREG)]:
            data = io.BytesIO()
            with zipfile.ZipFile(data, "w") as z:
                for path, kind in [("Evani Link/name", stat.S_IFREG), (name, mode)]:
                    item = zipfile.ZipInfo(path)
                    item.external_attr = (kind | 0o644) << 16
                    z.writestr(item, b"fixture")
            with self.subTest(name=name), zipfile.ZipFile(data) as z, self.assertRaises(ValueError):
                release.validate_zip(z, "Evani Link")


if __name__ == "__main__":
    unittest.main()
