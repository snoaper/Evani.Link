//! BUILD-PLAN M9a acceptance check 1 [PC], on the agent's side: signatures are
//! checked with `minisign-verify` only. Keys here are made in memory with the
//! `minisign` crate (a dev-dependency, never linked into the agent) and never
//! touch the disk. Artifact files live under `.evani/tmp/link-update/` and are
//! deleted after each test.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use link_update::{
    Artifact, ArtifactError, ArtifactKind, KeyRing, ManifestError, ReleaseManifest, TrustedKey,
    UpdateDecision, digest_bytes, trusted_comment_for, verify_manifest, verify_manifest_files,
};
use proptest::prelude::*;

// ---------------------------------------------------------------- helpers

struct Key {
    pair: minisign::KeyPair,
}

impl Key {
    fn new() -> Self {
        Key {
            pair: minisign::KeyPair::generate_unencrypted_keypair().expect("make a test key"),
        }
    }

    fn trusted(&self, name: &str) -> TrustedKey {
        TrustedKey::from_base64(name, &self.pair.pk.to_base64()).expect("read test public key")
    }

    fn key_id(&self) -> String {
        self.trusted("x").key_id()
    }

    /// Signs `bytes` the way the release tool does, with any trusted comment.
    fn sign_with_comment(&self, bytes: &[u8], comment: &str) -> String {
        minisign::sign(
            Some(&self.pair.pk),
            &self.pair.sk,
            Cursor::new(bytes),
            Some(comment),
            Some("signature from a test key"),
        )
        .expect("sign")
        .into_string()
    }

    fn sign(&self, m: &ReleaseManifest) -> (Vec<u8>, String) {
        let bytes = m.to_canonical_bytes().unwrap();
        let sig = self.sign_with_comment(&bytes, &trusted_comment_for(&m.version, &m.channel));
        (bytes, sig)
    }
}

fn ring(keys: &[(&str, &Key)]) -> KeyRing {
    KeyRing::new(keys.iter().map(|(n, k)| k.trusted(n)).collect())
}

fn payload(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[0] ^ seed)
        .collect()
}

fn artifact_for(name: &str, os: &str, arch: &str, kind: ArtifactKind, bytes: &[u8]) -> Artifact {
    let d = digest_bytes(bytes);
    Artifact {
        os: os.into(),
        arch: arch.into(),
        kind,
        name: name.into(),
        size: d.size,
        blake3: d.blake3,
        sha256: d.sha256,
    }
}

fn manifest(version: &str, channel: &str) -> ReleaseManifest {
    ReleaseManifest::new(
        version,
        channel,
        "2026-11-15T12:00:00Z",
        vec![
            artifact_for(
                &format!("Evani.Link_{version}_x64-setup.exe"),
                "windows",
                "x86_64",
                ArtifactKind::Installer,
                &payload(1, 1000),
            ),
            artifact_for(
                &format!("Evani.Link_{version}_universal.dmg"),
                "macos",
                "universal",
                ArtifactKind::Installer,
                &payload(2, 1000),
            ),
        ],
    )
    .unwrap()
}

/// A scratch folder under `.evani/tmp/link-update/`, deleted when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-update");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = root.join(format!("{test}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("make scratch folder");
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------- check 1

#[test]
fn pc1_sign_and_verify_round_trip() {
    let current = Key::new();
    let next = Key::new();
    let m = manifest("0.2.1", "stable");
    let (bytes, sig) = current.sign(&m);
    let verified = verify_manifest(
        &bytes,
        &sig,
        &ring(&[("current", &current), ("next", &next)]),
    )
    .expect("a correctly signed manifest is accepted");
    assert_eq!(verified.manifest(), &m);
    assert_eq!(verified.version(), "0.2.1");
    assert_eq!(verified.channel(), "stable");
    assert_eq!(verified.signer(), "current");
    assert_eq!(verified.signer_key_id(), current.key_id());
    assert_eq!(verified.signed_bytes(), bytes.as_slice());
    assert_eq!(verified.signature_text(), sig);
    assert!(verified.require_version("0.2.1").is_ok());
    assert!(verified.require_channel("stable").is_ok());
    assert_eq!(
        verified.compare_with_running("0.2.0").unwrap().decision,
        UpdateDecision::Update
    );
}

