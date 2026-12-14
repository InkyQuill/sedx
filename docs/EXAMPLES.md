# SedX Examples

Use scratch inputs while trying these examples. For edits to existing files, see [preview, apply and restore](../README.md#quick-start).

## Preview a configuration edit

```bash
printf 'version=1.0\n' > config.txt
sedx --dry-run 's/^version=.*/version=2.0/' config.txt
sedx 's/^version=.*/version=2.0/' config.txt
sedx history
```

The preview shows the replacement. Apply writes `version=2.0` and prints its backup ID.

## Filter logs on stdout

```bash
printf 'INFO ready\nERROR unavailable\nDEBUG retry\n' > app.log
sedx -n '/ERROR/p' < app.log
sedx '/DEBUG/d' < app.log
```

The first filter prints one line. The second prints the INFO and ERROR lines. The log stays intact.

## Compose two transformations

```bash
printf '  host=old.example  \n' |
  sedx -e 's/^[[:space:]]+|[[:space:]]+$//g' -e 's/old\.example/new.example/'
```

The result is `host=new.example`.

## Replace a block of text

```bash
printf 'start\nold\nend\nold\n' |
  sedx '1,3s/old/new/'
```

Only the matching line in the first three lines changes.

## Compare streaming and in-memory results

From the repository root, build the binary and create a fixture in a scratch directory. These previews produce the same diff for the fixture.

```bash
cargo build --locked
scratch_dir=$(mktemp -d)
printf 'foo\nother\n' > "$scratch_dir/input.txt"
SEDX_HOME="$scratch_dir" ./target/debug/sedx --streaming --dry-run 's/foo/bar/' "$scratch_dir/input.txt"
SEDX_HOME="$scratch_dir" ./target/debug/sedx --no-streaming --dry-run 's/foo/bar/' "$scratch_dir/input.txt"
```

For larger workloads, see the [performance tools](../tests/README.md#shell-tools).
