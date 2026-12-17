//! `evani-link-release`: the owner's release tool (BUILD-PLAN M9a, D6).
//!
//! Exit codes: 0 done, 1 refused or failed, 2 the command line was not understood.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use link_release::{
    PubKeySource, ReleaseError, SignOptions, display_path, keygen, load_key_ring,
    parse_artifact_flag, passphrase_from_env, sign_release, verify_release,
};
use link_update::KeyRing;

const USAGE: &str = "\
evani-link-release: Evani.Link release keys and signed manifests.

Commands:
  keygen --out <folder>
      Makes a release key pair: <folder>/evani-link-release.key (secret,
      passphrase-protected) and <folder>/evani-link-release.pub. The folder must be
      outside every code folder, for example on a USB stick. Prints the public key.

  sign --artifacts <folder> --version <version> --channel <channel> --key <secret key file>
       [--artifact <file>=<os>/<arch>/<kind>]... [--released <time>] [--out <folder>] [--replace]
      Writes manifest.json, manifest.json.minisig and manifest.readable.json.
      Without --artifact, release files are found by name:
        *_x64-setup.exe      windows/x86_64/installer
        *_arm64-setup.exe    windows/aarch64/installer
        *_aarch64.app.tar.gz macos/aarch64/app-archive
        *_x64.app.tar.gz     macos/x86_64/app-archive
        *.app.tar.gz         macos/universal/app-archive
        *_aarch64.dmg        macos/aarch64/installer
        *_x64.dmg            macos/x86_64/installer
        *.dmg                macos/universal/installer
      --released takes a UTC time like 2026-11-15T12:00:00Z (default: now).

  verify --manifest <manifest.json> [--signature <file>] [--pubkey <file> | --pubkey built-in]...
         [--artifacts <folder> | --no-artifacts]
      Checks the signature and every release file's size, BLAKE3 and SHA-256.
      Default keys: the ones built into this build. Default files: beside the manifest.

  keys
      Lists the release keys built into this build.

The passphrase is typed when asked (it is not shown). Scripts and tests may set
EVANI_RELEASE_PASSPHRASE instead.
";

/// A command line that was not understood.
struct UsageError(String);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(Failure::Usage(UsageError(message))) => {
            eprintln!("{message}");
            eprintln!("Run \"evani-link-release help\" to see the commands.");
            ExitCode::from(2)
        }
        Err(Failure::Release(e)) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

enum Failure {
    Usage(UsageError),
    Release(ReleaseError),
}

impl From<UsageError> for Failure {
    fn from(e: UsageError) -> Self {
        Failure::Usage(e)
    }
}

impl From<ReleaseError> for Failure {
    fn from(e: ReleaseError) -> Self {
        Failure::Release(e)
    }
}

