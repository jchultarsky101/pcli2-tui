# Contributing to pcli2-tui

Thanks for your interest in improving `pcli2-tui`!

## Development

```bash
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings   # what CI runs
cargo run --example smoke                                  # live connection check
```

The `smoke` example is a read-only diagnostic: it loads the PCLI2 configuration,
resolves the active tenant, fetches the folder hierarchy and lists assets for a
few folders. Use it to verify your environment before working on the UI.

CI (`.github/workflows/rust.yml`) runs the same checks on Linux, macOS and
Windows, plus `cargo audit`.

## Working with PCLI2

`pcli2-tui` depends on the [PCLI2](https://github.com/jchultarsky101/pcli2)
library through a **path dependency** (`pcli2 = { path = "../pcli2" }`), because
PCLI2 is not yet published to crates.io. Keep a `pcli2` checkout as a sibling
directory when developing.

Before publishing this crate, switch the dependency to a git or crates.io
reference.

All Physna API access must go through the PCLI2 library — do not add a separate
HTTP client or shell out to the `pcli2` binary.

## Branches and releases

GitFlow: work happens on a branch off `develop` and is merged into `develop`
through a pull request. A release merges `develop` into `main`, tags `vX.Y.Z`,
and updates `CHANGELOG.md`.

## License

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.