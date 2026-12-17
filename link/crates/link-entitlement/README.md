# link-entitlement

Evani.Link's Premium and account-proof interface (BUILD-PLAN M5; SPEC 2.3, 2.4, 2.7,
3.1, 4.1, 4.4, 5.8, 8, 10.8). It depends on `link-proto` only and does no I/O.

| Part | What it does |
|---|---|
| `format` | The signed bytes: `evani-link/account-proof/v1` or `evani-link/premium-claim/v1`, then the postcard bytes of every field except the signature. Ed25519. |
| `keys` | The public keys built into the app by issuer: 0 = the Evani account service (**placeholder until D8**), 1 = the fixed preview key. |
| `Verifier` | Real, offline checks: shape, trusted signer, signature, issued at most 5 minutes in the future, not expired, our account, and (proofs) the key that authenticated the connection. Each failure is a `Refusal` with a plain sentence. |
| `AccountService`, `PreviewAccountService` | Where statements come from. The preview source signs this computer in to the preview account and always has Premium. |
| `OwnPremium`, `fresher` | This computer's claim and lapse state; fresher claims handed over by peers on the link. |
| `lapse_plan`, `message_after_lapse` | The SPEC 2.7 lapse policy as pure functions (D10 default: a running job finishes). |
| `admission_allowed` | The hard rule: only a pinned key with a valid proof is admitted. The account service can never add a device. |
| `mode()` | "Preview: Premium not checked" or "Premium", for the status route. |

## Preview or Premium (D8)

| Build | Preview statements | `mode()` |
|---|---|---|
| Debug (`cargo build`, `cargo test`) | trusted | Preview: Premium not checked |
| Release with `--features link-entitlement/preview` (D8 chose "Evani.Link Preview") | trusted | Preview: Premium not checked |
| Release without the feature | refused (`ProofPreviewNotAccepted`, `ClaimPreviewNotAccepted`); `PreviewAccountService` answers `PreviewNotAllowed` | Premium |

The preview key pair is compiled in and is **not a secret**: anyone can make a preview
statement, which is exactly what "Premium not checked" means. It can never admit an
unpaired computer, because admission needs the pin first.

`link-agent` should forward the feature, so the release build picks it with one flag:

```toml
# link/crates/link-agent/Cargo.toml
[features]
preview = ["link-entitlement/preview"]
```

Tests: `cargo test -p link-entitlement` (debug: preview trusted),
`cargo test -p link-entitlement --release` (refused),
`cargo test -p link-entitlement --release --features preview` (trusted).

## Switching to the real account service (D8)

When the Evani account service can sign account proofs and Premium claims:

1. **Its public key.** Put its 32-byte Ed25519 public key into
   `ACCOUNT_SERVICE_PUBLIC_KEY` in `src/keys.rs` (today `None`, a placeholder). Its
   statements must use the byte formats in `src/format.rs`; the golden tests there
   (`account_proof_format_is_frozen`, `premium_claim_format_is_frozen`) are the
   reference vectors for the service's own implementation.
2. **The service.** Implement `AccountService` for the real client (sign-in,
   `renew_proof`, `renew_claim`), in `link-agent` or in a new module here.
3. **One constructor in `link-agent`.** Where the agent makes its service:

   ```rust
   // before (preview, D8 default until the service exists)
   let account: Arc<dyn AccountService> = Arc::new(PreviewAccountService::new(device_key));
   // after
   let account: Arc<dyn AccountService> = Arc::new(EvaniAccountService::new(/* ... */));
   ```

   Nothing else changes: the agent already verifies every statement with
   `Verifier::built_in()`, feeds renewals to `OwnPremium::renewed`, and runs the same
   lapse policy.
4. **Build without `preview`** for the published Premium version, so preview
   statements are refused and the status route says "Premium".

A preview build and a Premium build cannot link with each other (different accounts and
signers). That is intended: the Premium build is not reached by peer-to-peer update from
a preview build; it comes from the release source (M9b).

## What never happens here

- Nothing writes the paired list or the roster; this crate cannot even reach them. A
  removed device is only unpinned, by `link-trust`, when the account check says so.
- Claims pass between peers on the link only (`Hello`, the `PremiumClaim` message),
  never to the introductions server.
- No unwrap or panic on anything a peer sends: every bad statement is a `Refusal`.
