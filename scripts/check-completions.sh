#!/usr/bin/env bash
# Run from any directory on Linux with Bubblewrap, Cargo, Bash, Zsh and Fish.
set -Eeuo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
scratch_root="$HOME/.cache/kandev-scratch"
mkdir -p "$scratch_root"
scratch=$(mktemp -d "$scratch_root/sedx-completions.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'printf "Completion check failed on line %s\n" "$LINENO" >&2' ERR

mkdir -p "$scratch/"{checkout,tmp,bin,stage,system}
export TMPDIR="$scratch/tmp"
git -C "$repo" ls-files -z | tar -C "$repo" -cf - --null -T - |
    tar -C "$scratch/checkout" -xf -
cd "$scratch/checkout"
git init -q
git add -f .
export CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_BUILD_DIR="$PWD/target"

bash -n completions/install.sh
mkdir -p target/debug
printf 'artifact\n' > target/debug/fixture
printf 'keep\n' > completions/local-notes
stat -c '%a %n' completions/* > "$scratch/source-modes"
for pass in 1 2; do
    make clean
    test ! -e target/debug/fixture
    git diff --exit-code
    stat -c '%a %n' completions/* | diff -u "$scratch/source-modes" -
    test "$(cat completions/local-notes)" = keep
done

system_dir="$scratch/system"
bash_system=bash-completion/completions
zsh_system=zsh/vendor-completions
mkdir -p "$system_dir/$bash_system" "$system_dir/$zsh_system"

# Bubblewrap exposes only this test's scratch tree as writable. Replace /usr/share
# inside the mount namespace, so the script exercises its original absolute paths.
sandbox() {
    local mount_mode=$1 test_home=$2
    shift 2
    bwrap --die-with-parent --ro-bind / / --dev /dev --bind "$scratch" "$scratch" \
        "$mount_mode" "$system_dir" /usr/share \
        --setenv HOME "$test_home" --setenv PATH "$scratch/bin:/usr/bin:/bin" "$@"
}

cat > "$scratch/bin/sudo" <<'SHIM'
#!/bin/bash
case "$1" in
    cp|chmod) exec "$@" ;;
    *) exit 99 ;;
esac
SHIM

# Always check the PowerShell handoff without depending on a PowerShell runtime.
cat > "$scratch/bin/pwsh" <<'SHIM'
#!/bin/bash
set -eu
test "$1" = -NoProfile
test "$2" = -Command
case "$3" in
    'Split-Path -Parent $PROFILE') printf '%s\n' "$HOME/PowerShell profile" ;;
    *'Add-Content -LiteralPath $PROFILE'*'SedxCompletion.ps1'*) ;;
    *) exit 99 ;;
esac
SHIM
chmod +x "$scratch/bin/"{sudo,pwsh}
command -v zsh
command -v fish

# Load the test profiles using the real shells and their standard data files.
check_registration() {
    bwrap --die-with-parent --ro-bind / / --dev /dev --bind "$scratch" "$scratch" \
        --setenv HOME "$user_home" --setenv ZDOTDIR "$user_home" \
        --setenv XDG_CONFIG_HOME "$user_home/.config" --setenv XDG_DATA_HOME "$user_home/.local/share" \
        --setenv XDG_CACHE_HOME "$user_home/.cache" --setenv PATH "$scratch/bin:/usr/bin:/bin" "$@"
}

# Fish needs an executable on PATH to discover completions by command name.
printf '#!/bin/sh\nexit 0\n' > "$scratch/bin/sedx"
chmod +x "$scratch/bin/sedx"
check_fish_registration() {
    check_registration fish -c 'complete -C "sedx --he"; and functions -q __fish_sedx_backup_ids' |
        grep -E '^--help([[:blank:]]|$)'
}

user_home="$scratch/user home"
mkdir -p "$user_home"
user_install() {
    sandbox --ro-bind "$user_home" bash completions/install.sh "$@"
}
bash_user=.local/share/bash-completion/completions/sedx
zsh_user=.zsh/completions/_sedx
fish_user=.config/fish/completions/sedx.fish
user_install
user_install zsh
user_install fish
cmp completions/sedx.fish "$user_home/$fish_user"
check_fish_registration
cp "$user_home/.bashrc" "$scratch/expected-bashrc"
cp "$user_home/.zshrc" "$scratch/expected-zshrc"
for rc in .bashrc .zshrc; do
    printf '# existing user setting\n' >> "$user_home/$rc"
    printf '# existing user setting\n' >> "$scratch/expected-${rc#.}"
done
for dest in "$bash_user" "$zsh_user" "$fish_user"; do
    printf 'stale\n' > "$user_home/$dest"
done
user_install bash
user_install all
cmp completions/sedx.bash "$user_home/$bash_user"
cmp completions/sedx.zsh "$user_home/$zsh_user"
cmp completions/sedx.fish "$user_home/$fish_user"
cmp completions/sedx.ps1 "$user_home/PowerShell profile/SedxCompletion.ps1"
cmp "$scratch/expected-bashrc" "$user_home/.bashrc"
cmp "$scratch/expected-zshrc" "$user_home/.zshrc"
test "$(grep -Fxc 'source "$HOME/.local/share/bash-completion/completions/sedx"' "$user_home/.bashrc")" = 1
test "$(grep -Fxc 'fpath=("$HOME/.zsh/completions" $fpath)' "$user_home/.zshrc")" = 1
test "$(grep -Fxc 'autoload -U compinit && compinit' "$user_home/.zshrc")" = 1
test ! -e "$user_home/.config/fish/config.fish"

check_registration bash --noprofile --norc -c '. "$HOME/.bashrc" && complete -p sedx'
check_registration zsh -f -c 'source "$ZDOTDIR/.zshrc" && test "${_comps[sedx]}" = _sedx'
check_fish_registration

for profile in active alternate guarded multiline inline inline_multiline \
    bash_split_before_fi bash_split_after_then bash_split_before_then bash_block bash_continued_guard \
    bash_test_guard bash_file_guard bash_exists_guard bash_source_options \
    quoted_home quoted_home_guard compound_and compound_sequence compound_or commented zsh_escaped_blank; do
    user_home="$scratch/$profile home"
    mkdir -p "$user_home"
    if [[ "$profile" == active ]]; then
        printf '%s\n' '  source "$HOME/.local/share/bash-completion/completions/sedx" # Existing completion' > "$user_home/.bashrc"
        printf '%s\n' 'fpath=(~/.zsh/completions $fpath)' 'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == alternate ]]; then
        printf '%s\n' '. ~/.local/share/bash-completion/completions/sedx' > "$user_home/.bashrc"
        printf '%s\n' 'fpath=("$HOME/other completions" "${HOME}/.zsh/completions/" $fpath)' \
            'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == guarded ]]; then
        printf '%s\n' '[[ -r "$HOME/.local/share/bash-completion/completions/sedx" ]] && source "$HOME/.local/share/bash-completion/completions/sedx"' > "$user_home/.bashrc"
        printf '%s\n' 'fpath=(' '  "$HOME/.zsh/completions"' '  $fpath' ')' \
            'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == multiline ]]; then
        printf '%s\n' '[ -r "${HOME}/.local/share/bash-completion/completions/sedx" ] && . "${HOME}/.local/share/bash-completion/completions/sedx" # Existing completion' > "$user_home/.bashrc"
        printf '%s\n' 'fpath+=(' '  # ~/.zsh/completions' '  "$HOME/other completions"' \
            '  "${HOME}/.zsh/completions/" # Existing completion' ')' \
            'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == inline ]]; then
        printf '%s\n' 'if [[ -r "$HOME/.local/share/bash-completion/completions/sedx" ]]; then source "$HOME/.local/share/bash-completion/completions/sedx"; fi' > "$user_home/.bashrc"
        printf '%s\n' 'typeset -U fpath; fpath=("$HOME/.zsh/completions" $fpath)' \
            'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == inline_multiline ]]; then
        printf '%s\n' 'if [ -r "${HOME}/.local/share/bash-completion/completions/sedx" ]; then . "${HOME}/.local/share/bash-completion/completions/sedx"; fi # Existing completion' > "$user_home/.bashrc"
        printf '%s\n' 'typeset -U fpath; fpath+=(' '  "${HOME}/.zsh/completions/"' ')' \
            'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == quoted_home || "$profile" == quoted_home_guard ]]; then
        if [[ "$profile" == quoted_home ]]; then
            printf '%s\n' 'source "$HOME"/.local/share/bash-completion/completions/sedx' > "$user_home/.bashrc"
            printf '%s\n' 'fpath=("$HOME"/.zsh/completions $fpath)' \
                'autoload -U compinit && compinit' > "$user_home/.zshrc"
        else
            printf '%s\n' 'if test -r "${HOME}"/.local/share/bash-completion/completions/sedx; then' \
                '  . "${HOME}"/.local/share/bash-completion/completions/sedx; fi # Existing completion' > "$user_home/.bashrc"
            printf '%s\n' 'typeset -U fpath; fpath+=(' '  /other\ path "${HOME}"/other "$HOME/other completions"' \
                '  "${HOME}"/.zsh/completions/ # Existing completion' ')' \
                'autoload -U compinit && compinit' > "$user_home/.zshrc"
        fi
    elif [[ "$profile" == bash_* ]]; then
        bash_path='$HOME/.local/share/bash-completion/completions/sedx'
        case "$profile" in
            bash_split_before_fi)
                printf '%s\n' "if [[ -r \"$bash_path\" ]]; then source \"$bash_path\"" 'fi'
                ;;
            bash_split_after_then)
                printf '%s\n' "if [ -r \"$bash_path\" ]; then" "  . \"$bash_path\"; fi"
                ;;
            bash_split_before_then)
                printf '%s\n' "if [[ -r \"$bash_path\" ]]" "then source \"$bash_path\"; fi"
                ;;
            bash_block)
                printf '%s\n' "if [ -r \"$bash_path\" ]; then" "  . \"$bash_path\" # Existing completion" 'fi'
                ;;
            bash_continued_guard)
                printf '%s\n' "[[ -r \"$bash_path\" ]] && \\" "  source \"$bash_path\""
                ;;
            bash_test_guard)
                printf '%s\n' "if test -r \"$bash_path\"; then source \"$bash_path\"; fi"
                ;;
            bash_file_guard)
                printf '%s\n' "if [ -f \"$bash_path\" ]; then . \"$bash_path\"; fi"
                ;;
            bash_exists_guard)
                printf '%s\n' "if [[ -e \"$bash_path\" ]]; then source \"$bash_path\"; fi"
                ;;
            bash_source_options)
                printf '%s\n' "source -- \"$bash_path\""
                ;;
        esac > "$user_home/.bashrc"
        printf '%s\n' 'fpath=(~/.zsh/completions $fpath)' 'autoload -U compinit && compinit' > "$user_home/.zshrc"
    elif [[ "$profile" == compound_* ]]; then
        case "$profile" in
            compound_and)
                printf '%s\n' 'source "$HOME/.local/share/bash-completion/completions/sedx" && export EDITOR=vi' > "$user_home/.bashrc"
                printf '%s\n' 'typeset -aU fpath; fpath=("$HOME/.zsh/completions" $fpath)'
                ;;
            compound_sequence)
                printf '%s\n' 'if [ -r "$HOME/.local/share/bash-completion/completions/sedx" ]; then . "$HOME/.local/share/bash-completion/completions/sedx"; export EDITOR=vi; fi' > "$user_home/.bashrc"
                printf '%s\n' 'typeset -U -a fpath; fpath+=(' '  "${HOME}"/.zsh/completions' ')'
                ;;
            compound_or)
                printf '%s\n' 'source -- "$HOME"/.local/share/bash-completion/completions/sedx||return 1' > "$user_home/.bashrc"
                printf '%s\n' 'typeset -Ua fpath;fpath=(~/.zsh/completions $fpath)'
                ;;
        esac > "$user_home/.zshrc"
        printf '%s\n' 'autoload -U compinit && compinit -D' >> "$user_home/.zshrc"
    elif [[ "$profile" == zsh_escaped_blank ]]; then
        printf '%s\n' 'source "$HOME/.local/share/bash-completion/completions/sedx"' > "$user_home/.bashrc"
        printf '%s\n' 'fpath=(/other\ "$HOME"/.zsh/completions $fpath)' \
            'autoload -U compinit && compinit -D' > "$user_home/.zshrc"
    else
        printf '%s\n' '# source "$HOME/.local/share/bash-completion/completions/sedx"' > "$user_home/.bashrc"
        printf '%s\n' '# if [[ -r "$HOME/.local/share/bash-completion/completions/sedx" ]]; then source "$HOME/.local/share/bash-completion/completions/sedx"; fi' >> "$user_home/.bashrc"
        printf '%s\n' '# then source "$HOME/.local/share/bash-completion/completions/sedx"' \
            '# . "$HOME/.local/share/bash-completion/completions/sedx"; fi' \
            '# source "$HOME/.local/share/bash-completion/completions/sedx" && export EDITOR=vi' \
            '# if test -r "$HOME"/.local/share/bash-completion/completions/sedx; then source "$HOME"/.local/share/bash-completion/completions/sedx; fi' >> "$user_home/.bashrc"
        printf '%s\n' '  # fpath=("$HOME/.zsh/completions" $fpath)' \
            '  # typeset -U fpath; fpath=("$HOME/.zsh/completions" $fpath)' \
            '  # typeset -aU fpath; fpath=("$HOME/.zsh/completions" $fpath)' \
            '  # fpath=("$HOME"/.zsh/completions $fpath)' \
            'fpath=("$HOME"/.zsh/completions-other $fpath)' \
            'fpath=("$HOME/other $HOME/.zsh/completions archive" $fpath)' \
            'fpath+=(' '  # "$HOME/.zsh/completions"' ')' > "$user_home/.zshrc"
    fi
    for rc in bashrc zshrc; do
        printf '# existing user setting\n' >> "$user_home/.$rc"
        cp "$user_home/.$rc" "$scratch/expected-$rc"
    done
    if [[ "$profile" == commented ]]; then
        printf '\n# SedX completion\n%s\n' \
            'source "$HOME/.local/share/bash-completion/completions/sedx"' >> "$scratch/expected-bashrc"
    fi
    if [[ "$profile" == commented || "$profile" == zsh_escaped_blank ]]; then
        printf '\n# SedX completion\n%s\n%s\n' \
            'fpath=("$HOME/.zsh/completions" $fpath)' 'autoload -U compinit && compinit' >> "$scratch/expected-zshrc"
    fi
    mkdir -p "$user_home/${bash_user%/*}" "$user_home/${zsh_user%/*}"
    for pass in 1 2; do
        printf 'stale\n' > "$user_home/$bash_user"
        printf 'stale\n' > "$user_home/$zsh_user"
        user_install bash
        user_install zsh
        cmp "$scratch/expected-bashrc" "$user_home/.bashrc"
        cmp "$scratch/expected-zshrc" "$user_home/.zshrc"
        cmp completions/sedx.bash "$user_home/$bash_user"
        cmp completions/sedx.zsh "$user_home/$zsh_user"
        check_registration bash --noprofile --norc -c '. "$HOME/.bashrc" && complete -p sedx'
        check_registration zsh -f -c 'source "$ZDOTDIR/.zshrc" && test "${_comps[sedx]}" = _sedx'
    done
done

status=0
user_install unknown > "$scratch/error" 2>&1 || status=$?
test "$status" -eq 1
grep -F 'Unknown shell: unknown' "$scratch/error"
mkdir "$scratch/empty-path"
ln -s "$(command -v dirname)" "$scratch/empty-path/dirname"
for shell in bash zsh fish powershell; do
    status=0
    sandbox --ro-bind "$user_home" /usr/bin/env PATH="$scratch/empty-path" \
        /bin/bash completions/install.sh "$shell" > "$scratch/error" 2>&1 || status=$?
    test "$status" -eq 1
    grep -Fi "$shell is not installed" "$scratch/error"
done

system_home="$scratch/system-home"
mkdir "$system_home"
for pass in 1 2; do
    sandbox --bind "$system_home" bash completions/install.sh bash
    sandbox --bind "$system_home" bash completions/install.sh zsh
    cmp completions/sedx.bash "$system_dir/$bash_system/sedx"
    cmp completions/sedx.zsh "$system_dir/$zsh_system/_sedx"
    test -x "$system_dir/$zsh_system/_sedx"
    test -z "$(ls -A "$system_home")"

    make completions-install DESTDIR="$scratch/stage" PREFIX=/usr
    cmp completions/sedx.bash "$scratch/stage/usr/share/$bash_system/sedx"
    cmp completions/sedx.zsh "$scratch/stage/usr/share/zsh/site-functions/_sedx"
    cmp completions/sedx.fish "$scratch/stage/usr/share/fish/vendor_completions.d/sedx.fish"
    if [[ "$pass" == 1 ]]; then
        printf 'stale\n' > "$system_dir/$bash_system/sedx"
        printf 'stale\n' > "$system_dir/$zsh_system/_sedx"
        printf 'stale\n' > "$scratch/stage/usr/share/$bash_system/sedx"
        printf 'stale\n' > "$scratch/stage/usr/share/zsh/site-functions/_sedx"
        printf 'stale\n' > "$scratch/stage/usr/share/fish/vendor_completions.d/sedx.fish"
    fi
done

git diff --exit-code
test "$(git ls-files completions | wc -l)" -eq 7
printf 'Completion checks passed (PowerShell CLI simulated).\n'
