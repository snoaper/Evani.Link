//! BUILD-PLAN M9a acceptance checks 1 and 3 [PC], through the release tool: a
//! real passphrase-protected key made by `keygen`, `sign` over files on disk, and
//! `verify` with the agent's verifier, as a library and as the
//! `evani-link-release` program.
//!
//! Every key and file lives under `.evani/tmp/link-release/` (outside the `link/`
//! workspace) and is deleted when the test ends, pass or fail.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use link_release::{
    ArtifactSpec, PASSPHRASE_ENV, PubKeySource, ReleaseError, SECRET_KEY_COMMENT, SignOptions,
    keygen, load_key_ring, load_secret_key, sign_manifest, sign_release, verify_release,
};
use link_update::{
    ArtifactError, ArtifactKind, KeyRing, ManifestError, TrustedKey, verify_manifest,
};

const PASSPHRASE: &str = "correct horse battery staple, test only";
const BIN: &str = env!("CARGO_BIN_EXE_evani-link-release");

// ---------------------------------------------------------------- helpers

/// `.evani/tmp/link-release/` beside the `link/` workspace.
fn tmp_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-release")
}

/// A scratch folder under [`tmp_root`], deleted when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = tmp_root().join(format!("{test}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("make scratch folder");
        Scratch(std::fs::canonicalize(&dir).expect("canonical scratch folder"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn payload(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[1] ^ seed)
        .collect()
}

/// Writes a Windows installer, a macOS dmg and an unrelated note.
fn write_release_files(dir: &Path, version: &str) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let exe = dir.join(format!("Evani.Link_{version}_x64-setup.exe"));
    let dmg = dir.join(format!("Evani.Link_{version}_universal.dmg"));
    std::fs::write(&exe, payload(1, 300_000)).unwrap();
    std::fs::write(&dmg, payload(2, 200_001)).unwrap();
    std::fs::write(dir.join("release-notes.txt"), b"notes").unwrap();
    (exe, dmg)
}

fn options(artifacts: &Path, key: &Path, version: &str) -> SignOptions {
    SignOptions {
        artifacts_dir: artifacts.to_path_buf(),
        artifacts: Vec::new(),
        version: version.into(),
        channel: "stable".into(),
        released: Some("2026-11-15T12:00:00Z".into()),
        key_file: key.to_path_buf(),
        out_dir: None,
        replace: false,
    }
}

fn ring_from_pub(path: &Path) -> KeyRing {
    load_key_ring(&[PubKeySource::File(path.to_path_buf())]).expect("read the public key")
}

fn run_tool(args: &[&str], passphrase: Option<&str>) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove(PASSPHRASE_ENV);
    if let Some(p) = passphrase {
        cmd.env(PASSPHRASE_ENV, p);
    }
    cmd.output().expect("run evani-link-release")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn s(p: &Path) -> &str {
    p.to_str().expect("test paths are valid text")
}

// ---------------------------------------------------------------- check 3

#[test]
fn pc3_test_key_lives_under_evani_tmp_and_is_deleted_after() {
    let root = std::fs::canonicalize(tmp_root().parent().unwrap())
        .unwrap()
        .join("link-release");
    let secret;
    {
        let scratch = Scratch::new("pc3-key-place");
        let made = keygen(&scratch.path().join("keys"), PASSPHRASE).expect("make a test key");
        secret = made.secret_key_path.clone();
        assert!(
            secret.starts_with(&root),
            "{} is not under {}",
            secret.display(),
            root.display()
        );
        let link_dir =
            std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
        assert!(
            !secret.starts_with(&link_dir),
            "the test key must not be inside link/"
        );
        let content = std::fs::read_to_string(&secret).unwrap();
        assert!(content.starts_with(&format!("untrusted comment: {SECRET_KEY_COMMENT}\n")));
        assert!(made.public_key_path.is_file());
        assert!(
            made.public_key_text
                .starts_with("untrusted comment: minisign public key: ")
        );
        assert!(made.public_key_text.contains(&made.public_key_base64));
        assert!(secret.is_file());
    } // the scratch folder is deleted here
    assert!(!secret.exists(), "the test key is deleted after the test");
    assert!(!secret.parent().unwrap().exists());
}

