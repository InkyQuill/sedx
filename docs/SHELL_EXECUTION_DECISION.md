# GNU sed shell execution in SedX

**Decision: defer support on all release targets.** SedX rejects the
GNU sed `e` command, its literal-command form, and the substitution
execution flag. An explicit request to execute can only be considered
with verified system isolation. A platform or installation missing any
required control must reject execution. Explain and dry-run must never
launch a shell. Explain is a planned feature.

The former release notes at `ce1a66f` listed shell execution as deferred
and proposed support with a sandbox. GNU sed's similarly named
`--sandbox` option disables shell execution and auxiliary file I/O.
It cannot serve as the backend for isolated execution.

## GNU sed reference and current SedX behavior

These checks use GNU sed 4.10 under `LC_ALL=C` and its default basic
regular expressions. In the first three commands the outer `printf`
supplies one line to sed through the pipe. Its `\n` writes a newline.
Shell quotes pass the script as one argument. With no address, sed
tries the command on every input line.

```sh
printf 'printf X\n' | LC_ALL=C sed 'e'
printf 'X\n' | LC_ALL=C sed 'e printf Y'
printf 'X\n' | LC_ALL=C sed 's/X/printf Z/e'
```

- Bare `e` executes the current text buffer, called pattern space. The
  input line contains the shell command `printf X`. Its stdout becomes
  the new buffer. Default printing emits `X\n`, as expected.
- `e printf Y` runs the literal argument `printf Y`. It emits `Y`
  directly, then default printing emits the unchanged input buffer.
  Expected and observed stdout is `YX\n`.
- In `s/X/printf Z/e`, the slashes separate the pattern `X`, replacement
  `printf Z`, and execution flag `e`. A successful substitution turns the
  buffer into a shell command. Sed replaces the buffer with its output.
  Expected and observed stdout is `Z\n`. Input `W\n` has no match and
  prints `W\n` without any evaluation.

All three examples exited 0 with empty stderr. Inserting `--sandbox`
before the script makes GNU sed reject each at parse time with exit 1,
empty stdout and a diagnostic that execution and auxiliary file commands
are disabled. A build from the task baseline also exited 1 with empty
stdout for each form using `sedx -B` on stdin and fresh real files with
`--no-streaming`, `--streaming` or `--dry-run`. SedX reported an unknown
command or unknown substitution flag and left all input files intact.
Rejection precedes processor selection in these file probes.

Additional GNU sed probes below all produced the expected bytes and exit
0. Run each with the specified input on stdin. Each CLI `-e` supplies one
script fragment, with an implicit script newline between fragments.
It is separate from the shell-execution command. In the input and result
descriptions, `\n` denotes a newline byte.

- `LC_ALL=C sed -n -e '1,2{' -e 'e printf Y' -e '}'` on `X\nA\nB\n`
  emits `YY`. The comma forms the inclusive range from line 1 to 2,
  braces group the command, and `-n` suppresses default printing.
  Literal execution still writes directly on each selected line.
- `LC_ALL=C sed -n -e 'b done' -e 'e printf Y' -e ':done' -e 'p'` on
  `X\n` emits `X\n`. The branch jumps to the label `:done`, so it
  skips execution. The final `p` explicitly prints the buffer.
- `LC_ALL=C sed -e 'N' -e 'e'` on `printf X\nprintf Y\n` emits
  `XY\n`. Uppercase `N` joins the next input line with a literal
  newline. Bare execution passes both commands to the shell.
- `LC_ALL=C sed -n 's/X/printf Z/pe'` on `X\n` emits `printf Z\n`.
  Switching `pe` to `ep` emits `Z\n`. The `p` flag prints the
  substitution buffer before or after evaluation according to its position.
- `LC_ALL=C sed 'e'` on a line containing `printf 'X\n\n'` emits
  `X\n\n`. The shell's `printf` emits two newlines. Bare execution
  removes one trailing newline when storing stdout in the buffer, and
  default printing adds one.
- `LC_ALL=C sed 'e'` on a line containing
  `printf X; printf ERR >&2; exit 7` emits `X\n` on stdout and
  `ERR` on stderr. The semicolons are shell command separators,
  `>&2` sends the second print to stderr, and `exit 7` sets the
  shell's status. GNU sed itself still exits 0.

