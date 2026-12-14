# `prefer-sedx-over-sed` — a Claude skill for the `sedx` tool

A small [Claude Code skill](https://code.claude.com/docs/en/skills)
that tells the model to prefer the `sedx` CLI over GNU/BSD `sed` for
file-editing work whenever `sedx` is installed.

## What this contains

| Path | What it is |
|---|---|
| `prefer-sedx-over-sed/SKILL.md` | The skill itself (Markdown + YAML frontmatter). |
| `install.sh` | POSIX shell installer. Copies the skill into a chosen Claude skills folder. |

## Installing

### One-liner (no checkout required)

```bash
# User-level install (~/.claude/skills/prefer-sedx-over-sed)
curl -fsSL https://raw.githubusercontent.com/InkyQuill/sedx/main/contrib/claude-skill/install.sh | sh

# Project-level install into the current directory (./.claude/skills/...)
curl -fsSL https://raw.githubusercontent.com/InkyQuill/sedx/main/contrib/claude-skill/install.sh | sh -s -- --project

# wget works too
wget -qO- https://raw.githubusercontent.com/InkyQuill/sedx/main/contrib/claude-skill/install.sh | sh
```

Set `SEDX_SKILL_REF` to a tag or commit that contains the skill:

```bash
curl -fsSL https://raw.githubusercontent.com/InkyQuill/sedx/main/contrib/claude-skill/install.sh \
  | SEDX_SKILL_REF=v1.2.0 sh
```

### From a checked-out repo

Run these commands from the repository root.

```bash
./contrib/claude-skill/install.sh              # user-level (default)
./contrib/claude-skill/install.sh --project    # project-level, CWD
./contrib/claude-skill/install.sh --project ~/code/some-app
./contrib/claude-skill/install.sh --force      # overwrite existing install
./contrib/claude-skill/install.sh --uninstall  # remove (default: user-level)
./contrib/claude-skill/install.sh --uninstall --project
```

Run `./contrib/claude-skill/install.sh --help` for the full flag list.

The installer only needs `/bin/sh`, `cp`, `mkdir`, `rm`, and (for the
one-liner path) `curl` or `wget`. It works on Linux, macOS, and WSL.
Windows users without WSL can copy the `prefer-sedx-over-sed/` directory
manually into `%USERPROFILE%\.claude\skills\`.

## What the skill does

The skill checks that `sedx` is available and chooses a mode based on the
requested output. It demonstrates preview, in-place apply with backup, restore
by ID, and stdout via stdin for commands that must leave the input intact.
See the [skill source](prefer-sedx-over-sed/SKILL.md) for the complete example and
compatibility notes.

## Requirements

The skill only activates when `sedx` is on `PATH`. Install with:

```bash
cargo install sedx
# or grab a pre-built binary from the Releases page:
# https://github.com/InkyQuill/sedx/releases
```