#[test]
fn keygen_refuses_any_folder_inside_the_link_workspace() {
    let link_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for dir in [
        link_dir.join("release-keys-must-not-be-here"),
        link_dir.join("crates/link-release/keys"),
        link_dir.join("target/keys"),
    ] {
        let err = keygen(&dir, PASSPHRASE).unwrap_err();
        assert!(
            matches!(err, ReleaseError::KeyInsideCodeFolder { .. }),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .starts_with("The release key must stay outside every code folder")
        );
    }
    assert!(!link_dir.join("release-keys-must-not-be-here").exists());
    assert!(!link_dir.join("crates/link-release/keys").exists());
}

#[test]
fn keygen_refuses_any_folder_inside_another_rust_project() {
    let scratch = Scratch::new("other-project");
    let project = scratch.path().join("someproject");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    let err = keygen(&project.join("deep/keys"), PASSPHRASE).unwrap_err();
    assert!(
        matches!(err, ReleaseError::KeyInsideCodeFolder { .. }),
        "{err:?}"
    );
    assert!(!project.join("deep").exists());
}

#[test]
fn keygen_never_writes_over_a_key_and_wants_a_long_passphrase() {
    let scratch = Scratch::new("keygen-rules");
    let dir = scratch.path().join("keys");
    let err = keygen(&dir, "short").unwrap_err();
    assert_eq!(
        err.to_string(),
        "The passphrase must be at least 12 characters long."
    );
    let first = keygen(&dir, PASSPHRASE).unwrap();
    let before = std::fs::read(&first.secret_key_path).unwrap();
    let err = keygen(&dir, PASSPHRASE).unwrap_err();
    assert!(matches!(err, ReleaseError::KeyExists { .. }), "{err:?}");
    assert_eq!(std::fs::read(&first.secret_key_path).unwrap(), before);
}

#[test]
fn a_wrong_passphrase_is_named_plainly() {
    let scratch = Scratch::new("wrong-pass");
    let made = keygen(&scratch.path().join("keys"), PASSPHRASE).unwrap();
    let err = load_secret_key(&made.secret_key_path, "not the passphrase at all").unwrap_err();
    assert!(
        matches!(err, ReleaseError::WrongPassphrase { .. }),
        "{err:?}"
    );
    assert!(
        err.to_string()
            .starts_with("The passphrase is wrong for the release key at ")
    );
    // A public key file is not a secret key.
    let err = load_secret_key(&made.public_key_path, PASSPHRASE).unwrap_err();
    assert!(matches!(err, ReleaseError::NotASecretKey { .. }), "{err:?}");
}

// ---------------------------------------------------------------- check 1

#[test]
fn pc1_sign_and_verify_round_trip_with_the_release_tool() {
    let scratch = Scratch::new("pc1-round-trip");
    let made = keygen(&scratch.path().join("keys"), PASSPHRASE).unwrap();
    let release = scratch.path().join("release");
    write_release_files(&release, "0.2.1");

    let done = sign_release(
        &options(&release, &made.secret_key_path, "0.2.1"),
        PASSPHRASE,
    )
    .expect("sign the release");
    assert_eq!(done.skipped, ["release-notes.txt"]);
    assert_eq!(done.key_id, made.key_id);
    assert_eq!(
        done.built_in_key, None,
        "a test key is never a built-in key"
    );
    let m = done.verified.manifest();
    assert_eq!(m.version, "0.2.1");
    assert_eq!(m.released, "2026-11-15T12:00:00Z");
    let labels: Vec<String> = m.artifacts.iter().map(|a| a.label()).collect();
    assert_eq!(
        labels,
        ["macos/universal installer", "windows/x86_64 installer"]
    );
    assert_eq!(m.artifacts[1].size, 300_000);

    // The signature is minisign's: the trusted comment names version and channel.
    let sig = std::fs::read_to_string(&done.signature_path).unwrap();
    assert!(sig.contains("\ntrusted comment: evani-link-release version=0.2.1 channel=stable\n"));
    // The readable copy says the same as the signed bytes.
    let readable: link_update::ReleaseManifest =
        serde_json::from_str(&std::fs::read_to_string(&done.readable_path).unwrap()).unwrap();
    assert_eq!(&readable, m);

    let outcome = verify_release(
        &done.manifest_path,
        None,
        &ring_from_pub(&made.public_key_path),
        Some(&release),
    );
    assert!(outcome.all_good(), "{outcome:?}");
    assert_eq!(outcome.artifacts.len(), 2);

    // Signing again over the same files is refused unless asked.
    let err = sign_release(
        &options(&release, &made.secret_key_path, "0.2.1"),
        PASSPHRASE,
    )
    .unwrap_err();
    assert!(matches!(err, ReleaseError::OutputExists { .. }), "{err:?}");
    let mut again = options(&release, &made.secret_key_path, "0.2.1");
    again.replace = true;
    assert!(sign_release(&again, PASSPHRASE).is_ok());
}

