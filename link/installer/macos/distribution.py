"""Trusted packaging and verification steps for the official macOS release.

No Apple private key or App Store Connect credential is needed on the Mac.
The runner accepts only a small, already signed driver or a checked release
asset from this repository. No downloaded software is launched here.
"""

import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import re
import runpy
import stat
import subprocess
import urllib.request
import sys
import tempfile
import zipfile

MAC = Path(__file__).resolve().parent
ROOT = MAC.parents[2]
PACK = runpy.run_path(str(ROOT / "package-macos.py"))
VERSION = (ROOT / "link/APP_VERSION").read_text().strip()
TEAM = (MAC / "developer-team.txt").read_text().strip()
REPO = "snoaper/Evani.Link"
DRIVER = "EvaniLinkMicrophone.driver"
DRIVER_FILES = {"Contents/Info.plist", "Contents/MacOS/EvaniLinkMicrophone",
                "Contents/_CodeSignature/CodeResources"}
MIC = "Evani.Link Microphone.pkg"
APP = "Evani.Link.app"
VERIFY = ROOT / "dist/verification"
INPUT = MAC / "release-input"
OUTPUT = ROOT / "dist/macos"
LIMIT = 384 * 1024 * 1024
LAST_ADHOC = "30e097e893b03a48695b197150abba904480d43f59e14bb5f0bba8cf24b96c89"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as f:
        h = hashlib.sha256()
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def validate_zip(z, prefix, limit=LIMIT):
    total = 0
    names = set()
    for entry in z.infolist():
        name = entry.filename
        total += entry.file_size
        require(total <= limit and len(names) < 1024, "Unexpected archive size")
        require(entry.orig_filename == name and name.startswith(prefix + "/") and not entry.is_dir() and
                ":" not in name and "\\" not in name and
                not set(name.split("/")) & {"", ".", ".."} and
                stat.S_ISREG(entry.external_attr >> 16), "Unexpected archive entry")
        require(name.casefold() not in names, "Duplicate entry")
        names.add(name.casefold())
    require(names and z.testzip() is None, "Damaged archive")


def driver_files(driver):
    require(driver.name == DRIVER, "Expected microphone driver")
    items = {p.relative_to(driver).as_posix() for p in driver.rglob("*") if not p.is_dir()}
    require(items == DRIVER_FILES and not any(p.is_symlink() for p in driver.rglob("*")),
            "Unexpected microphone contents")
    require((driver / "Contents/Info.plist").read_bytes().replace(b"\r\n", b"\n") ==
            (MAC / "microphone/Info.plist").read_bytes().replace(b"\r\n", b"\n"),
            "Unexpected driver metadata")


def driver_archive(driver, dest):
    driver_files(driver)
    with zipfile.ZipFile(dest, "x") as archive:
        for name in sorted(DRIVER_FILES):
            entry = zipfile.ZipInfo(DRIVER + "/" + name)
            entry.create_system = 3
            mode = 0o755 if name.startswith("Contents/MacOS/") else 0o644
            entry.external_attr = (stat.S_IFREG | mode) << 16
            archive.writestr(entry, (driver / name).read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
    require(dest.stat().st_size <= 44000, "Component exceeds dispatch size")


def unpack_driver(blob, dest):
    require(0 < len(blob) <= 44000, "Unexpected driver transport size")
    with zipfile.ZipFile(io.BytesIO(blob)) as z:
        validate_zip(z, DRIVER, 1024 * 1024)
        require(set(z.namelist()) == {DRIVER + "/" + f for f in DRIVER_FILES}, "Driver file list")
        z.extractall(dest)
    driver = dest / DRIVER
    driver_files(driver)
    (driver / "Contents/MacOS/EvaniLinkMicrophone").chmod(0o755)
    return driver


def unpack_preview(source, dest):
    """Open the expected product in a fresh staging directory, never in place."""
    require(not dest.exists(), "Use a fresh staging directory")
    with zipfile.ZipFile(source) as z:
        validate_zip(z, "Evani Link")
        base = f"Evani Link/{APP}/Contents/"
        info = plistlib.loads(z.read(base + "Info.plist"))
        require(info["CFBundleIdentifier"] == "app.evani.link" and
                info["CFBundleExecutable"] == "evani-link-tray" and
                info["CFBundleVersion"] == VERSION, "Preview product or version mismatch")
        binaries = {base + "MacOS/" + tool for tool in PACK["PROGRAMS"]}
        require({name for name in z.namelist() if name.startswith(base + "MacOS/")} == binaries,
                "Unexpected Mach-O program list")
        require(base + "Resources/" + MIC in z.namelist(), "Missing microphone package")
        for name in binaries:
            with z.open(name) as f:
                require(f.read(8) == bytes.fromhex("cffaedfe0c000001"), "Expected arm64 Mach-O")
        z.extractall(dest)


def output(*args):
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT).stdout.strip()


