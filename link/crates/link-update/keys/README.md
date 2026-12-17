# Built-in release public keys

These two files are compiled into every Evani.Link build (`link-update`, `include_str!`).
A release manifest is accepted only if one of them signed it (SPEC 3.4 and 7.2,
BUILD-PLAN M9a and D6).

| File | Key | Its secret half |
|---|---|---|
| `current.pub` | "current": signs every release | Kept by the owner, passphrase-protected, outside the repository, with a backup apart from it |
| `next.pub` | "next": replaces the current key if it is lost | Offline only (a USB stick kept apart, passphrase on paper); never used until the current key must be replaced |

## Now: placeholders

Both files are **placeholders** (their comment line says `PLACEHOLDER`). They were made on
15 November 2026 with the secret halves held only in memory and thrown away at once, so
nobody can sign anything for them. A build with these keys accepts no update at all, and
`evani-link-release keys` says so. That is on purpose until the D6 key ceremony.

## At the D6 key ceremony

1. On the owner's PC, outside the repository (for example on the USB stick):
   `evani-link-release keygen --out <folder for the current key>` and again for the next key,
   each with its own passphrase, typed at the prompt.
2. Replace the second line of `current.pub` and `next.pub` with the printed public keys, and
   the comment line with `untrusted comment: Evani.Link release key "current", key ID <ID>`
   (without the word PLACEHOLDER).
3. Change the test `built_in_keys_are_marked_placeholders_until_the_d6_ceremony` in
   `src/keys.rs` to expect real keys.
4. Make the backups, sign a test release and verify it on a clean computer
   (BUILD-PLAN M14 check 5).

Never put a secret key (`*.key`, a file whose first line says `secret key`) in this folder:
the test `pc3_no_minisign_secret_key_file_anywhere_in_the_link_tree` fails if one appears
anywhere under `link/`.