#[test]
fn pc1_one_changed_byte_in_the_manifest_or_an_artifact_is_refused() {
    let scratch = Scratch::new("pc1-byte");
    let made = keygen(&scratch.path().join("keys"), PASSPHRASE).unwrap();
    let release = scratch.path().join("release");
    let (exe, _) = write_release_files(&release, "0.2.1");
    let done = sign_release(
        &options(&release, &made.secret_key_path, "0.2.1"),
        PASSPHRASE,
    )
    .unwrap();
    let keys = ring_from_pub(&made.public_key_path);

    // Every byte of manifest.json, one at a time.
    let original = std::fs::read(&done.manifest_path).unwrap();
    let sig = std::fs::read_to_string(&done.signature_path).unwrap();
    for i in 0..original.len() {
        let mut changed = original.clone();
        changed[i] ^= 0x01;
        assert!(
            matches!(
                verify_manifest(&changed, &sig, &keys),
                Err(ManifestError::BadSignature)
            ),
            "byte {i}"
        );
    }
    // On disk, through verify_release.
    let mut changed = original.clone();
    changed[original.len() / 2] ^= 0x01;
    std::fs::write(&done.manifest_path, &changed).unwrap();
    let outcome = verify_release(&done.manifest_path, None, &keys, Some(&release));
    assert!(matches!(outcome.manifest, Err(ManifestError::BadSignature)));
    assert!(
        outcome.artifacts.is_empty(),
        "no file is checked against a refused manifest"
    );
    std::fs::write(&done.manifest_path, &original).unwrap();

    // One byte of the Windows installer.
    let good = std::fs::read(&exe).unwrap();
    let mut bad = good.clone();
    bad[123_456] ^= 0x80;
    std::fs::write(&exe, &bad).unwrap();
    let outcome = verify_release(&done.manifest_path, None, &keys, Some(&release));
    assert!(outcome.manifest.is_ok());
    assert!(!outcome.all_good());
    let (artifact, result) = &outcome.artifacts[1];
    assert_eq!(artifact.kind, ArtifactKind::Installer);
    assert!(
        matches!(result, Err(ArtifactError::HashMismatch { .. })),
        "{result:?}"
    );
    std::fs::write(&exe, &good).unwrap();
    assert!(verify_release(&done.manifest_path, None, &keys, Some(&release)).all_good());
}

