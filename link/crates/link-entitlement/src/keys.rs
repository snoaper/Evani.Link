//! The public keys built into the app, by issuer (BUILD-PLAN M5 "Verification", D8).
//!
//! Every account proof and Premium claim names the key that signed it in its
//! `issuer` byte. Only the keys below are trusted; there is no way to add one at run
//! time, so a statement can only come from the Evani account service or, in a build
//! that allows it, from the preview source.

use ed25519_dalek::{SigningKey, VerifyingKey};

/// Who signed an account proof or a Premium claim: the `issuer` byte of
/// `link_proto::AccountProof` and `link_proto::PremiumClaim`.
///
/// New issuers (for example a second account-service key for key rotation) go last,
/// so the numbers of the existing ones never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Issuer {
    /// The Evani account service (SPEC 2.3, 2.7). Its public key is a placeholder
    /// until D8: see [`ACCOUNT_SERVICE_PUBLIC_KEY`].
    AccountService = 0,
    /// The preview source: the agent signs its own statements with a fixed key pair
    /// that is compiled into every build. Preview means Premium is not checked.
    Preview = 1,
}

impl Issuer {
    /// The issuer named by a statement's `issuer` byte, or `None` for a number this
    /// version does not know.
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Issuer::AccountService),
            1 => Some(Issuer::Preview),
            _ => None,
        }
    }

    /// The `issuer` byte written into a statement.
    pub fn byte(self) -> u8 {
        self as u8
    }

    /// A short name for logs and the local API.
    pub fn tag(self) -> &'static str {
        match self {
            Issuer::AccountService => "account_service",
            Issuer::Preview => "preview",
        }
    }
}

/// **PLACEHOLDER until D8.** The Evani account service's Ed25519 public key.
///
/// `None` because the account service cannot sign account proofs or Premium claims
/// yet (SPEC 13 item 4): nothing it signs exists, so every statement with issuer 0
/// is refused as coming from an unknown service. When the service can sign, put its
/// 32-byte public key here (see this crate's README, "Switching to the real account
/// service"). The matching secret key lives only on the account service.
pub const ACCOUNT_SERVICE_PUBLIC_KEY: Option<[u8; 32]> = None;

/// The secret half of the preview key pair.
///
/// **This is not a secret, on purpose.** Every build contains it, so anyone can make
/// a preview statement for any account. That is exactly what "Preview: Premium not
/// checked" means, and why only builds that allow preview trust these statements
/// (see [`preview_trusted`]). Even a trusted preview proof can never admit a device
/// that is not already paired (SPEC 2.4, [`crate::admission_allowed`]).
const PREVIEW_SECRET_KEY: [u8; 32] = [
    0x87, 0xd0, 0x10, 0x78, 0xc3, 0x2c, 0xaa, 0xa5, 0x18, 0xf0, 0xe4, 0xa0, 0x09, 0x5f, 0xbe, 0xb7,
    0xc8, 0xfd, 0x28, 0xf1, 0x22, 0x48, 0xa5, 0x5d, 0x62, 0xac, 0xe8, 0xdc, 0x60, 0x17, 0x01, 0x8d,
];

/// The public half of the preview key pair (a test checks it matches the secret
/// half).
pub const PREVIEW_PUBLIC_KEY: [u8; 32] = [
    0xe8, 0x01, 0x80, 0xa4, 0x1f, 0x5d, 0xa2, 0x4e, 0x85, 0xa8, 0xc9, 0x43, 0x17, 0x9e, 0xb3, 0xbd,
    0xf8, 0x0b, 0x9f, 0x05, 0x7e, 0xa6, 0x09, 0x37, 0xf5, 0xf6, 0xeb, 0xc2, 0x78, 0x73, 0xc5, 0x9f,
];

/// The preview signing key.
pub(crate) fn preview_signing_key() -> SigningKey {
    SigningKey::from_bytes(&PREVIEW_SECRET_KEY)
}

/// Whether this build trusts preview statements (D8): every debug build, and a
/// release build made with the cargo feature `preview`. A release build without the
/// feature refuses them, so Premium is really checked.
pub const fn preview_trusted() -> bool {
    cfg!(any(debug_assertions, feature = "preview"))
}

/// The account service's key, if this version has one (D8).
pub(crate) fn account_service_key() -> Option<VerifyingKey> {
    ACCOUNT_SERVICE_PUBLIC_KEY.and_then(|b| VerifyingKey::from_bytes(&b).ok())
}

/// The preview key, as a verifying key.
pub(crate) fn preview_key() -> VerifyingKey {
    preview_signing_key().verifying_key()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_public_key_matches_its_secret_half() {
        let derived = preview_signing_key().verifying_key().to_bytes();
        assert_eq!(
            derived, PREVIEW_PUBLIC_KEY,
            "PREVIEW_PUBLIC_KEY should be {derived:#04x?}"
        );
    }

    #[test]
    fn issuer_numbers_never_change() {
        assert_eq!(Issuer::AccountService.byte(), 0);
        assert_eq!(Issuer::Preview.byte(), 1);
        assert_eq!(Issuer::from_byte(0), Some(Issuer::AccountService));
        assert_eq!(Issuer::from_byte(1), Some(Issuer::Preview));
        for b in 2..=u8::MAX {
            assert_eq!(Issuer::from_byte(b), None);
        }
    }

    /// The placeholder stays clearly empty until D8 fills it in, and nothing in this
    /// version can produce an issuer-0 statement that verifies.
    #[test]
    fn account_service_key_is_a_placeholder_until_d8() {
        assert!(ACCOUNT_SERVICE_PUBLIC_KEY.is_none());
        assert!(account_service_key().is_none());
    }
}
