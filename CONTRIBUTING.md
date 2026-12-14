# Contributing

Bug reports, feature requests, documentation improvements, and code changes are
welcome. For larger changes, open an issue first to agree on the scope. Do not
include private audio, credentials, or personal data in issues or pull requests.

## Development setup

Install the stable Rust toolchain with the `rustfmt` and `clippy` components.
Native builds need the platform's audio development libraries, a C++ compiler,
and libclang for the time-stretching dependency. On Ubuntu, install `g++`,
`libasound2-dev`, `libclang-dev`, and `pkg-config`. Browser builds also need the
`wasm32-unknown-unknown` target and a WebAssembly C++ toolchain; see the
[usage guide](docs/guide.md#webassembly).

## Checks

Run the same checks as GitHub Actions before opening a pull request:

```sh
cargo fmt --all -- --check
cargo clippy --all-features -- -D warnings
cargo check
cargo test --verbose
cargo clippy --no-default-features --features detect-beat-offset,detect-bpm,detect-musical-key,process-voice-cue -- -D warnings
cargo doc --no-deps --all-features
cargo package --locked --all-features
cargo install cargo-audit --locked
cargo audit
```

If `cargo-audit` is already installed, run `cargo audit` without reinstalling
it. Explain any platform-specific check you could not run in the pull request.

## Pull requests

- Keep each change focused and explain the user-visible reason for it.
- Add or update tests when changing behavior.
- Update the README or usage guide when changing supported behavior or setup.
- Include the checks you ran and their results in the pull request description.
