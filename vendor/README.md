`accesskit_macos` is version 0.26.3 from crates.io with `src/subclass.rs` taken from
0.27.3, unchanged. Without it, closing a window ends the app on a Mac with a Touch Bar:
https://github.com/AccessKit/accesskit/issues/835

GPUI 0.3 asks for 0.26, so the fixed release cannot be chosen. Delete this folder and
its `[patch.crates-io]` line in `Cargo.toml` once GPUI asks for 0.27.2 or later.

It is licensed as AccessKit is: MIT or Apache-2.0, at your option.