def check_identity(path, identifier):
    requirement = (f'identifier "{identifier}" and anchor apple generic and '
                   'certificate 1[field.1.2.840.113635.100.6.2.6] exists and '
                   'certificate leaf[field.1.2.840.113635.100.6.1.13] exists and '
                   f'certificate leaf[subject.OU] = "{TEAM}"')
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "--deep",
                    "-R=" + requirement, str(path)], check=True)
    details = output("/usr/bin/codesign", "-d", "--verbose=4", str(path))
    require("TeamIdentifier=" + TEAM in details and "Authority=Developer ID Application:" in details
            and "Timestamp=" in details and "runtime" in details, "Invalid Developer ID signature")
    lines = output("/usr/bin/codesign", "-d", "-r-", str(path)).splitlines()
    rules = [s.removeprefix("# ") for s in lines if s.removeprefix("# ").startswith("designated => ")]
    require(len(rules) == 1 and TEAM in rules[0] and identifier in rules[0] and
            "anchor apple" in rules[0] and "cdhash" not in rules[0], "Unstable code identity")


def check_release_files(folder):
    """Allow only the documented release files on the public verification branch."""
    contents = f"{APP}/Contents/"
    res = contents + "Resources/"
    files = {"Start here.txt", "LICENSE", contents + "Info.plist", contents + "CodeResources",
             contents + "_CodeSignature/CodeResources", res + "AppIcon.icns", res + MIC,
             res + "LICENSE", res + "CREDITS.md", res + "Notices/Other.md",
             res + "Codex/.agents/plugins/marketplace.json"}
    files.update(contents + "MacOS/" + tool for tool in PACK["PROGRAMS"])
    files.update(res + "Codex/plugins/evani-link/" + entry for entry in
                 ("LICENSE", "bridge.sh", "icon.png", "mcp.json", "plugin.json",
                  "skills/evani-link/SKILL.md", "skills/evani-link/agents/openai.yaml"))
    for source, target in (("link/notices/aarch64-apple-darwin", "Notices"),
                           ("link/third-party", "ThirdParty")):
        base = ROOT / source
        files.update(res + target + "/" + p.relative_to(base).as_posix()
                     for p in base.rglob("*") if p.is_file())
    actual = {p.relative_to(folder).as_posix() for p in folder.rglob("*") if p.is_file()}
    require(actual == files, "Unexpected public release file list")
    for doc in (MAC / "Start here.txt", ROOT / "LICENSE"):
        require((folder / doc.name).read_bytes().replace(b"\r\n", b"\n") ==
                doc.read_bytes().replace(b"\r\n", b"\n"), "Unexpected release documentation")


def check_public(path):
    """Only distribute the signed microphone or the stapled release app."""
    with tempfile.TemporaryDirectory() as work:
        if path.name == "driver.zip":
            driver = unpack_driver(path.read_bytes(), Path(work))
            programs = [driver / "Contents/MacOS/EvaniLinkMicrophone"]
        else:
            require(path.name == f"Evani-Link-Codex-{VERSION}-macOS-Apple-Silicon.zip", "Unexpected release name")
            unpack_preview(path, Path(work) / "stage")
            check_release_files(Path(work) / "stage/Evani Link")
            contents = Path(work) / "stage/Evani Link" / APP / "Contents"
            require((contents / "CodeResources").is_file(), "Missing stapled ticket")
            programs = [contents / "MacOS" / name for name in PACK["PROGRAMS"]]
        for program in programs:
            binary = program.read_bytes()
            require(TEAM.encode() in binary and b"Developer ID Application" in binary,
                    "Expected the release team's signed executable")
        for item in Path(work).rglob("*"):
            if not item.is_file():
                continue
            require(item.suffix.lower() not in {".p8", ".pfx", ".p12", ".pem", ".key", ".dpapi"},
                    "Unexpected credential file")
            require(not re.search(rb"-----BEGIN (?:RSA |ENCRYPTED |EC |OPENSSH )?PRIVATE KEY-----",
                                  item.read_bytes()), "Unexpected secret in package")
    print("Public package contents checked.")


