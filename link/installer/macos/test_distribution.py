"""Offline release checks. No system keychain, network or signing key."""
import io
from pathlib import Path
import plistlib
from subprocess import CompletedProcess
import shutil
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

    @unittest.skipUnless(shutil.which("node"), "The release verifier requires Node.js")
    def test_signed_public_update_record_and_corrupt_copies(self):
        # Published v0.7.20 signature. No signing material is needed for this test.
        record = (b"Evani.Link release 1\n0.7.20\nmacos-arm64\n25997065\n"
                  b"30e097e893b03a48695b197150abba904480d43f59e14bb5f0bba8cf24b96c89\n"
                  b"3c5e8d0832d645b3bd78c91e00bda64c6034b6a7dc8394db37294fa76ee3389e"
                  b"cc297994e1a490627c57b28fcc72a1ae935423fc1e23574a101782db143b3007")
        self.assertEqual(release.previous_manifest(record), ("0.7.20", 25997065, release.LAST_ADHOC))
        for bad in (record.replace(b"0.7.20", b"0.7.19"), record.replace(b"arm64", b"intel"),
                    record.replace(b"25997065", b"25997066"), record[:-1], record + b"\n", b"a" * 1025):
            with self.assertRaises(ValueError):
                release.previous_manifest(bad)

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

    def test_codesign_needs_xml_and_only_the_agent_takes_media_entitlements(self):
        agent = self.root / "evani-link-agent"
        tray = self.root / "evani-link-tray"
        media = (release.MAC / "agent.entitlements").read_bytes()
        with patch.object(release.subprocess, "run") as run:
            run.return_value = CompletedProcess([], 0, stdout=media)
            release.check_entitlements(agent)
            run.assert_called_once_with(
                ["/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", str(agent)],
                check=True, stdout=release.subprocess.PIPE, stderr=release.subprocess.PIPE)
            with self.assertRaisesRegex(ValueError, "evani-link-tray"):
                release.check_entitlements(tray)
            run.return_value = CompletedProcess([], 0, stdout=b"")
            release.check_entitlements(tray)
            with self.assertRaisesRegex(ValueError, "evani-link-agent"):
                release.check_entitlements(agent)
            run.return_value = CompletedProcess([], 0, stdout=b"[Dict]\n [Key] text only")
            with self.assertRaises(plistlib.InvalidFileException):
                release.check_entitlements(tray)

    def test_future_updates_must_satisfy_both_previous_signing_requirements(self):
        old, new = self.root / "old.app", self.root / "new.app"
        for app in old, new:
            (app / "Contents").mkdir(parents=True)
            (app / "Contents/Info.plist").write_bytes(
                plistlib.dumps({"CFBundleIdentifier": "app.evani.link"}))
        agent = "Contents/MacOS/evani-link-agent"
        rules = {str(old): 'identifier "app.evani.link"',
                 str(old / agent): 'identifier "app.evani.link.evani-link-agent"'}
        for fail, expected in [(None, []), (str(new), ["Accessibility"]),
                               (str(new / agent), ["Keychain"])]:
            checked = {}

            def codesign(command, **_):
                if "-r-" in command:
                    return CompletedProcess(command, 0, stdout="# designated => " + rules[command[-1]])
                if command[-2].startswith("-R="):
                    checked[command[-1]] = command[-2][3:]
                    return CompletedProcess(command, int(command[-1] == fail))
                return CompletedProcess(command, 0)

            with patch.object(release.subprocess, "run", side_effect=codesign):
                self.assertEqual(release.PACK["upgrade_compatibility"](old, new), expected)
            self.assertEqual(checked, {str(new): rules[str(old)], str(new / agent): rules[str(old / agent)]})
        with patch.object(release.subprocess, "run", return_value=CompletedProcess([], 0, stdout="")):
            with self.assertRaisesRegex(ValueError, "Unable to read"):
                release.PACK["upgrade_compatibility"](old, new)

    def test_public_layout_matches_packager_and_rejects_unexpected_files(self):
        folder = self.root / "Evani Link"
        app = folder / release.APP / "Contents"
        res = app / "Resources"
        release.PACK["install_plugin"](res)
        shutil.copytree(release.ROOT / "link/notices/aarch64-apple-darwin", res / "Notices")
        shutil.copytree(release.ROOT / "link/third-party", res / "ThirdParty")
        for name in ("Notices/Other.md", "CREDITS.md", "LICENSE", "AppIcon.icns", release.MIC):
            (res / name).touch()
        (app / "MacOS").mkdir()
        for tool in release.PACK["PROGRAMS"]:
            (app / "MacOS" / tool).touch()
        (app / "_CodeSignature").mkdir()
        for name in ("Info.plist", "CodeResources", "_CodeSignature/CodeResources"):
            (app / name).touch()
        for doc in (release.MAC / "Start here.txt", release.ROOT / "LICENSE"):
            shutil.copyfile(doc, folder / doc.name)
        release.check_release_files(folder)
        for extra in (folder / "extra.command", res / "private.txt", app / "unrelated"):
            extra.touch()
            with self.assertRaisesRegex(ValueError, "file list"):
                release.check_release_files(folder)
            extra.unlink()
        (folder / "Start here.txt").write_text("wrong instructions")
        with self.assertRaisesRegex(ValueError, "documentation"):
            release.check_release_files(folder)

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
