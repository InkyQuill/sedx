# Contributing to SedX

Search existing [issues](https://github.com/InkyQuill/sedx/issues) before opening a report. Include a small input, the exact command, expected and actual output, and your SedX version and platform. For a feature request, describe the use case and include an example.

## Build and test

Use Rust 1.88 or later for the project. From the repository root, run these commands to build the debug binary, check formatting, run the tests, and build the API documentation.

```bash
cargo build --locked
cargo fmt --check
cargo test --locked --all-features
cargo doc --locked --no-deps --all-features
```

See [the test guide](tests/README.md) to choose an integration target or run performance tools. Use `make check-ci` to run the local CI checks, including stable Clippy and the optional beta and Windows checks when their toolchains are installed. Keep that target aligned with [CI](.github/workflows/ci.yml) when editing the checks.

## Prepare a contribution

Start from `main` on a topic branch. Keep commits focused and update the documentation and tests for the behavior you change. See the [development guide](docs/CONTRIBUTING.md) for where to make CLI, documentation, and skill changes.

By contributing, you agree to license your contributions under the [MIT license](LICENSE). See the [code of conduct](CODE_OF_CONDUCT.md) for participation expectations.