def publish_check(name, files):
    OUTPUT.mkdir(parents=True, exist_ok=True)
    path = OUTPUT / name
    with zipfile.ZipFile(path, "x", zipfile.ZIP_DEFLATED) as z:
        for item in files:
            z.write(item, item.name)
    path.with_suffix(".zip.sha256").write_text(f"{digest(path)}  {name}\n", encoding="ascii")


def assemble():
    dest = ROOT / "dist/installer"
    dest.mkdir(parents=True, exist_ok=False)
    signed = INPUT / "driver.zip"
    require(signed.stat().st_size <= 44000, "Oversize driver archive")
    with tempfile.TemporaryDirectory() as work:
        driver = unpack_driver(signed.read_bytes(), Path(work))
        check_identity(driver, "app.evani.link.microphone")
        package = dest / MIC
        subprocess.run(["/bin/bash", str(MAC / "microphone/package.sh"),
                        str(driver), str(package)], check=True)
        print("Checked the signed microphone and assembled its package.")
        (dest / "installer.sha256").write_text(digest(package) + "\n", encoding="ascii")
        publish_check("mac-installer.zip", [package, dest / "installer.sha256"])


def download(url, out, limit=LIMIT):
    request = urllib.request.Request(url, headers={"User-Agent": "Evani-Link-release-check"})
    with urllib.request.urlopen(request, timeout=90) as response, out.open("xb") as f:
        require(response.geturl().startswith("https://"), "HTTPS required")
        while chunk := response.read(1024 * 1024):
            require(f.tell() + len(chunk) <= limit, "Unexpected download size")
            f.write(chunk)


def previous_manifest(data):
    """Use the same signed public channel and pinned key as the installed updater."""
    require(0 < len(data) <= 1024, "Unexpected update manifest length")
    body, separator, signature = data.rpartition(b"\n")
    require(separator and re.fullmatch(rb"[0-9a-f]{128}", signature), "Missing update signature")
    key = (ROOT / "link/crates/link-updater/release-key.hex").read_text().strip()
    require(re.fullmatch(r"[a-f0-9]{64}", key), "Unexpected update key")
    # Use Node's Ed25519 verifier, also used to sign the public update manifests.
    verify = """
const crypto = require('node:crypto')
const key = crypto.createPublicKey({type:'spki', format:'der',
  key:Buffer.from('302a300506032b6570032100' + process.argv[1], 'hex')})
if (!crypto.verify(null, require('node:fs').readFileSync(0), key,
                   Buffer.from(process.argv[2], 'hex'))) process.exit(1)
"""
    result = subprocess.run(["node", "-e", verify, key, signature.decode("ascii")], input=body)
    require(result.returncode == 0, "Previous release signature did not verify")
    fields = body.decode("ascii").split("\n")
    require(len(fields) == 5 and fields[0] == "Evani.Link release 1" and fields[2] == "macos-arm64",
            "Wrong product or platform")
    _, prior, _, size, sha = fields
    require(re.fullmatch(r"\d+\.\d+\.\d+", prior) and re.fullmatch(r"[0-9a-f]{64}", sha)
            and size.isdigit() and 0 < int(size) <= LIMIT, "Unexpected release metadata")
    return prior, int(size), sha


def fetch():
    VERIFY.mkdir(parents=True, exist_ok=False)
    base = f"https://github.com/{REPO}/releases"
    manifest = VERIFY / "previous.txt"
    download(f"{base}/latest/download/evani-link-macos-arm64.txt", manifest, 1024)
    prior, size, sha = previous_manifest(manifest.read_bytes())
    require(tuple(map(int, prior.split("."))) < tuple(map(int, VERSION.split("."))),
            "Expected an upgrade over the previous stable release")
    name = f"Evani-Link-Codex-{prior}-macOS-Apple-Silicon.zip"
    previous = VERIFY / "previous.zip"
    download(f"{base}/download/v{prior}/{name}", previous, size)
    require(previous.stat().st_size == size and digest(previous) == sha, "Previous archive mismatch")
    (VERIFY / "previous-version").write_text(prior)


def extract(path, folder, version):
    require(path.stat().st_size <= LIMIT, "Unexpected archive size")
    with zipfile.ZipFile(path) as z:
        validate_zip(z, "Evani Link")

    subprocess.run(["/usr/bin/ditto", "-x", "-k", str(path), str(folder)], check=True)
    app = folder / "Evani Link" / APP
    with (app / "Contents/Info.plist").open("rb") as f:
        info = plistlib.load(f)
    require(info["CFBundleVersion"] == version and info["CFBundleIdentifier"] == "app.evani.link"
            and info["CFBundleExecutable"] == "evani-link-tray", "Unexpected app metadata")
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "--deep", str(app)], check=True)
    return app