#[test]
fn pc1_every_single_changed_byte_in_the_manifest_is_refused() {
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let (bytes, sig) = key.sign(&manifest("0.2.1", "stable"));
    assert!(verify_manifest(&bytes, &sig, &keys).is_ok());
    for i in 0..bytes.len() {
        for flip in [0x01u8, 0x20, 0x80] {
            let mut changed = bytes.clone();
            changed[i] ^= flip;
            match verify_manifest(&changed, &sig, &keys) {
                Err(ManifestError::BadSignature) => {}
                other => panic!("byte {i} xor {flip:#x}: expected BadSignature, got {other:?}"),
            }
        }
    }
    // One byte more or one byte less.
    let mut longer = bytes.clone();
    longer.push(b' ');
    assert!(matches!(
        verify_manifest(&longer, &sig, &keys),
        Err(ManifestError::BadSignature)
    ));
    assert!(matches!(
        verify_manifest(&bytes[..bytes.len() - 1], &sig, &keys),
        Err(ManifestError::BadSignature)
    ));
}

#[test]
fn pc1_one_changed_byte_in_an_artifact_is_refused() {
    let scratch = Scratch::new("artifact-byte");
    let key = Key::new();
    let m = manifest("0.2.1", "stable");
    let (bytes, sig) = key.sign(&m);
    let verified = verify_manifest(&bytes, &sig, &ring(&[("current", &key)])).unwrap();

    let installer = verified
        .artifact_for("windows", "x86_64", ArtifactKind::Installer)
        .unwrap()
        .clone();
    let good = payload(1, 1000);
    let path = scratch.0.join(&installer.name);
    std::fs::write(&path, &good).unwrap();
    let digest = verified
        .check_artifact_file(&installer, &path)
        .expect("intact file passes");
    assert_eq!(digest.size, 1000);

    for i in [0usize, 1, 499, 998, 999] {
        let mut changed = good.clone();
        changed[i] ^= 0x01;
        std::fs::write(&path, &changed).unwrap();
        let err = installer.check_file(&path).unwrap_err();
        assert!(
            matches!(err, ArtifactError::HashMismatch { hash: "BLAKE3", .. }),
            "byte {i}: {err:?}"
        );
        assert_eq!(
            err.to_string(),
            format!(
                "The file {} does not match its BLAKE3 checksum in the update list. It was refused as damaged or changed.",
                installer.name
            )
        );
    }

    // A file one byte longer or shorter is refused on size, before hashing.
    let mut longer = good.clone();
    longer.push(0);
    std::fs::write(&path, &longer).unwrap();
    assert!(matches!(
        installer.check_file(&path),
        Err(ArtifactError::SizeMismatch {
            expected: 1000,
            found: 1001,
            ..
        })
    ));
    std::fs::write(&path, &good[..999]).unwrap();
    assert!(matches!(
        installer.check_file(&path),
        Err(ArtifactError::SizeMismatch {
            expected: 1000,
            found: 999,
            ..
        })
    ));

    // A missing file is reported in plain words.
    std::fs::remove_file(&path).unwrap();
    let err = installer.check_file(&path).unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "The file {} could not be read: it is missing.",
            installer.name
        )
    );

    // The SHA-256 is checked too, not only BLAKE3: a manifest whose BLAKE3 is
    // right but whose SHA-256 is wrong refuses the intact file.
    std::fs::write(&path, &good).unwrap();
    let mut wrong_sha = installer.clone();
    wrong_sha.sha256 = "00".repeat(32);
    assert!(matches!(
        wrong_sha.check_file(&path),
        Err(ArtifactError::HashMismatch {
            hash: "SHA-256",
            ..
        })
    ));
    let results = verified.check_artifacts_in(&scratch.0);
    assert_eq!(results.len(), 2);
    assert!(results[1].1.is_ok(), "{:?}", results[1]);
    assert!(results[0].1.is_err(), "the dmg was never written");
}

