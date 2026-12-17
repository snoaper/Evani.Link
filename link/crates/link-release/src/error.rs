//! Errors of the release tool. Every message is a sentence the owner can act on.

use link_update::{ArtifactError, KeyError, ManifestError, VersionError};

/// Something the release tool could not do.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error(
        "The release key must stay outside every code folder, but {folder} is inside the Rust project at {project}. Choose a folder outside the repository, for example on a USB stick."
    )]
    KeyInsideCodeFolder { folder: String, project: String },
    #[error("The folder {path} could not be understood. Give a full folder path without \"..\".")]
    UnclearFolder { path: String },
    #[error("The passphrase must be at least {min} characters long.")]
    PassphraseTooShort { min: usize },
    #[error("The two passphrases did not match.")]
    PassphrasesDiffer,
    #[error(
        "No passphrase was given. Type it when asked, or set EVANI_RELEASE_PASSPHRASE for a script."
    )]
    NoPassphrase,
    #[error(
        "A release key already exists at {path}. Evani.Link never writes over a release key; choose another folder."
    )]
    KeyExists { path: String },
    #[error("The passphrase is wrong for the release key at {path}.")]
    WrongPassphrase { path: String },
    #[error("The file at {path} is not a passphrase-protected minisign secret key.")]
    NotASecretKey { path: String },
    #[error("{path} already exists. Add --replace to write over it.")]
    OutputExists { path: String },
    #[error(
        "No release files were found in {dir}. Name them like Evani.Link_0.2.1_x64-setup.exe or Evani.Link_0.2.1_universal.dmg, or list each one with --artifact."
    )]
    NoArtifacts { dir: String },
    #[error(
        "Both {first} and {second} would be the {label}. Keep one of them, or list the files with --artifact."
    )]
    DuplicateArtifact {
        label: String,
        first: String,
        second: String,
    },
    #[error(
        "\"{text}\" is not a valid --artifact value. Write it as file-name=os/arch/kind, for example Evani.Link_0.2.1_x64-setup.exe=windows/x86_64/installer."
    )]
    BadArtifactFlag { text: String },
    #[error("The release file {name} was not found in {dir}.")]
    ArtifactMissing { name: String, dir: String },
    #[error("Signing failed: {detail}.")]
    Signing { detail: String },
    #[error("The new signature did not pass its own check, so nothing was written. {0}")]
    SelfCheck(ManifestError),
    #[error("Could not {action} {path}: {reason}.")]
    Io {
        action: &'static str,
        path: String,
        reason: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Artifact(#[from] ArtifactError),
    #[error(transparent)]
    Version(#[from] VersionError),
    #[error(transparent)]
    Key(#[from] KeyError),
}

impl ReleaseError {
    pub(crate) fn io(action: &'static str, path: &std::path::Path, source: std::io::Error) -> Self {
        let reason = match source.kind() {
            std::io::ErrorKind::NotFound => "it does not exist".to_string(),
            std::io::ErrorKind::PermissionDenied => "access was denied".to_string(),
            std::io::ErrorKind::AlreadyExists => "it already exists".to_string(),
            _ => format!("the system reported \"{source}\""),
        };
        ReleaseError::Io {
            action,
            path: crate::location::display_path(path),
            reason,
            source,
        }
    }
}
