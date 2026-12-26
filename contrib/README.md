# Updating the package recipes

Use a published GitHub release. Update the version in the Homebrew formula,
Arch PKGBUILD, RPM spec and Snapcraft recipe together. Update the RPM
changelog and reset the package revision for a new upstream version.

Run the following in a disposable directory. Set `version` to the release
being packaged and compare the reported commit with the published tag.

```bash
version=1.2.0
archive="sedx-${version}.tar.gz"
curl --fail --location --output "$archive" \
    "https://github.com/InkyQuill/sedx/archive/refs/tags/v${version}.tar.gz"
sha256sum "$archive"
gzip -dc "$archive" | git get-tar-commit-id

tar -xzf "$archive"
cd "sedx-${version}"
for asset in Cargo.toml Cargo.lock LICENSE README.md man/sedx.1 completions/sedx.{bash,zsh,fish}; do
    test -s "$asset" || exit 1
done
```

Copy the reported SHA-256 into all four recipes. Check the Rust version in
`Cargo.toml` against each build environment and confirm it with an actual
build. SedX 1.2.0 uses let chains, which require Rust 1.88 even though the
manifest declares 1.87. Retain locked Cargo operations. In a separate
extraction, remove its `Cargo.lock` and confirm that
`cargo build --release --locked` fails without recreating it.

To check the four checksum declarations together, run this from the
repository root with the downloaded archive path:

```bash
digest=$(sha256sum /path/to/sedx-1.2.0.tar.gz) || exit 1
digest=${digest%% *}
for recipe in contrib/{homebrew/sedx.rb,arch/PKGBUILD,rpm/sedx.spec,snap/snapcraft.yaml}; do
    grep -F "$digest" "$recipe" || exit 1
done
```

On Arch, copy the updated PKGBUILD and the archive to a clean directory and
run `makepkg --verifysource`. Append a byte to that copy of the archive and
repeat the command to verify it fails. Restore the original archive, then
run `makepkg`. Inspect the staged package for the executable, man page,
completions, license and README, and run the unpacked executable with
`--version` and `--help`.

Check `ruby -c contrib/homebrew/sedx.rb` and run the formula's install and
test on a Homebrew host. With the archive in the RPM source directory, run
`rpmbuild -ba` as an unprivileged user so the permission tests can exercise
access failures. In a container, keep test fixtures on a filesystem that
enforces Unix permissions. Verify that `rpmbuild -bp` rejects a corrupted
copy of the archive. For Snap, copy the recipe to `snap/snapcraft.yaml`
inside a disposable project and run `snapcraft pack`. Inspect the unpacked
Snap, including the path named by `apps.sedx.completer`.