def check_entitlements(binary):
    # codesign defaults to a human-readable description of DER entitlements.
    # Request a machine-readable plist, keeping diagnostics off the data stream.
    data = subprocess.run(
        ["/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", str(binary)],
        check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout.strip()
    expected = (plistlib.loads((MAC / "agent.entitlements").read_bytes())
                if binary.name == "evani-link-agent" else {})
    actual = plistlib.loads(data) if data else {}
    require(actual == expected, f"Unexpected hardened runtime entitlements for {binary.name}")


def check_bundle(app):
    check_identity(app, "app.evani.link")
    for tool in PACK["PROGRAMS"]:
        binary = app / "Contents/MacOS" / tool
        subprocess.run(["/usr/bin/lipo", str(binary), "-verify_arch", "arm64"], check=True)
        if tool != "evani-link-tray":
            check_identity(binary, "app.evani.link." + tool)
        check_entitlements(binary)
    print("Verified the app and five helper identities and entitlements.")
    pkg = app / "Contents/Resources" / MIC
    report = output("/usr/sbin/pkgutil", "--check-signature", str(pkg))
    require("Developer ID Installer:" in report and f"({TEAM})" in report,
            "Missing Installer identity for this team")
    with tempfile.TemporaryDirectory() as work:
        folder = Path(work) / "expanded"
        subprocess.run(["/usr/sbin/pkgutil", "--expand-full", str(pkg), str(folder)], check=True)
        drivers = list(folder.rglob(DRIVER))
        require(len(drivers) == 1, "Unexpected embedded microphone package")
        driver_files(drivers[0])
        check_identity(drivers[0], "app.evani.link.microphone")
    print("Verified the app, all helper identities, installer and microphone driver.")


def verify():
    prior = (VERIFY / "previous-version").read_text().strip()
    old = extract(VERIFY / "previous.zip", VERIFY / "previous", prior)
    candidate = INPUT / "candidate.zip"
    app = extract(candidate, VERIFY / "candidate", VERSION)
    check_release_files(app.parent)
    check_bundle(app)
    if prior == "0.7.20" and VERSION == "0.7.21":
        require(digest(VERIFY / "previous.zip") == LAST_ADHOC, "Unexpected ad hoc predecessor")
        print("One-time transition from the verified 0.7.20 ad hoc build.")
    else:
        changes = PACK["upgrade_compatibility"](old, app)
        require(not changes, f"Signing requirements changed for {changes}")
        print("Previous app and agent signing requirements matched.")
    subprocess.run(["xcrun", "stapler", "validate", str(app)], check=True)
    subprocess.run(["/usr/sbin/spctl", "--assess", "--type", "execute", "--verbose=4", str(app)],
                   check=True)
    proof = dict(version=VERSION, previous=prior, team=TEAM, sha256=digest(candidate),
                 commit=os.environ["GITHUB_SHA"], notarized=True)
    (VERIFY / "mac-proof.json").write_text(json.dumps(proof) + "\n")
    publish_check("mac-verification.zip", [VERIFY / "mac-proof.json"])
    print("Verified stapled ticket and Gatekeeper assessment.")


if __name__ == "__main__":
    require(re.fullmatch(r"[A-Z0-9]{10}", TEAM), "Invalid Apple team")
    require(VERSION == PACK["MAC_BUILD"], "App build mismatch")
    if len(sys.argv) == 3 and sys.argv[1] == "check-public":
        check_public(Path(sys.argv[2]))
    elif len(sys.argv) == 4 and sys.argv[1] == "unpack":
        unpack_preview(Path(sys.argv[2]), Path(sys.argv[3]))
    elif len(sys.argv) == 4 and sys.argv[1] == "driver-zip":
        driver_archive(Path(sys.argv[2]), Path(sys.argv[3]))
    elif len(sys.argv) == 4 and sys.argv[1] == "app-zip":
        PACK["write_archive"](Path(sys.argv[2]), Path(sys.argv[3]))
    elif sys.argv[1:] == ["build-check"]:
        items = {p.name for p in INPUT.iterdir() if p.is_file() and not p.is_symlink()}
        if items == {"driver.zip"}:
            assemble()
        elif items == {"candidate.zip"}:
            fetch()
            verify()
        else:
            raise SystemExit("Supply exactly one signed release component")
    else:
        raise SystemExit("Expected build-check, unpack, driver-zip or app-zip")
