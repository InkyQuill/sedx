# SedX Development Guide

Start with the [contribution guide](../CONTRIBUTING.md#build-and-test) to build the binary and run the test suite. Run the commands below from the repository root.

## Change a CLI operation

1. Check the [specification](SPECIFICATION.md) and GNU sed behavior for the target case. State where SedX and GNU sed intentionally differ.
2. Follow the operation through [argument parsing](../src/cli.rs), [expression parsing](../src/parser/mod.rs), the [command model](../src/command.rs), and the [main file and stdin dispatch](../src/main.rs).
3. Check both the [in-memory processor](../src/file_processor/in_memory.rs) and [streaming processor](../src/file_processor/streaming.rs). If the command is in-memory only, confirm the dispatch falls back correctly. Preserve stdout, file effects and errors for existing callers.
4. Add an assertion to the appropriate [test target](../tests/README.md#integration-test-files). Compare actual results for both modes where supported. Check the bytes on disk when an operation edits or restores a file.
5. Update help text and the relevant guide, then run the checks in the [contribution guide](../CONTRIBUTING.md#build-and-test).

For module responsibilities see [Architecture](ARCHITECTURE.md). Follow the [warning and error format](warning-format-standard.md) for user-facing diagnostics.

## Change an example or skill

Build the binary with `cargo build --locked`. Run the published commands with `target/debug` on PATH and with scratch input files. Set `SEDX_HOME` to a new scratch directory for the whole scenario. Compare the input after preview and restore, and verify that stdin leaves the input alone. Use the actual ID from `sedx backup list` for restore.

- Keep [README](../README.md) as the entry point, with user workflows in the [user guide](USER_GUIDE.md), sed conversions in the [migration guide](MIGRATION_GUIDE.md), and CLI details in the [specification](SPECIFICATION.md).
- Update the [distributed skill source](../contrib/claude-skill/prefer-sedx-over-sed/SKILL.md) and verify a local install using [the installer instructions](../contrib/claude-skill/README.md#from-a-checked-out-repo).
- Maintain repeatable verification steps in the [project skill](../.claude/skills/sedx/SKILL.md). The Rust and Bash skills under `.agents/skills/` are imported references. The entries in `.claude/skills/` link to those directories.

## Maintain release documentation

Use Conventional Commits. On pushes to `main`, [Release Please](../.github/workflows/release-please.yml) opens or updates the release PR with the Cargo version, lockfile, release manifest and changelog. When that PR is merged, Release Please creates the `vX.Y.Z` tag and GitHub Release. Its outputs start the [artifact workflow](../.github/workflows/release.yml) in the same run, using the tagged commit. Cargo-dist builds archives and installers for the release, then the workflow uploads them to the existing GitHub Release and publishes stable versions to crates.io.

The Release Please action uses the existing `RELEASE_PLZ_TOKEN` secret. Its token needs repository contents and pull requests write access so release PRs can trigger CI. The artifact workflow uses the GitHub Actions token to attach assets and `CARGO_REGISTRY_TOKEN` to publish to crates.io.

If an artifact job fails after the GitHub Release has been created, rerun the failed jobs in that workflow run to reuse the release tag and commit.

### Update CI and release dependencies

- Review the grouped monthly Dependabot PR for GitHub Actions before merging. Resolve each proposed version to its full commit SHA in the upstream repository. Inspect the changes to the action and what it installs or executes, verify runner compatibility and keep the version comment beside the SHA. CI uses the hosted runners' Rustup and keeps the existing Rust channels and minimum-version check. The audit job installs an exact, locked cargo-audit release and reads the committed lockfile with repository read access.
- When updating cargo-dist, review the upstream release and verify the archives and their SHA-256 files for all five runner platforms. Verify upstream attestations where available. Update the version in `Cargo.toml` and `scripts/install-cargo-dist.py` together, and record the independently checked archive hashes in the installer. The archive and its expected hash are supplied separately at runtime. The installer extracts the single executable and checks its version after verifying the hash.
- `.github/workflows/release.yml` is maintained by hand. Keep `allow-dirty = ["ci"]` in the cargo-dist configuration. Generate candidate workflow changes only in a disposable copy and review the diff before porting them. Keep the verified installer in plan, local and global jobs, preserve the artifact and publish gates, and use only runner and target data from the generated matrix. If adding a platform or system dependency, update the reviewed install path explicitly. GitHub Actions caching is disabled, including action-managed caches. Artifact uploads transfer manifests and release files between jobs in the same run.

Run `actionlint` and `PYTHONDONTWRITEBYTECODE=1 python3 scripts/check-release-workflows.py` locally. The script uses Python 3.11+ and PyYAML. Check a PR plan with `cargo dist plan --output-format=json` and a tagged plan with `cargo dist plan --tag vX.Y.Z --output-format=json`, using the cargo-dist version from `Cargo.toml`. Verify five runner/target pairs (including native Linux ARM64) and both installers. A synthetic prerelease can be checked with `--tag vX.Y.Z-rc.1 --force-tag`, without creating a tag. Run `cargo publish --dry-run --locked` from a clean checkout without a registry token.
