# SedX

SedX is a Rust implementation of GNU sed. A person who knows sed must be able
to predict what a script does. The compatibility target covers **every sed
command**, including GNU extensions, addresses, ranges, grouping, flags,
escapes, errors, output order, and interactions between commands.

Do not invent command syntax, reinterpret an existing command or address, or
silently accept a different meaning for a familiar sed script. Missing support
is a compatibility gap. Describe it honestly. Do not turn a bug into a feature
by documenting it or adding tests that preserve it.

## What SedX adds

The product goals include recoverable backups, modern regex syntax, Explain
(describe a script without applying it), dry-run previews, and full Unicode
support, including emoji and UTF-16. Check the current binary before claiming
any capability is available. Keep these features separate from sed command
semantics. A regex dialect changes the regex language, not how addresses,
commands or cycles work. Explain, preview and execution must agree about
which lines are affected and what the script does.

Keep the following [product goals](README.md#product-direction) outside the
script language. Do not invent commands or overload existing syntax to meet them.

- Stream large inputs efficiently. Measure memory and throughput on representative
  workloads. Verify that processor selection preserves script results.
- Account for disk space and retention when creating backups. Preserve recoverable
  data on failure and test restoration.
- Make diagnostics actionable. Identify the problematic part of the script,
  explain why it failed and show a valid correction where possible.
- Keep automation reliable. Check exit status, stdout, stderr, JSON, output
  ordering and file effects, including failures and multi-file runs.

## How to decide what is correct

1. Read the current card, author decisions, related cards, base diff and
   previous reports. Identify the exact script, input bytes, locale, regex
   dialect and output being compared. Use the actual GNU sed executable
   (`sed --version`), not an alias, SedX or a different sed implementation.
2. **Run GNU sed before asking Pavel to choose behavior.** Use the same input,
   script and locale. Compare GNU sed's default BRE with `sedx -B` and
   `sed -E` with `sedx -E`. For modern syntax use an equivalent portable
   pattern to isolate command behavior. Use safe temporary fixtures, a
   separate `SEDX_HOME` and bounded runs. Never execute untrusted shell
   commands or write to real user files to establish expected behavior.
3. Compare exit status, exact output bytes (including final newline), errors
   and side effects. Test stdin and fresh real files in both `--streaming`
   and `--no-streaming` where relevant. Passing a streaming flag to stdin
   does not exercise the streaming file processor. Compare equivalent
   channels per [the migration guide](docs/MIGRATION_GUIDE.md). For a plain
   edit compare GNU sed's transformed output with the resulting file. Check
   explicit prints, JSON, backup, preview and restore separately. For Unicode
   use a matching UTF-8 locale and compare decoded text for encoding tests.
   Verify byte order, BOM and round trips separately for UTF-16.
4. For sed behavior, GNU sed takes precedence over a conflicting task,
   historical branch, test, specification or agreement between processors.
   Show the conflict, correct the affected expectation and add a regression
   with the reference command and expected bytes. Compare the base and any
   cited prior implementation to distinguish regression from existing gaps.
   For SedX-only features use author decisions and the project contract.
   Ask only about a genuine unresolved product choice. If verification is
   unavailable, report the limitation instead of guessing.

### Example of a range

`seq 5 | LC_ALL=C sed '1~2,4!c\X'` prints lines 1 through 5 unchanged.
`seq 5` supplies the five numbers on separate lines. `LC_ALL=C` fixes the
locale. `1~2` matches odd lines as potential starts. The comma pairs that
start address with end address `4`. Lines 1–4 form a continuous range. Line
5 starts another range that ends immediately because 4 has already passed.
`!` selects lines outside those ranges. `c\X` replaces selected text with
`X`. Nothing is selected. With six input lines only line 6 becomes `X`.
Replacing `4` with `$` ends the first range at the last input line.

## Implementation, QC and Code Review

- Check [development guidance](docs/CONTRIBUTING.md) and
  [test coverage](tests/README.md). Cover the affected family of cases in
  one pass, including boundaries, negative cases and relevant combinations.
  Keep running independent checks after a failure. Record untested cases.
- Search Kandev for related work before review and again before filing
  follow-ups. Link existing cards. Group findings by cause, list all current
  blockers with evidence and retests, and separate independent later work.
  Do not block on another card's scope or reopen it under a new title.
  Recheck the full agreed set on return.

## Explaining commands to Pavel

Every question or report mentioning a sed script must explain it in the
language of the conversation for someone who knows only basic sed. Show a
small input, the exact command, what each address, separator, modifier,
flag, escape and argument means, and the expected and actual output. Explain
which lines change and why. Distinguish shell quoting and literal newlines
from sed syntax. For similar examples explain the shared parts once and
spell out each difference. Never ask Pavel to infer semantics from a raw
script, internal parser terminology or a choice between two processors.