See the [GNU sed manual](https://www.gnu.org/software/sed/manual/sed.html).

## Isolation required before enabling execution

The script and input have independent trust boundaries. A literal command
comes from the script. Bare execution and the substitution flag can turn
input bytes and expanded captures into executable shell text. A trusted
script and an opt-in cannot make that generated text safe. An unrestricted
opt-in would preserve more shell behavior but would give the command the
user's access, including credentials and writable files. Restrictions
based on shell text, path checks or a temporary working directory alone
cannot enforce the required boundary.

A future backend must give each invocation a fresh private workspace,
a minimal read-only shell and runtime, a small explicit environment with
no ambient secrets, closed stdin, and bounded stdout and stderr. It must
deny access to host inputs, the working directory, backups, user files,
inherited file descriptors and other handles, devices, network and host
IPC. It must enforce the same policy for descendants, prevent privilege
gain, and cap elapsed time, CPU, memory, process count, temporary storage,
invocation count and output, both per invocation and across a SedX run.
The SedX parent performs normal file edits,
auxiliary I/O and backup operations. The proposed boundary limits access
by the shell and its descendants. Existing SedX script operations still
have their own file-access rules.

- **Linux** has candidate filesystem and process controls. Landlock
  coverage depends on the running kernel, and cgroup v2 can constrain
  and terminate process trees where the required controllers are
  delegated. The backend still needs a controlled runtime filesystem,
  network and IPC isolation, and startup checks for every required
  control. [Landlock](https://docs.kernel.org/userspace-api/landlock.html)
  · [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html)
- **Windows** has AppContainer for access isolation and Job Objects for
  process-tree limits. A backend would need to verify the effective
  permissions and containment of all child processes, and supply and test
  a shell with GNU-compatible semantics.
  [AppContainer](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)
  · [Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)
- **macOS** offers App Sandbox with entitlements and sandbox inheritance
  for embedded helpers. Packaging and signing a helper is only part of
  the work. A backend must also demonstrate the full limits and lifecycle
  guarantees for the installed CLI.
  [Apple App Sandbox](https://developer.apple.com/documentation/security/protecting-user-data-with-app-sandbox)

These are candidates for investigation. Residual risks include bugs in
the OS boundary or runtime, exposure of data explicitly passed to the
child through command text, and resource exhaustion within allowed
budgets across concurrent SedX invocations. Commands that need host
utilities, inherited environment, external files or network access will
lose that access. Revisit the decision when at least one supported
platform can enforce and independently test the complete policy on its
distributed build. Each additional platform needs its own validation and
ongoing regression coverage.

## Contract for a future implementation

- **Apply and stdin.** Require deliberate per-invocation CLI permission.
  Parse and preflight the whole script before any stage with file side
  effects. Reject all three forms early when permission or isolation is
  missing, including commands hidden behind branches. Evaluate exactly
  once per visit selected by GNU sed semantics. Use one result for
  output, diff and apply. A processor that cannot preserve ordering and
  counts must route the whole script to a compatible processor before
  evaluation.
- **Explain, dry-run and interactive.** Explain describes potential
  execution statically. Dry-run declines an exact preview for scripts
  containing any of the three forms and explains that evaluation would
  require execution. Interactive diff-and-confirm mode also declines
  such scripts, since its preview precedes user confirmation.
- **Output and errors.** Preserve GNU sed's stdout ordering and buffer
  rules for permitted commands. Keep shell stderr separate from output.
  A completed shell's nonzero exit is distinct from failure to establish
  or maintain isolation, launch or capture failure, timeout, quota
  violation, or cancellation. For the latter cases terminate and reap
  the full process tree, discard incomplete results, and report a
  nonzero SedX status and the failed stage. Treat an ordinary nonzero
  shell exit as GNU sed does. In file JSON mode preserve a single
  structured result with error details and file outcomes. Never mix
  raw child output into the JSON stream. A failed stdin stream may
  already have emitted earlier output. Report failure via status and
  stderr so callers can discard it.
- **Files, interruption and recovery.** Stage results and auxiliary
  writes across all inputs before publishing file changes. An execution
  failure in any input aborts preparation of the whole operation.
  After successful preparation use the normal backup and apply flow.
  If publication fails partway, report the paths already changed and
  the backup ID where available. Restore recovers backed-up positional
  files. It cannot retract emitted output or undo external effects.
  Interruption must clean up process trees and their private workspaces.

## Future acceptance checks

Use bounded, benign fixtures, a dedicated backup store and a fresh copy
of every file per run. Compare GNU sed BRE with SedX BRE and GNU sed ERE
with SedX ERE on the same bytes and locale. Test both a permitted backend
and a missing or disabled backend. Record exact stdout, stderr, status,
file bytes, auxiliary writes, backup/restore, child launch counts, and
remaining processes or scratch files after every run.

| Area | Cases and assertions |
| --- | --- |
| Entry points | Stdin and real files with each processor setting. Prove actual dispatch, including early fallback. Run all three forms and negative cases, including no address match, no substitution, and skipped commands. |
| Script semantics | Inclusive and negated addresses, groups, taken and untaken branches, repeated visits, multiline and unterminated inputs, quiet output, substitution print order, and shell stderr and exit status. Check GNU sed byte output and launch counts. |
| No execution | Missing opt-in, unsupported platform, disabled control, Explain, dry-run, and interactive on plain and JSON paths as applicable. Assert zero launches, zero side effects and actionable diagnostics. |
| Isolation | Use synthetic host files, environment values and handles, a local test endpoint, and benign child processes to verify access denial. Verify configured resource bounds and cleanup on timeout, output limit and interruption. |
| Apply and restore | Stage two or more files, inject a preparation failure in a later file, then separately inject a publication failure. Check untouched inputs on preparation failure, accurate partial outcomes on publication failure, single evaluation, valid JSON, and recovery from the recorded backup. |

This matrix applies to a future implementation. The current task verified
the reference behavior and the existing parser rejection on Linux.
