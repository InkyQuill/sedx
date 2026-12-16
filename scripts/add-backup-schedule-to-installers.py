"""Add the backup schedule offer inside cargo-dist's successful install path."""

from pathlib import Path
import sys


SHELL = r'''
    # Offer scheduling only for interactive installs unless explicitly enabled.
    _sedx_schedule=${SEDX_BACKUP_SCHEDULE:-}
    if [ -z "$_sedx_schedule" ] && [ -t 2 ]; then
        printf 'Enable daily SedX backup cleanup? [y/N] ' >&2
        if { IFS= read -r _sedx_answer </dev/tty; } 2>/dev/null; then
            case "$_sedx_answer" in y|Y|yes|YES) _sedx_schedule=1 ;; esac
        fi
    fi
    if [ "$_sedx_schedule" = 1 ]; then
        set -- backup schedule enable
        if [ -n "${SEDX_BACKUP_DIR:-}" ]; then
            set -- "$@" --backup-dir "$SEDX_BACKUP_DIR"
        fi
        if ! "$_install_dir/sedx" "$@"; then
            say 'Daily cleanup could not be registered. Use sedx backup prune for manual cleanup.'
        fi
    fi
'''

POWERSHELL = r'''
  $sedxSchedule = $env:SEDX_BACKUP_SCHEDULE
  if (!$sedxSchedule -and [Environment]::UserInteractive -and ![Console]::IsInputRedirected) {
    try {
      if ((Read-Host "Enable daily SedX backup cleanup? [y/N]") -in @("y", "yes")) {
        $sedxSchedule = "1"
      }
    } catch {}
  }
  if ($sedxSchedule -eq "1") {
    $sedxArgs = @("backup", "schedule", "enable")
    if ($env:SEDX_BACKUP_DIR) {
      $sedxArgs += @("--backup-dir", $env:SEDX_BACKUP_DIR)
    }
    try {
      & (Join-Path $dest_dir "sedx.exe") @sedxArgs
      if ($LASTEXITCODE -ne 0) { throw "Scheduler exit code $LASTEXITCODE" }
    } catch {
      Write-Warning "Daily cleanup could not be registered. Use sedx backup prune for manual cleanup."
    }
    $global:LASTEXITCODE = 0
  }
'''


def insert_hook(path: Path, anchor: str, hook: str) -> None:
    content = path.read_text(encoding="utf-8")
    if content.count(anchor) != 1:
        raise SystemExit(f"{path}: expected exactly one cargo-dist install hook location")
    path.write_text(content.replace(anchor, hook + anchor), encoding="utf-8")


if __name__ == "__main__":
    directory = Path(sys.argv[1])
    insert_hook(directory / "sedx-installer.sh", "}\n\nprint_home_for_script()", SHELL)
    insert_hook(
        directory / "sedx-installer.ps1",
        "}\n\n# Attempt to do CI-specific rituals",
        POWERSHELL,
    )
