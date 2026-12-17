"""Optional signed Mac camera edition. No system changes or activation during packaging."""
import datetime
import hashlib
from pathlib import Path
import plistlib
import re
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
HOST = "app.evani.link"
CAMERA = HOST + ".camera"
EXTENSION = CAMERA + ".systemextension"
EXE = "EvaniLinkCamera"
INSTALL = "com.apple.developer.system-extension.install"
GROUPS = "com.apple.security.application-groups"
TEAM = "com.apple.developer.team-identifier"
APP_ID = "com.apple.application-identifier"
SANDBOX = "com.apple.security.app-sandbox"
NOTICE = "Let call apps use the camera you choose from a paired computer."
MEDIA = {"com.apple.security.device.audio-input": True, "com.apple.security.device.camera": True}


def team_for(profile, bundle, host=False):
    teams = profile.get("TeamIdentifier", [])
    if len(teams) != 1 or not re.fullmatch(r"[A-Z0-9]{10}", teams[0]):
        raise ValueError("A single Apple Team ID is required")
    team = teams[0]
    ent = profile.get("Entitlements", {})
    if ent.get(APP_ID) != f"{team}.{bundle}" or ent.get(TEAM) != team:
        raise ValueError(f"Provisioning profile does not match {bundle}")
    if host and ent.get(INSTALL) is not True:
        raise ValueError(f"The app profile must allow {INSTALL}")
    if ent.get("get-task-allow") or ent.get("com.apple.security.get-task-allow"):
        raise ValueError("Development profiles cannot be used for distribution")
    expires = profile.get("ExpirationDate")
    now = datetime.datetime.now(datetime.timezone.utc)
    if not expires or expires.replace(tzinfo=datetime.timezone.utc) <= now:
        raise ValueError("The provisioning profile has expired")
    if not profile.get("DeveloperCertificates"):
        raise ValueError("The provisioning profile does not include signing certificates")
    return team


def profile_from(path):
    if not path or not Path(path).is_file():
        raise ValueError("Set EVANI_MAC_APP_PROFILE to the Developer ID app provisioning profile")
    # Keep decoded profiles and certificates out of logs and the source tree.
    raw = subprocess.check_output(["/usr/bin/security", "cms", "-D", "-i", str(path)])
    return plistlib.loads(raw)


def request(env, cross):
    enabled = env.get("EVANI_MAC_CAMERA", "")
    if enabled in ("", "0"):
        return None
    if enabled != "1" or cross or env.get("EVANI_MAC_SIGN_IDENTITY", "").strip() in ("", "-"):
        raise ValueError("The call camera requires a native Developer ID Application build")
    if env.get("EVANI_MAC_INSTALLER_IDENTITY", "").strip() in ("", "-"):
        raise ValueError("The embedded microphone requires a Developer ID Installer identity")
    host_path = env.get("EVANI_MAC_APP_PROFILE")
    host = profile_from(host_path)
    team = team_for(host, HOST, host=True)
    camera_path = env.get("EVANI_MAC_CAMERA_PROFILE")
    camera = profile_from(camera_path) if camera_path else None
    if camera and team_for(camera, CAMERA) != team:
        raise ValueError("Camera and app must use the same team")
    return team, (host_path, host), (camera_path, camera)


def entitlements(team, extension, with_profile):
    ent = {GROUPS: [f"{team}.{HOST}"]}
    if extension:
        ent[SANDBOX] = True
    else:
        ent.update(MEDIA)
        ent[INSTALL] = True
    if with_profile:
        ent[TEAM] = team
        ent[APP_ID] = f"{team}.{CAMERA if extension else HOST}"
    return ent


def info(team, version):
    return dict(
        CFBundleIdentifier=CAMERA,
        CFBundleExecutable=EXE,
        CFBundleDisplayName="Evani.Link Camera",
        CFBundleName="Evani.Link Camera",
        CFBundleInfoDictionaryVersion="6.0",
        CFBundlePackageType="SYSX",
        CFBundleVersion=version,
        CFBundleShortVersionString=version,
        LSMinimumSystemVersion="14.0",
        NSSystemExtensionUsageDescription=NOTICE,
        CMIOExtension={"CMIOExtensionMachServiceName": f"{team}.{CAMERA}"},
    )


def write_entitlements(scratch, name, values):
    path = scratch / f"{name}.plist"
    path.write_bytes(plistlib.dumps(values))
    return ["--entitlements", str(path)]


def verify(bundle, team, identifier, expected, profile, scratch):
    req = (f'anchor apple generic and identifier "{identifier}" and certificate leaf[subject.OU] = "{team}"'
           ' and certificate 1[field.1.2.840.113635.100.6.2.6] exists'
           ' and certificate leaf[field.1.2.840.113635.100.6.1.13] exists')
    subprocess.run(["codesign", "--verify", "--strict", "--deep", "-R=" + req, str(bundle)], check=True)
    raw = subprocess.check_output(["codesign", "--display", "--xml", "--entitlements", "-", str(bundle)])
    if plistlib.loads(raw) != expected:
        raise ValueError(f"Signed entitlements changed for {identifier}")
    if profile:
        cert_root = scratch / f"{identifier}.cert"
        subprocess.run(["codesign", "--display", "--extract-certificates=" + str(cert_root), str(bundle)], check=True)
        leaf = hashlib.sha256(Path(str(cert_root) + "0").read_bytes()).digest()
        if not any(hashlib.sha256(cert).digest() == leaf for cert in profile["DeveloperCertificates"]):
            raise ValueError(f"Signing certificate is outside the profile for {identifier}")


def embed(app, version, settings, options, scratch):
    team, (host_path, _), (ext_path, ext_profile) = settings
    extension = app / "Contents" / "Library" / "SystemExtensions" / EXTENSION
    binary = extension / "Contents" / "MacOS" / EXE
    binary.parent.mkdir(parents=True, exist_ok=False)
    (extension / "Contents" / "Info.plist").write_bytes(plistlib.dumps(info(team, version)))
    shutil.copyfile(host_path, app / "Contents" / "embedded.provisionprofile")
    if ext_path:
        shutil.copyfile(ext_path, extension / "Contents" / "embedded.provisionprofile")
    subprocess.run(["/bin/bash", str(HERE / "build.sh"), str(binary.resolve())], check=True)
    expected = entitlements(team, True, bool(ext_path))
    flags = write_entitlements(scratch, "extension", expected)
    subprocess.run([*options, *flags, str(extension)], check=True)
    verify(extension, team, CAMERA, expected, ext_profile, scratch)
    return (write_entitlements(scratch, "app", entitlements(team, False, True)),
            write_entitlements(scratch, "agent", MEDIA))


def verify_app(app, settings, scratch):
    team, (_, host_profile), _ = settings
    verify(app, team, HOST, entitlements(team, False, True), host_profile, scratch)
    verify(app / "Contents/MacOS/evani-link-agent", team, HOST + ".evani-link-agent",
           MEDIA, None, scratch)
