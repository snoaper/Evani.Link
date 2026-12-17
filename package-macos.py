"""Build the Apple silicon application and its optional Codex marketplace."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import stat
import struct
import subprocess
import tempfile
import zipfile

from link.installer.macos.camera import package_camera

ROOT = Path(__file__).resolve().parent
LINK = ROOT / "link"
MAC = LINK / "installer/macos"
PROGRAMS = ("evani-link", "evani-link-agent", "evani-link-tray",
            "evani-link-codex", "evani-link-jobhost")
MAC_BUILD = "0.7.8"


def install_plugin(resources):
    market = resources / "Codex"
    shutil.copytree(ROOT / ".agents", market / ".agents")
    plugin = market / "plugins/evani-link"
    shutil.copytree(ROOT / "plugins/evani-link", plugin,
                    ignore=shutil.ignore_patterns("bin", "*.exe"))
    manifest = plugin / "mcp.json"
    cfg = json.loads(manifest.read_text())
    server = cfg["mcpServers"]["evani_link"]
    server.update(command="/bin/sh", args=["./bridge.sh"], cwd="./")
    manifest.write_text(json.dumps(cfg, indent=2) + "\n", encoding="utf-8")
    (plugin / "bridge.sh").write_bytes((MAC / "bridge.sh").read_bytes().replace(b"\r\n", b"\n"))
    return json.loads((plugin / "plugin.json").read_text())["version"]


def sign(app, tool, camera):
    identity = os.environ.get("EVANI_MAC_SIGN_IDENTITY", "").strip()
    if tool:
        if identity:
            raise ValueError("EVANI_MAC_SIGN_IDENTITY needs native macOS codesign")
        subprocess.run([tool, "sign", "--timestamp-url", "none", str(app)], check=True)
    else:
        # A stable certificate lets macOS recognise the same publisher on
        # updates. Never silently fall back to ad hoc if signing fails.
        options = ["codesign", "--force", "--sign", identity or "-"]
        if identity and identity != "-":
            options.append("--options=runtime")
        else:
            options.append("--timestamp=none")
        with tempfile.TemporaryDirectory() as tmp:
            scratch = Path(tmp)
            host_flags, agent_flags = [], []
            if camera:
                options.append("--timestamp")
                host_flags, agent_flags = package_camera.embed(app, MAC_BUILD, camera, options, scratch)
            for name in PROGRAMS:
                if name != "evani-link-tray":  # signed as the bundle's main executable
                    extra = agent_flags if name == "evani-link-agent" else []
                    subprocess.run([*options, *extra, "--identifier", f"app.evani.link.{name}",
                                    str(app / "Contents/MacOS" / name)], check=True)
            subprocess.run([*options, *host_flags, str(app)], check=True)
            if camera:
                package_camera.verify_app(app, camera, scratch)
        subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], check=True)


def upgrade_compatibility(previous, candidate):
    """Check the previous Mac app's and Keychain helper's actual requirements.

    Matching a bundle ID alone is insufficient, especially for ad hoc builds.
    Never change, weaken or transplant requirements to make an update match.
    """
    codesign = "/usr/bin/codesign"
    for package_path in (previous, candidate):
        with (package_path / "Contents/Info.plist").open("rb") as f:
            if plistlib.load(f)["CFBundleIdentifier"] != "app.evani.link":
                raise ValueError(f"{package_path} is not the Evani.Link app")
        subprocess.run([codesign, "--verify", "--strict", "--deep", str(package_path)], check=True)
    changes = []
    for label, rel in [("Accessibility", "."), ("Keychain", "Contents/MacOS/evani-link-agent")]:
        result = subprocess.run([codesign, "-d", "-r-", str(previous / rel)],
                                check=True, text=True, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT)
        rules = [line.removeprefix("# ").removeprefix("designated => ")
                 for line in result.stdout.splitlines()
                 if line.removeprefix("# ").startswith("designated => ")]
        if len(rules) != 1 or not rules[0]:
            raise ValueError(f"Unable to read the old {label} signing requirement")
        check = subprocess.run([codesign, "--verify", "--strict", "-R=" + rules[0],
                                str(candidate / rel)], capture_output=True, text=True)
        if check.returncode:
            changes.append(label)
    return changes


def check_upgrade(app, tool):
    baseline = os.environ.get("EVANI_MAC_PREVIOUS_APP", "").strip()
    if tool:
        if baseline:
            raise ValueError("Upgrade verification needs native macOS codesign")
        return
    previous = Path(baseline or "/Applications/Evani.Link.app").resolve()
    if not baseline and not previous.exists():
        return
    try:
        changed = upgrade_compatibility(previous, app)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        if baseline:
            raise
        print(f"Warning: could not compare against the installed Evani.Link signature ({error}).")
        return
    if not changed:
        print("Previous app and agent signing requirements matched.")
        return
    message = "Mac signing requirement changed for " + " and ".join(changed) + "."
    if baseline:
        raise ValueError(message + " Check the signing identity before releasing an update.")
    print("Warning: " + message + " macOS may ask for approval again.")
    if "Accessibility" in changed:
        print("If the switch already looks on, choose Replace old approval on Home.")


def package(args):
    camera = package_camera.request(os.environ, args.rcodesign)
    args.output = args.output.resolve()
    stage = args.output / "Evani Link"
    stage.mkdir(exist_ok=False, parents=True)
    app = stage / "Evani.Link.app"
    binary = app / "Contents/MacOS"
    resources = app / "Contents/Resources"
    binary.mkdir(parents=True)
    resources.mkdir()
    shutil.copyfile(ROOT / "LICENSE", resources / "LICENSE")
    version = install_plugin(resources)
    mic = "Evani.Link Microphone.pkg"
    if args.rcodesign:
        # Cross packagers must supply the same component built by the Mac SDK.
        shutil.copyfile(args.bin / mic, resources / mic)
    else:
        subprocess.run(["/bin/bash", str(MAC / "microphone/build.sh"),
                        str(resources / mic)], check=True)
    info = plistlib.loads((MAC / "Info.plist.part").read_bytes())
    # Keep the existing 0.7.0 peer version. macOS distinguishes the revised app by build.
    info.update(CFBundleShortVersionString=version, CFBundleVersion=MAC_BUILD)
    if camera:
        info["NSSystemExtensionUsageDescription"] = package_camera.NOTICE
    (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
    # Modern ICNS supports PNG members at these three resolutions.
    icons = b""
    for tag, png, size in [(b"icp5", "32x32.png", 32), (b"ic07", "128x128.png", 128),
                           (b"ic10", "icon.png", 1024)]:
        data = (LINK / "crates/link-tray/icons" / png).read_bytes()
        assert struct.unpack_from(">II", data, 16) == (size, size)
        icons += tag + struct.pack(">I", len(data) + 8) + data
    (resources / "AppIcon.icns").write_bytes(b"icns" + struct.pack(">I", len(icons) + 8) + icons)
    for name in PROGRAMS:
        src = args.bin / name
        with src.open("rb") as f:
            if struct.unpack("<IIII", f.read(16))[:2] != (0xfeedfacf, 0x0100000c):
                raise ValueError(f"{name} must be an arm64 Mach-O")
        dest = binary / name
        shutil.copyfile(src, dest)
        dest.chmod(0o755)
    shutil.copytree(LINK / "notices/aarch64-apple-darwin", resources / "Notices")
    shutil.copytree(LINK / "third-party", resources / "ThirdParty")
    shutil.copyfile(LINK / "CREDITS.md", resources / "CREDITS.md")
    shutil.copyfile(LINK / "notices/non-crate-components.md", resources / "Notices/Other.md")
    shutil.copyfile(MAC / "Start here.txt", stage / "Start here.txt")
    shutil.copyfile(ROOT / "LICENSE", stage / "LICENSE")
    sign(app, args.rcodesign, camera)
    check_upgrade(app, args.rcodesign)
    out = args.output / f"Evani-Link-Codex-{MAC_BUILD}-macOS-Apple-Silicon.zip"
    with zipfile.ZipFile(out, "x", zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
        for item in sorted(stage.rglob("*")):
            if not item.is_file():
                continue
            entry = zipfile.ZipInfo.from_file(item, item.relative_to(args.output).as_posix())
            entry.create_system = 3
            extension = app / "Contents/Library/SystemExtensions" / package_camera.EXTENSION
            is_camera = item == extension / "Contents/MacOS" / package_camera.EXE
            mode = 0o755 if item.parent == binary or item.name == "bridge.sh" or is_camera else 0o644
            entry.external_attr = (stat.S_IFREG | mode) << 16
            archive.writestr(entry, item.read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
    with zipfile.ZipFile(out) as archive:
        assert archive.testzip() is None
    digest = hashlib.sha256(out.read_bytes()).hexdigest()
    out.with_suffix(".zip.sha256").write_text(f"{digest}  {out.name}\n", encoding="ascii")
    print(out, digest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=LINK / "target/aarch64-apple-darwin/release")
    parser.add_argument("--output", type=Path, default=ROOT / "dist/macos")
    parser.add_argument("--rcodesign", type=Path, help="Optional apple-codesign executable for cross builds")
    package(parser.parse_args())