fn run(args: &[String]) -> Result<ExitCode, Failure> {
    let Some((command, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };
    let mut flags = Flags::parse(rest)?;
    let code = match command.as_str() {
        "keygen" => cmd_keygen(&mut flags)?,
        "sign" => cmd_sign(&mut flags)?,
        "verify" => cmd_verify(&mut flags)?,
        "keys" => {
            flags.finish()?;
            cmd_keys()?
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        other => {
            return Err(UsageError(format!(
                "\"{other}\" is not a command of evani-link-release."
            ))
            .into());
        }
    };
    Ok(code)
}

fn cmd_keygen(flags: &mut Flags) -> Result<ExitCode, Failure> {
    let out = flags.required_path("--out")?;
    flags.finish()?;
    let passphrase = passphrase(true)?;
    let made = keygen(&out, &passphrase)?;
    println!("Made a new release key (key ID {}).", made.key_id);
    println!(
        "  Secret key: {}\n              Keep it offline with a backup apart from it. Never copy it into a code folder.",
        display_path(&made.secret_key_path)
    );
    println!("  Public key: {}", display_path(&made.public_key_path));
    println!();
    print!("{}", made.public_key_text);
    println!();
    println!(
        "At the D6 key ceremony this public key goes into link/crates/link-update/keys/current.pub (or next.pub for the offline key)."
    );
    Ok(ExitCode::SUCCESS)
}

fn cmd_sign(flags: &mut Flags) -> Result<ExitCode, Failure> {
    let artifacts_dir = flags.required_path("--artifacts")?;
    let version = flags.required("--version")?;
    let channel = flags.required("--channel")?;
    let key_file = flags.required_path("--key")?;
    let mut artifacts = Vec::new();
    for text in flags.all("--artifact") {
        artifacts.push(parse_artifact_flag(&text)?);
    }
    let released = flags.optional("--released")?;
    let out_dir = flags.optional("--out")?.map(PathBuf::from);
    let replace = flags.switch("--replace");
    flags.finish()?;

    let options = SignOptions {
        artifacts_dir,
        artifacts,
        version,
        channel,
        released,
        key_file,
        out_dir,
        replace,
    };
    let passphrase = passphrase(false)?;
    let done = sign_release(&options, &passphrase)?;
    let m = done.verified.manifest();
    let which = match &done.built_in_key {
        Some(name) => format!("the built-in \"{name}\" key"),
        None => "a key that is not built into this build".to_string(),
    };
    println!(
        "Signed Evani.Link {} ({} channel, released {}) with key {} ({which}).",
        m.version, m.channel, m.released, done.key_id
    );
    for a in &m.artifacts {
        println!("  {:<28} {}  {} bytes", a.label(), a.name, a.size);
    }
    println!("Wrote:");
    for path in [
        &done.manifest_path,
        &done.signature_path,
        &done.readable_path,
    ] {
        println!("  {}", display_path(path));
    }
    if !done.skipped.is_empty() {
        println!(
            "Skipped (the name matches no release pattern): {}",
            done.skipped.join(", ")
        );
    }
    if done.built_in_key.is_none() {
        println!(
            "Note: installed copies of Evani.Link only accept manifests signed by their built-in keys, so they will refuse this one."
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_verify(flags: &mut Flags) -> Result<ExitCode, Failure> {
    let manifest = flags.required_path("--manifest")?;
    let signature = flags.optional("--signature")?.map(PathBuf::from);
    let sources: Vec<PubKeySource> = flags
        .all("--pubkey")
        .iter()
        .map(|s| PubKeySource::parse(s))
        .collect();
    let artifacts = flags.optional("--artifacts")?.map(PathBuf::from);
    let no_artifacts = flags.switch("--no-artifacts");
    flags.finish()?;
    if no_artifacts && artifacts.is_some() {
        return Err(
            UsageError("Give either --artifacts or --no-artifacts, not both.".into()).into(),
        );
    }
    let keys = load_key_ring(&sources)?;
    let artifacts_dir = if no_artifacts {
        None
    } else {
        Some(artifacts.unwrap_or_else(|| {
            manifest
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        }))
    };
    let outcome = verify_release(
        &manifest,
        signature.as_deref(),
        &keys,
        artifacts_dir.as_deref(),
    );
    let verified = match &outcome.manifest {
        Ok(v) => v,
        Err(e) => {
            println!("Signature: refused. {e}");
            return Ok(ExitCode::from(1));
        }
    };
    let m = verified.manifest();
    println!(
        "Signature: good, made with the \"{}\" key (key ID {}).",
        verified.signer(),
        verified.signer_key_id()
    );
    println!("Release: {}, released {}.", m.describe(), m.released);
    for (artifact, result) in &outcome.artifacts {
        match result {
            Ok(_) => println!(
                "  OK      {:<28} {} ({} bytes)",
                artifact.label(),
                artifact.name,
                artifact.size
            ),
            Err(e) => println!("  FAILED  {:<28} {e}", artifact.label()),
        }
    }
    if outcome.all_good() {
        if artifacts_dir.is_some() {
            println!("All checks passed.");
        } else {
            println!("The signature checks out. The release files were not checked.");
        }
        Ok(ExitCode::SUCCESS)
    } else {
        println!("Some checks failed.");
        Ok(ExitCode::from(1))
    }
}

fn cmd_keys() -> Result<ExitCode, Failure> {
    let ring = KeyRing::built_in().map_err(ReleaseError::from)?;
    println!("Release keys built into this build:");
    for key in ring.keys() {
        let note = if key.is_placeholder() {
            "placeholder: its secret half was never kept, so nothing can be signed for it"
        } else {
            "real key"
        };
        println!("  {:<8} key ID {}  {note}", key.name(), key.key_id());
    }
    if ring.all_placeholders() {
        println!(
            "Every built-in key is a placeholder until the D6 key ceremony, so this build accepts no update."
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The passphrase: from EVANI_RELEASE_PASSPHRASE, or typed at a hidden prompt.
fn passphrase(confirm: bool) -> Result<String, ReleaseError> {
    if let Some(p) = passphrase_from_env() {
        return Ok(p);
    }
    if !std::io::stdin().is_terminal() {
        return Err(ReleaseError::NoPassphrase);
    }
    let first = rpassword::prompt_password("Release key passphrase: ")
        .map_err(|_| ReleaseError::NoPassphrase)?;
    if first.is_empty() {
        return Err(ReleaseError::NoPassphrase);
    }
    if confirm {
        let second = rpassword::prompt_password("Type it again: ")
            .map_err(|_| ReleaseError::NoPassphrase)?;
        if first != second {
            return Err(ReleaseError::PassphrasesDiffer);
        }
    }
    Ok(first)
}

/// `--name value`, `--name=value` and `--switch` flags.
struct Flags {
    items: Vec<(String, Option<String>)>,
}

const SWITCHES: &[&str] = &["--replace", "--no-artifacts"];

impl Flags {
    fn parse(args: &[String]) -> Result<Self, UsageError> {
        let mut items = Vec::new();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if !arg.starts_with("--") {
                return Err(UsageError(format!("\"{arg}\" was not expected here.")));
            }
            if let Some((name, value)) = arg.split_once('=') {
                items.push((name.to_string(), Some(value.to_string())));
            } else if SWITCHES.contains(&arg.as_str()) {
                items.push((arg.clone(), None));
            } else {
                let value = iter
                    .next()
                    .ok_or_else(|| UsageError(format!("{arg} needs a value.")))?;
                items.push((arg.clone(), Some(value.clone())));
            }
        }
        Ok(Flags { items })
    }

    fn take(&mut self, name: &str) -> Vec<Option<String>> {
        let mut taken = Vec::new();
        self.items.retain(|(n, v)| {
            if n == name {
                taken.push(v.clone());
                false
            } else {
                true
            }
        });
        taken
    }

    fn optional(&mut self, name: &str) -> Result<Option<String>, UsageError> {
        let mut values = self.take(name);
        match values.len() {
            0 => Ok(None),
            1 => values
                .pop()
                .flatten()
                .map(Some)
                .ok_or_else(|| UsageError(format!("{name} needs a value."))),
            _ => Err(UsageError(format!("{name} was given more than once."))),
        }
    }

    fn required(&mut self, name: &str) -> Result<String, UsageError> {
        self.optional(name)?
            .ok_or_else(|| UsageError(format!("{name} is needed.")))
    }

    fn required_path(&mut self, name: &str) -> Result<PathBuf, UsageError> {
        self.required(name).map(PathBuf::from)
    }

    fn all(&mut self, name: &str) -> Vec<String> {
        self.take(name).into_iter().flatten().collect()
    }

    fn switch(&mut self, name: &str) -> bool {
        !self.take(name).is_empty()
    }

    fn finish(&self) -> Result<(), UsageError> {
        match self.items.first() {
            None => Ok(()),
            Some((name, _)) => Err(UsageError(format!(
                "{name} is not an option of this command."
            ))),
        }
    }
}
