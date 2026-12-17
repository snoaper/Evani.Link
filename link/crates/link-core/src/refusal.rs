//! Every refusal the agent or a session gives, as one typed code with one plain
//! sentence (BUILD-PLAN M3/M4, plan 1.1 robustness 9). `link/docs/API.md` has a
//! row for each code; the UI shows the sentence and never invents its own.

use serde::{Deserialize, Serialize};

/// Why a link (or a computer) was turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The other computer isn't on this computer's list of paired computers.
    NotPaired,
    /// The list of paired computers can't be read, so every computer is refused.
    TrustListUnreadable,
    /// The other side uses this computer's own identity.
    SameIdentity,
    /// The handshake did not finish within 30 s.
    HandshakeTimeout,
    /// The two computers run different Evani.Link versions.
    VersionMismatch,
    /// Evani Premium is needed and not active.
    NotEntitled,
    /// No direct path could be made and "Direct only" is on.
    NoDirectPath,
    /// The introductions server turned this computer away.
    IntroductionsRefused,
    /// The account proof did not check out.
    AccountProofFailed,
    /// The other computer broke the rules of the link.
    ProtocolViolation,
    /// The other computer runs the older connection test (protocol 1).
    ProtocolMismatch,
    /// The chosen network adapter isn't connected.
    AdapterMissing,
    /// A transfer ran out of disk space on the receiver.
    TransferNoSpace,
    /// A file changed while it was being sent.
    TransferSourceChanged,
    /// The receiver is already taking the most transfers it allows.
    TransferBusy,
    /// A transfer has more items than allowed.
    TransferTooManyItems,
    /// A path in a transfer is too long.
    TransferPathTooLong,
    /// A file name the receiver can't hold.
    TransferInvalidName,
    /// "Same network only" (0.6.1): the other computer is not on this network (the
    /// path went through a relay, over the internet, or to another subnet), or the
    /// other computer refused this one for that reason.
    NotOnThisNetwork,
}

impl RefusalCode {
    /// Every code, for the docs check and the API table.
    pub const ALL: [RefusalCode; 19] = [
        RefusalCode::NotPaired,
        RefusalCode::TrustListUnreadable,
        RefusalCode::SameIdentity,
        RefusalCode::HandshakeTimeout,
        RefusalCode::VersionMismatch,
        RefusalCode::NotEntitled,
        RefusalCode::NoDirectPath,
        RefusalCode::IntroductionsRefused,
        RefusalCode::AccountProofFailed,
        RefusalCode::ProtocolViolation,
        RefusalCode::ProtocolMismatch,
        RefusalCode::AdapterMissing,
        RefusalCode::TransferNoSpace,
        RefusalCode::TransferSourceChanged,
        RefusalCode::TransferBusy,
        RefusalCode::TransferTooManyItems,
        RefusalCode::TransferPathTooLong,
        RefusalCode::TransferInvalidName,
        RefusalCode::NotOnThisNetwork,
    ];

