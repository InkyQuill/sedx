# SedX project guidance

Start at [CONTRIBUTING.md](CONTRIBUTING.md) for build and test commands and the [development guide](docs/CONTRIBUTING.md) for the CLI and documentation workflows.

- For changes to CLI behavior, tests, or usage examples, follow the [project SedX skill](.claude/skills/sedx/SKILL.md).
- For current input, output and backup behavior, use the [specification](docs/SPECIFICATION.md) and verify against the binary and tests. The [architecture guide](docs/ARCHITECTURE.md) covers the processors and backup manager.
- The [distributed user skill](contrib/claude-skill/prefer-sedx-over-sed/SKILL.md) is installed separately using the [installer](contrib/claude-skill/README.md).
- Keep project-specific updates in the development guide or project skill. The imported Rust and Bash skills are recorded in [skills-lock.json](skills-lock.json).
