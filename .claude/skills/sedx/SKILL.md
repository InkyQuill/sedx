---
name: sedx
description: Use when working in the SedX repository on CLI behavior, sed command processing, backups, user examples, or the distributed Claude skill.
---

# Verify changes to SedX

Run Cargo commands from the SedX repository root.

## CLI or processor change

Read the [development guide](../../../docs/CONTRIBUTING.md#change-a-cli-operation). Trace the command from parsing to stdin, in-memory file mode, or streaming as appropriate. For a behavioral change, test the entry point users invoke and check output and any changed files.

```bash
cargo test --locked --test command_coverage
cargo test --locked --test pipeline
cargo test --locked --test streaming
cargo test --locked --all-features
```

Choose the targeted test or tests for your change from the [test guide](../../../tests/README.md#integration-test-files). Cargo should finish each selected test command with zero failed tests.

## Edit, preview, or backup documentation

```bash
cargo build --locked
export PATH="$PWD/target/debug:$PATH"
scratch_dir=$(mktemp -d)
```

In a subshell, enter `"$scratch_dir"` and export `SEDX_HOME="$scratch_dir"`. Run the [README quick start](../../../README.md#quick-start) with the actual ID from `sedx backup list`. After preview, compare the input with its original bytes and check that the backup list is empty. After apply, verify the changed bytes. After restore, verify the original bytes and that the ID was consumed. In stdin mode, check both stdout and the unchanged source file.

## Distributed skill change

Install the [packaged skill](../../../contrib/claude-skill/prefer-sedx-over-sed/SKILL.md) into a scratch project from the repository root.

```bash
skill_project=$(mktemp -d)
./contrib/claude-skill/install.sh --project "$skill_project"
cmp contrib/claude-skill/prefer-sedx-over-sed/SKILL.md \
  "$skill_project/.claude/skills/prefer-sedx-over-sed/SKILL.md"
```

Run the installed skill's example with an empty backup store. Test the stdout example independently so a migrated command cannot silently change its input. Check the links and commands before handing off.