#[test]
fn pc1_unknown_key_refused_and_next_key_accepted() {
    let scratch = Scratch::new("pc1-keys");
    let current = keygen(&scratch.path().join("current"), PASSPHRASE).unwrap();
    let next = keygen(&scratch.path().join("next"), PASSPHRASE).unwrap();
    let stranger = keygen(&scratch.path().join("stranger"), PASSPHRASE).unwrap();
    let pub_text = |p: &Path| std::fs::read_to_string(p).unwrap();
    let ring = KeyRing::new(vec![
        TrustedKey::from_public_key_text("current", &pub_text(&current.public_key_path)).unwrap(),
        TrustedKey::from_public_key_text("next", &pub_text(&next.public_key_path)).unwrap(),
    ]);
    let release = scratch.path().join("release");
    write_release_files(&release, "0.2.1");

    // Signed by the "next" key: accepted, and the signer is named.
    let mut opts = options(&release, &next.secret_key_path, "0.2.1");
    opts.out_dir = Some(scratch.path().join("by-next"));
    let by_next = sign_release(&opts, PASSPHRASE).unwrap();
    let outcome = verify_release(&by_next.manifest_path, None, &ring, Some(&release));
    assert!(outcome.all_good(), "{outcome:?}");
    assert_eq!(outcome.manifest.as_ref().unwrap().signer(), "next");

    // Signed by a key in neither slot: refused.
    let mut opts = options(&release, &stranger.secret_key_path, "0.2.1");
    opts.out_dir = Some(scratch.path().join("by-stranger"));
    let by_stranger = sign_release(&opts, PASSPHRASE).unwrap();
    let outcome = verify_release(&by_stranger.manifest_path, None, &ring, Some(&release));
    match &outcome.manifest {
        Err(ManifestError::UnknownKey { key_id }) => {
            assert_eq!(key_id.as_deref(), Some(stranger.key_id.as_str()));
        }
        other => panic!("expected UnknownKey, got {other:?}"),
    }
    // And the built-in placeholder keys accept neither.
    let built_in = KeyRing::built_in().unwrap();
    for path in [&by_next.manifest_path, &by_stranger.manifest_path] {
        let outcome = verify_release(path, None, &built_in, None);
        assert!(matches!(
            outcome.manifest,
            Err(ManifestError::UnknownKey { .. })
        ));
    }
}

#[test]
fn pc1_trusted_comment_moved_to_another_version_is_refused() {
    let scratch = Scratch::new("pc1-comment");
    let made = keygen(&scratch.path().join("keys"), PASSPHRASE).unwrap();
    let keys = ring_from_pub(&made.public_key_path);
    let secret = load_secret_key(&made.secret_key_path, PASSPHRASE).unwrap();

    let release = scratch.path().join("release");
    write_release_files(&release, "0.2.1");
    let mut opts = options(&release, &made.secret_key_path, "0.2.1");
    opts.out_dir = Some(scratch.path().join("v021"));
    let v021 = sign_release(&opts, PASSPHRASE).unwrap();
    let mut opts = options(&release, &made.secret_key_path, "0.2.0");
    opts.out_dir = Some(scratch.path().join("v020"));
    let v020 = sign_release(&opts, PASSPHRASE).unwrap();

    let bytes_021 = std::fs::read(&v021.manifest_path).unwrap();
    let sig_021 = std::fs::read_to_string(&v021.signature_path).unwrap();
    let sig_020 = std::fs::read_to_string(&v020.signature_path).unwrap();

    // The 0.2.0 trusted comment (and its signature line) moved onto 0.2.1.
    let a: Vec<&str> = sig_021.lines().collect();
    let b: Vec<&str> = sig_020.lines().collect();
    let moved = format!("{}\n{}\n{}\n{}\n", a[0], a[1], b[2], b[3]);
    assert!(matches!(
        verify_manifest(&bytes_021, &moved, &keys),
        Err(ManifestError::BadSignature)
    ));
    // The 0.2.0 signature as a whole on the 0.2.1 manifest.
    assert!(matches!(
        verify_manifest(&bytes_021, &sig_020, &keys),
        Err(ManifestError::BadSignature)
    ));
    // A signature made for the same files listed as 0.2.0 (different bytes).
    let mut relabelled = v021.verified.manifest().clone();
    relabelled.version = "0.2.0".into();
    let (_, sig_labelled_020) = sign_manifest(&relabelled, &secret).unwrap();
    assert!(matches!(
        verify_manifest(&bytes_021, &sig_labelled_020, &keys),
        Err(ManifestError::BadSignature)
    ));
    // A real signature over the 0.2.1 bytes whose signed comment says 0.2.0.
    let public = minisign::PublicKey::from_secret_key(&secret).unwrap();
    let mislabelled = minisign::sign(
        Some(&public),
        &secret,
        std::io::Cursor::new(&bytes_021),
        Some("evani-link-release version=0.2.0 channel=stable"),
        None,
    )
    .unwrap()
    .into_string();
    let err = verify_manifest(&bytes_021, &mislabelled, &keys).unwrap_err();
    assert!(
        matches!(err, ManifestError::SignatureForOtherRelease { .. }),
        "{err:?}"
    );
}