    /// The code as written in the API.
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalCode::NotPaired => "not_paired",
            RefusalCode::TrustListUnreadable => "trust_list_unreadable",
            RefusalCode::SameIdentity => "same_identity",
            RefusalCode::HandshakeTimeout => "handshake_timeout",
            RefusalCode::VersionMismatch => "version_mismatch",
            RefusalCode::NotEntitled => "not_entitled",
            RefusalCode::NoDirectPath => "no_direct_path",
            RefusalCode::IntroductionsRefused => "introductions_refused",
            RefusalCode::AccountProofFailed => "account_proof_failed",
            RefusalCode::ProtocolViolation => "protocol_violation",
            RefusalCode::ProtocolMismatch => "protocol_mismatch",
            RefusalCode::AdapterMissing => "adapter_missing",
            RefusalCode::TransferNoSpace => "transfer_no_space",
            RefusalCode::TransferSourceChanged => "transfer_source_changed",
            RefusalCode::TransferBusy => "transfer_busy",
            RefusalCode::TransferTooManyItems => "transfer_too_many_items",
            RefusalCode::TransferPathTooLong => "transfer_path_too_long",
            RefusalCode::TransferInvalidName => "transfer_invalid_name",
            RefusalCode::NotOnThisNetwork => "not_on_this_network",
        }
    }

    pub fn parse(s: &str) -> Option<RefusalCode> {
        RefusalCode::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// The plain sentence (no code words, under 200 characters).
    pub fn sentence(self) -> &'static str {
        match self {
            RefusalCode::NotPaired => {
                "That computer isn't paired with this one, so it was turned away. Pair the two \
                 again with Add a computer."
            }
            RefusalCode::TrustListUnreadable => {
                "Evani.Link can't read its list of paired computers, so it won't link to any of \
                 them until the list is fixed or reset."
            }
            RefusalCode::SameIdentity => {
                "Another Evani.Link on this computer, or the test program, is using the same \
                 identity. Close it first."
            }
            RefusalCode::HandshakeTimeout => {
                "The other computer answered but didn't finish connecting within 30 seconds. \
                 Evani.Link tries again by itself."
            }
            RefusalCode::VersionMismatch => {
                "The two computers run different versions of Evani.Link. Update the older one."
            }
            RefusalCode::NotEntitled => "This needs Evani Premium, which isn't active right now.",
            RefusalCode::NoDirectPath => {
                "The two computers can't reach each other directly, and Direct only is on, so \
                 nothing was sent."
            }
            RefusalCode::IntroductionsRefused => {
                "The introductions server turned this computer away, so it can only find your \
                 other computers on the same network."
            }
            RefusalCode::AccountProofFailed => {
                "The other computer couldn't prove it belongs to your account, so it was turned \
                 away."
            }
            RefusalCode::ProtocolViolation => {
                "The other computer sent something it shouldn't have, so the connection was \
                 closed."
            }
            RefusalCode::ProtocolMismatch => {
                "The other computer runs the old connection test. Install this version of \
                 Evani.Link on it."
            }
            RefusalCode::AdapterMissing => {
                "The network adapter chosen in Settings isn't connected. Connect it, or choose \
                 Any."
            }
            RefusalCode::TransferNoSpace => {
                "The other computer ran out of room for the files. Free some space there and \
                 send again."
            }
            RefusalCode::TransferSourceChanged => {
                "The file changed while it was being sent. Send it again."
            }
            RefusalCode::TransferBusy => {
                "The other computer is already receiving the most transfers it takes. Try again \
                 in a minute."
            }
            RefusalCode::TransferTooManyItems => {
                "That's more than 100,000 files and folders in one go. Send them in smaller \
                 groups."
            }
            RefusalCode::TransferPathTooLong => {
                "A file or folder name in it is too long for the other computer. Shorten it and \
                 send again."
            }
            RefusalCode::TransferInvalidName => {
                "A file name in it can't be used on the other computer. Rename it and send again."
            }
            RefusalCode::NotOnThisNetwork => {
                "Same network only: the other PC is not on this network. Put both PCs on the \
                 same network, or choose Over the internet in Settings."
            }
        }
    }
}

impl std::fmt::Display for RefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_code_has_one_plain_sentence() {
        let mut codes = HashSet::new();
        let mut sentences = HashSet::new();
        for c in RefusalCode::ALL {
            assert!(codes.insert(c.as_str()), "duplicate code {c}");
            let s = c.sentence();
            assert!(sentences.insert(s), "duplicate sentence for {c}");
            assert!(!s.is_empty() && s.len() < 200, "{c}: {} chars", s.len());
            assert!(!s.contains('_'), "{c}: code words in {s:?}");
            assert!(s.ends_with('.'), "{c}");
            assert_eq!(RefusalCode::parse(c.as_str()), Some(c));
            let json = serde_json::to_string(&c).unwrap();
            assert_eq!(json, format!("\"{}\"", c.as_str()));
        }
    }

    /// BUILD-PLAN M4 check 8 (the docs half): every code in the enum has a row in
    /// `link/docs/API.md` with exactly its sentence, and the table has no others.
    #[test]
    fn m4_check8_every_code_has_its_row_in_api_md() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/API.md");
        let doc = std::fs::read_to_string(&path).expect("API.md");
        let table = doc
            .split("### Refusal reasons")
            .nth(1)
            .expect("API.md has a Refusal reasons section");
        // The table ends where the next top-level section starts (section 9 from 0.6.0).
        let table = table.split("\n## ").next().unwrap_or(table);
        let mut rows = std::collections::BTreeMap::new();
        for line in table.lines() {
            let Some(rest) = line.strip_prefix("| `") else {
                continue;
            };
            let (code, tail) = rest.split_once("` | ").expect("row shape");
            let sentence = tail.trim_end_matches('|').trim();
            rows.insert(code.to_string(), sentence.to_string());
        }
        for c in RefusalCode::ALL {
            assert_eq!(
                rows.get(c.as_str()).map(String::as_str),
                Some(c.sentence()),
                "API.md row for {c}"
            );
        }
        assert_eq!(rows.len(), RefusalCode::ALL.len(), "extra rows: {rows:?}");
    }
}
