# Contributing to tman

Thanks for your interest in improving tman. Bug fixes, documentation improvements, and focused feature changes are welcome.

## Development setup

tman requires Rust 1.70 or newer and Cargo. It supports macOS and Linux.

```sh
git clone https://github.com/IamShreshth/Tman.git
cd Tman
cargo check --locked
cargo test --locked
cargo build --release --locked
```

To try the interactive HUD from the working tree, run `cargo run --release`.

## Making changes

- Keep changes focused and follow the existing code patterns.
- Add or update tests for behavior changes.
- Update user-facing documentation when commands or behavior change.
- Do not include credentials, tokens, or other private data.

## Pull requests

- Use a descriptive branch name and PR title.
- Explain the problem and the behavior changed.
- Link related issues and list the checks you ran.
- Keep each PR focused on a single change where practical.

The CI workflow runs `cargo check` and `cargo test` on Linux and macOS.