#[test]
fn explicit_artifact_flags_override_the_name_patterns() {
    let scratch = Scratch::new("explicit");
    let made = keygen(&scratch.path().join("keys"), PASSPHRASE).unwrap();
    let release = scratch.path().join("release");
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(release.join("EvaniLink-arm.exe"), payload(3, 5000)).unwrap();
    std::fs::write(release.join("EvaniLink.app.tar.gz"), payload(4, 7000)).unwrap();
    let mut opts = options(&release, &made.secret_key_path, "0.2.1-rc.1");
    opts.channel = "preview".into();
    opts.artifacts = vec![
        ArtifactSpec {
            file_name: "EvaniLink-arm.exe".into(),
            os: "windows".into(),
            arch: "aarch64".into(),
            kind: ArtifactKind::Installer,
        },
        link_release::parse_artifact_flag("EvaniLink.app.tar.gz=macos/aarch64/app-archive")
            .unwrap(),
    ];
    let done = sign_release(&opts, PASSPHRASE).unwrap();
    let m = done.verified.manifest();
    assert_eq!(m.channel, "preview");
    assert!(
        m.artifact_for("windows", "aarch64", ArtifactKind::Installer)
            .is_some()
    );
    assert!(
        m.artifact_for("macos", "aarch64", ArtifactKind::AppArchive)
            .is_some()
    );

    // A named file that is not there is refused before anything is written.
    let mut opts = options(&release, &made.secret_key_path, "0.2.1");
    opts.out_dir = Some(scratch.path().join("missing"));
    opts.artifacts =
        vec![link_release::parse_artifact_flag("nothing.exe=windows/x86_64/installer").unwrap()];
    let err = sign_release(&opts, PASSPHRASE).unwrap_err();
    assert!(
        matches!(err, ReleaseError::ArtifactMissing { .. }),
        "{err:?}"
    );
    assert!(!scratch.path().join("missing").exists());
}

#[test]
fn sign_refuses_bad_versions_channels_and_empty_folders() {
    let scratch = Scratch::new("sign-rules");
    let made = keygen(&scratch.path().join("keys"), PASSPHRASE).unwrap();
    let release = scratch.path().join("release");
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(release.join("readme.txt"), b"x").unwrap();
    let err = sign_release(
        &options(&release, &made.secret_key_path, "0.2.1"),
        PASSPHRASE,
    )
    .unwrap_err();
    assert!(matches!(err, ReleaseError::NoArtifacts { .. }), "{err:?}");
    let err = sign_release(
        &options(&release, &made.secret_key_path, "v0.2.1"),
        PASSPHRASE,
    )
    .unwrap_err();
    assert!(matches!(err, ReleaseError::Version(_)), "{err:?}");
    let mut opts = options(&release, &made.secret_key_path, "0.2.1");
    opts.channel = "Stable Channel".into();
    assert!(sign_release(&opts, PASSPHRASE).is_err());
    let mut opts = options(&release, &made.secret_key_path, "0.2.1");
    opts.released = Some("yesterday".into());
    assert!(sign_release(&opts, PASSPHRASE).is_err());
    write_release_files(&release, "0.2.1");
    let err = sign_release(
        &options(&release, &made.secret_key_path, "0.2.1"),
        "wrong passphrase!!",
    )
    .unwrap_err();
    assert!(
        matches!(err, ReleaseError::WrongPassphrase { .. }),
        "{err:?}"
    );
    assert!(!release.join("manifest.json").exists());
}

// ---------------------------------------------------------------- the program

