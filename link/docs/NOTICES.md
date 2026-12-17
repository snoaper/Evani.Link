# License notices

The [MIT license](../../LICENSE) covers Evani Link. Retain the notices for dependencies and adapted components, including all three license files under vendor/iroh. See [credits](../CREDITS.md).

From the repository root with Node.js, Rust and cargo-about 0.9.3 available, run the following after any change to Cargo.lock or the shipped dependency set.

```sh
node link/scripts/make-notices.mjs
node link/scripts/make-notices.mjs --target aarch64-apple-darwin
node link/scripts/make-licences.mjs
```

The first command produces the Windows overview and individual program notices. The second writes the Apple silicon set under link/notices/aarch64-apple-darwin. The third embeds license texts and a copy of the Windows reference notices in the tray app. Mac packages ship their platform-specific notices in Contents/Resources/Notices. Use --check on either make-notices command to compare against the checked-in output.
