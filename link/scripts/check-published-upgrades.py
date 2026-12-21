"""Run the actual released Mac updaters in temporary app folders on a hosted Mac."""
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
import os
import plistlib
import subprocess as sp
import zipfile

assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
assert os.environ.get("GITHUB_REPOSITORY") == "snoaper/Evani.Link"
assert os.uname().machine == "arm64" and os.uname().sysname == "Darwin"
releases = {
    "0.7.12": "fa9ffa4a94f3c842e2f34042467d4bd5e7babe0206a228ede29bc870d5823ac4",
    "0.7.13": "d797715447ffedc7d57df552042b6d87d75e80640a4afc8b07bada5ef20a9112",
    "0.7.14": "f4835c2240c9142f1c470aaaf00fe2173ce86d14fc0c16444c358ecacf4103dc",
}
target = "0.7.15"
digest = "276afbe918eb5aa26d4f40a75c1f78defbb7eb90b935b8b85acc7a68442ea675"
report = []

def verify(app, version):
    plist = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    assert plist["CFBundleVersion"] == version
    assert plist["CFBundleIdentifier"] == "app.evani.link"
    sp.run(["/usr/bin/codesign","--verify","--strict","--deep",app], check=True)

def files(app):
    return {f.relative_to(app):sha256(f.read_bytes()).digest() for f in app.rglob("*") if f.is_file()}

def upgrade(version, expected, base):
    base.mkdir()
    home = base / "home"
    home.mkdir()
    env = dict(os.environ, HOME=str(home))
    package = f"Evani-Link-Codex-{version}-macOS-Apple-Silicon.zip"
    url = f"https://github.com/snoaper/Evani.Link/releases/download/v{version}/{package}"
    old = base / package
    sp.run(["/usr/bin/curl","--disable","-fsSL","--proto","=https","--proto-redir","=https",
            "--retry","3","--max-time","120","-o",old,url],check=True)
    assert sha256(old.read_bytes()).hexdigest() == expected
    sp.run(["/usr/bin/ditto","-x","-k",old,base/"unpacked"],check=True)
    apps = base / "Applications"
    apps.mkdir()
    app = apps/"Evani.Link.app"
    (base/"unpacked/Evani Link/Evani.Link.app").rename(app)
    helper = app/"Contents/MacOS/evani-link-updater"
    def run(*args):
        return sp.check_output([helper,*args], text=True, env=env, timeout=300).strip()
    verify(app,version)
    before = files(app)
    status = run("--check")
    print(version,status,flush=True)
    assert target in status and "ready" in status
    verify(app,version)
    assert files(app) == before
    staged, = home.glob("Library/Caches/EvaniLinkUpdates/*/ready/package.zip")
    assert sha256(staged.read_bytes()).hexdigest() == digest
    reference = base/"expected"
    sp.run(["/usr/bin/ditto","-x","-k",staged,reference],check=True)
    official = files(reference/"Evani Link/Evani.Link.app")
    installed = run("--apply")
    assert f"Installed {target}" in installed
    verify(app,target)
    assert files(app) == official
    saved = apps/f".Evani.Link-before-{target}.app"
    verify(saved,version)
    assert files(saved) == before
    assert target in run("--check-automatic")
    assert not run("--ready")
    tools = sp.check_output([app/"Contents/MacOS/evani-link-codex","tools"],text=True,env=env)
    assert '"link_update"' in tools
    return f"{version} -> {target}: signed GitHub download, unchanged until apply, {len(official)} app files matched, recovery verified, new update receiver present."

with TemporaryDirectory() as work:
    for old_ver, old_sha in releases.items():
        message = upgrade(old_ver, old_sha, Path(work)/old_ver)
        print(message,flush=True)
        report.append(message)

output = Path("dist/macos")
output.mkdir(parents=True,exist_ok=True)
with zipfile.ZipFile(output/"published-release-checks.zip","w") as archive:
    archive.writestr("checks.txt", "\n".join(report) + "\n")