#[test]
fn pc1_signed_by_an_unknown_key_is_refused() {
    let current = Key::new();
    let next = Key::new();
    let stranger = Key::new();
    let (bytes, sig) = stranger.sign(&manifest("0.2.1", "stable"));
    let err = verify_manifest(
        &bytes,
        &sig,
        &ring(&[("current", &current), ("next", &next)]),
    )
    .unwrap_err();
    match &err {
        ManifestError::UnknownKey { key_id } => {
            assert_eq!(key_id.as_deref(), Some(stranger.key_id().as_str()));
        }
        other => panic!("expected UnknownKey, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        "The update list was signed with a key this copy of Evani.Link does not trust, so it was refused."
    );
    // An empty ring trusts nothing.
    assert!(matches!(
        verify_manifest(&bytes, &sig, &KeyRing::default()),
        Err(ManifestError::UnknownKey { .. })
    ));
}

#[test]
fn pc1_built_in_placeholder_keys_accept_nothing_signed_by_a_new_key() {
    // Until the D6 ceremony the built-in keys are placeholders whose secret
    // halves were never kept; no key made now can sign for them.
    let key = Key::new();
    let (bytes, sig) = key.sign(&manifest("0.2.1", "stable"));
    assert!(matches!(
        link_update::verify_manifest_with_built_in_keys(&bytes, &sig),
        Err(ManifestError::UnknownKey { .. })
    ));
}

#[test]
fn pc1_signed_by_the_next_key_is_accepted() {
    let current = Key::new();
    let next = Key::new();
    let (bytes, sig) = next.sign(&manifest("0.2.1", "stable"));
    let verified = verify_manifest(
        &bytes,
        &sig,
        &ring(&[("current", &current), ("next", &next)]),
    )
    .expect("a manifest signed by the next key is accepted");
    assert_eq!(verified.signer(), "next");
    assert_eq!(verified.signer_key_id(), next.key_id());
    // The order of the ring does not matter.
    let verified = verify_manifest(
        &bytes,
        &sig,
        &ring(&[("next", &next), ("current", &current)]),
    )
    .unwrap();
    assert_eq!(verified.signer(), "next");
}

#[test]
fn pc1_trusted_comment_moved_to_another_version_is_refused() {
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let old = manifest("0.2.0", "stable");
    let new = manifest("0.2.1", "stable");
    let (old_bytes, old_sig) = key.sign(&old);
    let (new_bytes, new_sig) = key.sign(&new);
    assert!(verify_manifest(&old_bytes, &old_sig, &keys).is_ok());
    assert!(verify_manifest(&new_bytes, &new_sig, &keys).is_ok());

    // (a) A real signature over the 0.2.1 bytes whose signed comment names 0.2.0.
    let mislabelled = key.sign_with_comment(&new_bytes, &trusted_comment_for("0.2.0", "stable"));
    let err = verify_manifest(&new_bytes, &mislabelled, &keys).unwrap_err();
    assert!(
        matches!(err, ManifestError::SignatureForOtherRelease { .. }),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        "The signature was made for version 0.2.0 on the stable channel, but the update list is for version 0.2.1 on the stable channel, so it was refused."
    );

    // (b) The 0.2.0 trusted comment and its global signature pasted into the
    //     0.2.1 signature.
    let new_lines: Vec<&str> = new_sig.lines().collect();
    let old_lines: Vec<&str> = old_sig.lines().collect();
    let spliced = format!(
        "{}\n{}\n{}\n{}\n",
        new_lines[0], new_lines[1], old_lines[2], old_lines[3]
    );
    assert!(matches!(
        verify_manifest(&new_bytes, &spliced, &keys),
        Err(ManifestError::BadSignature)
    ));

    // (c) The whole 0.2.0 signature attached to the 0.2.1 manifest.
    assert!(matches!(
        verify_manifest(&new_bytes, &old_sig, &keys),
        Err(ManifestError::BadSignature)
    ));

    // (d) The trusted comment edited by hand to name another version.
    let edited = new_sig.replace("version=0.2.1", "version=0.2.2");
    assert_ne!(edited, new_sig);
    assert!(matches!(
        verify_manifest(&new_bytes, &edited, &keys),
        Err(ManifestError::BadSignature)
    ));

    // (e) A signature without our trusted comment (minisign's default one).
    let plain = key.sign_with_comment(&new_bytes, "timestamp:1763200000\tfile:manifest.json");
    assert!(matches!(
        verify_manifest(&new_bytes, &plain, &keys),
        Err(ManifestError::NotFromReleaseTool)
    ));
}

#[test]
fn pc1_trusted_comment_moved_to_another_channel_is_refused() {
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let m = manifest("0.2.1", "preview");
    let bytes = m.to_canonical_bytes().unwrap();
    let sig = key.sign_with_comment(&bytes, &trusted_comment_for("0.2.1", "stable"));
    assert!(matches!(
        verify_manifest(&bytes, &sig, &keys),
        Err(ManifestError::SignatureForOtherRelease { .. })
    ));
    let (bytes, sig) = key.sign(&m);
    let verified = verify_manifest(&bytes, &sig, &keys).unwrap();
    let err = verified.require_channel("stable").unwrap_err();
    assert_eq!(
        err.to_string(),
        "This computer follows the stable channel, but the update list is for the preview channel, so it was refused."
    );
}

#[test]
fn announced_version_must_match_the_manifest() {
    let key = Key::new();
    let (bytes, sig) = key.sign(&manifest("0.2.1", "stable"));
    let verified = verify_manifest(&bytes, &sig, &ring(&[("current", &key)])).unwrap();
    let err = verified.require_version("0.3.0").unwrap_err();
    assert_eq!(
        err.to_string(),
        "The other computer said this update is version 0.3.0, but the update list is for version 0.2.1, so it was refused."
    );
}

#[test]
fn verified_manifest_never_allows_a_downgrade_or_reinstall() {
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let (bytes, sig) = key.sign(&manifest("0.2.0", "stable"));
    let verified = verify_manifest(&bytes, &sig, &keys).unwrap();
    assert_eq!(
        verified.compare_with_running("0.2.1").unwrap().decision,
        UpdateDecision::Downgrade
    );
    assert_eq!(
        verified.compare_with_running("0.2.0").unwrap().decision,
        UpdateDecision::SameVersion
    );
    assert_eq!(
        verified
            .compare_with_running("0.2.0-rc.1")
            .unwrap()
            .decision,
        UpdateDecision::Update
    );
}

#[test]
fn old_style_signature_is_refused() {
    // minisign's legacy mode signs the raw bytes ("Ed") instead of their hash
    // ("ED"). It is refused even when the key is trusted.
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let (bytes, sig) = key.sign(&manifest("0.2.1", "stable"));
    let lines: Vec<&str> = sig.lines().collect();
    let mut raw = data_encoding::BASE64.decode(lines[1].as_bytes()).unwrap();
    assert_eq!(&raw[0..2], b"ED");
    raw[1] = b'd';
    let legacy = format!(
        "{}\n{}\n{}\n{}\n",
        lines[0],
        data_encoding::BASE64.encode(&raw),
        lines[2],
        lines[3]
    );
    assert!(matches!(
        verify_manifest(&bytes, &legacy, &keys),
        Err(ManifestError::OldSignatureFormat)
    ));
}

#[test]
fn oversized_or_unreadable_input_is_refused() {
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let (bytes, sig) = key.sign(&manifest("0.2.1", "stable"));
    let big = vec![b' '; link_update::MAX_MANIFEST_BYTES + 1];
    assert!(matches!(
        verify_manifest(&big, &sig, &keys),
        Err(ManifestError::TooLarge { .. })
    ));
    let long_sig = format!("{sig}{}", " ".repeat(link_update::MAX_SIGNATURE_BYTES));
    assert!(matches!(
        verify_manifest(&bytes, &long_sig, &keys),
        Err(ManifestError::SignatureUnreadable)
    ));
    for bad in [
        "",
        "untrusted comment: x",
        "a\nb\nc\nd",
        "untrusted comment: x\n!!!\n",
    ] {
        assert!(matches!(
            verify_manifest(&bytes, bad, &keys),
            Err(ManifestError::SignatureUnreadable)
        ));
    }
}

#[test]
fn signed_garbage_is_refused_after_the_signature() {
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    for body in [
        &b"not json"[..],
        b"{}",
        b"[]",
        br#"{"format":1}"#,
        br#"{"format":2,"product":"evani-link"}"#,
    ] {
        let sig = key.sign_with_comment(body, &trusted_comment_for("0.2.1", "stable"));
        let err = verify_manifest(body, &sig, &keys).unwrap_err();
        assert!(
            matches!(
                err,
                ManifestError::Unreadable { .. } | ManifestError::UnsupportedFormat { .. }
            ),
            "{err:?}"
        );
    }
}

#[test]
fn manifest_files_on_disk_are_verified() {
    let scratch = Scratch::new("files");
    let key = Key::new();
    let keys = ring(&[("current", &key)]);
    let (bytes, sig) = key.sign(&manifest("0.2.1", "stable"));
    let path = scratch.0.join(link_update::MANIFEST_FILE_NAME);
    std::fs::write(&path, &bytes).unwrap();
    std::fs::write(scratch.0.join(link_update::SIGNATURE_FILE_NAME), &sig).unwrap();
    assert_eq!(
        link_update::signature_path_for(&path),
        scratch.0.join("manifest.json.minisig")
    );
    let verified = verify_manifest_files(&path, None, &keys).unwrap();
    assert_eq!(verified.version(), "0.2.1");
    let missing = scratch.0.join("nothing.json");
    let err = verify_manifest_files(&missing, None, &keys).unwrap_err();
    assert!(
        err.to_string()
            .ends_with("could not be read: it is missing."),
        "{err}"
    );
}

#[test]
fn a_full_manifest_fits_in_one_control_message() {
    // UpdateRequest carries the manifest and its signature on the control stream,
    // whose frames are at most 64 KiB (link-proto MAX_FRAME).
    let key = Key::new();
    let mut artifacts = Vec::new();
    for (os, arch) in [
        ("windows", "x86_64"),
        ("windows", "aarch64"),
        ("macos", "universal"),
        ("macos", "x86_64"),
        ("macos", "aarch64"),
    ] {
        for kind in [ArtifactKind::Installer, ArtifactKind::AppArchive] {
            let name = format!("Evani.Link_10.20.30-rc.4_{os}_{arch}_{}.bin", kind.as_str());
            artifacts.push(artifact_for(&name, os, arch, kind, b"x"));
        }
    }
    let m = ReleaseManifest::new(
        "10.20.30-rc.4",
        "preview",
        "2026-11-15T12:00:00Z",
        artifacts,
    )
    .unwrap();
    let (bytes, sig) = key.sign(&m);
    assert!(
        bytes.len() + sig.len() < 8 * 1024,
        "{} bytes",
        bytes.len() + sig.len()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn random_signature_text_never_panics(text in "\\PC{0,400}") {
        let key = Key::new();
        let (bytes, _) = key.sign(&manifest("0.2.1", "stable"));
        prop_assert!(verify_manifest(&bytes, &text, &ring(&[("current", &key)])).is_err());
    }

    #[test]
    fn random_four_line_signatures_never_panic(
        a in "[ -~]{0,40}", b in "[A-Za-z0-9+/=]{0,120}", c in "[ -~]{0,60}", d in "[A-Za-z0-9+/=]{0,100}"
    ) {
        let key = Key::new();
        let (bytes, _) = key.sign(&manifest("0.2.1", "stable"));
        let text = format!("{a}\n{b}\ntrusted comment: {c}\n{d}\n");
        prop_assert!(verify_manifest(&bytes, &text, &ring(&[("current", &key)])).is_err());
    }
}