#[test]
fn pc1_cli_keygen_sign_verify_and_refusals() {
    let scratch = Scratch::new("cli");
    let keys = scratch.path().join("keys");
    let release = scratch.path().join("release");
    let (exe, _) = write_release_files(&release, "0.2.1");

    // keygen
    let out = run_tool(&["keygen", "--out", s(&keys)], Some(PASSPHRASE));
    assert!(out.status.success(), "{}", text(&out));
    let printed = text(&out);
    assert!(printed.contains("Made a new release key"), "{printed}");
    let pub_line = std::fs::read_to_string(keys.join("evani-link-release.pub"))
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .to_string();
    assert!(printed.contains(&pub_line), "the public key is printed");

    // keygen with no passphrase and no terminal: refused, nothing hangs.
    let out = run_tool(&["keygen", "--out", s(&scratch.path().join("k2"))], None);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("No passphrase was given."));

    // keygen inside the workspace: refused.
    let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cli-keys-must-not-be-here");
    let out = run_tool(&["keygen", "--out", s(&inside)], Some(PASSPHRASE));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("must stay outside every code folder"));
    assert!(!inside.exists());

    // sign
    let key = keys.join("evani-link-release.key");
    let out = run_tool(
        &[
            "sign",
            "--artifacts",
            s(&release),
            "--version",
            "0.2.1",
            "--channel",
            "stable",
            "--key",
            s(&key),
            "--released",
            "2026-11-15T12:00:00Z",
        ],
        Some(PASSPHRASE),
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("Signed Evani.Link 0.2.1 (stable channel"),
        "{}",
        text(&out)
    );
    assert!(
        text(&out).contains("release-notes.txt"),
        "skipped files are listed"
    );

    // verify: good
    let manifest = release.join("manifest.json");
    let pubkey = keys.join("evani-link-release.pub");
    let out = run_tool(
        &["verify", "--manifest", s(&manifest), "--pubkey", s(&pubkey)],
        None,
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("Signature: good"));
    assert!(text(&out).contains("All checks passed."));

    // verify against the built-in placeholder keys: refused.
    let out = run_tool(
        &["verify", "--manifest", s(&manifest), "--pubkey", "built-in"],
        None,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("signed with a key this copy of Evani.Link does not trust"));

    // verify after one artifact byte changed: refused.
    let mut bytes = std::fs::read(&exe).unwrap();
    bytes[10] ^= 0x01;
    std::fs::write(&exe, &bytes).unwrap();
    let out = run_tool(
        &["verify", "--manifest", s(&manifest), "--pubkey", s(&pubkey)],
        None,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("FAILED"));
    assert!(text(&out).contains("does not match its BLAKE3 checksum"));
    // ... but the signature alone still checks out.
    let out = run_tool(
        &[
            "verify",
            "--manifest",
            s(&manifest),
            "--pubkey",
            s(&pubkey),
            "--no-artifacts",
        ],
        None,
    );
    assert!(out.status.success(), "{}", text(&out));

    // verify after one manifest byte changed: refused.
    let mut m = std::fs::read(&manifest).unwrap();
    m[20] ^= 0x01;
    std::fs::write(&manifest, &m).unwrap();
    let out = run_tool(
        &["verify", "--manifest", s(&manifest), "--pubkey", s(&pubkey)],
        None,
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("does not match its signature"));

    // keys and usage errors.
    let out = run_tool(&["keys"], None);
    assert!(out.status.success());
    assert!(text(&out).contains("placeholder"));
    let out = run_tool(&["sign", "--version"], None);
    assert_eq!(out.status.code(), Some(2));
    let out = run_tool(&["frobnicate"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("is not a command"));
}

/// Prints two fresh public keys whose secret halves exist only in memory and
/// are dropped at once. Used once to make `link-update/keys/*.pub` placeholders
/// (they were in fact made the same way with Python's `cryptography`).
#[test]
#[ignore = "manual: prints placeholder public keys"]
fn make_placeholder_public_keys() {
    for name in ["current", "next"] {
        // The secret half is never bound to a name, so it is gone at once.
        let minisign::KeyPair { pk, sk: _ } =
            minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let key = TrustedKey::from_base64(name, &pk.to_base64()).unwrap();
        println!(
            "untrusted comment: PLACEHOLDER Evani.Link release key \"{name}\", key ID {}, secret half never kept (replace at the D6 key ceremony)\n{}",
            key.key_id(),
            pk.to_base64()
        );
    }
}
