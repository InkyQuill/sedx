Name:           sedx
Version:        1.2.0
Release:        1%{?dist}
Summary:        A safe, modern replacement for GNU sed with automatic backups and rollback

License:        MIT
URL:            https://github.com/InkyQuill/sedx
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz

# Build dependencies
BuildRequires:  coreutils
BuildRequires:  cargo >= 1.88
BuildRequires:  rust >= 1.88
BuildRequires:  gcc

# Runtime dependencies
Requires:       glibc

%description
SedX is a safe, modern replacement for GNU sed written in Rust. It provides
safe file editing with automatic backups, dry-run mode, and easy rollback.

Key features:
- Automatic backups before every modification
- Dry-run mode to preview changes
- One-command rollback of any operation
- Colored diff output with context
- PCRE (modern regex) by default
- ~90% GNU sed compatibility
- Streaming mode for large files (constant memory usage)

%prep
printf '%%s  %%s\n' 'abf53630c9d0a96e6b3da536b991b419f3f277a1b44b1ba17838497e4c0418e7' "%{SOURCE0}" | sha256sum --check --strict
%autosetup -n %{name}-%{version}

%build
cargo build --release --locked

%install
# Install binary
install -Dm755 target/release/sedx %{buildroot}%{_bindir}/sedx

# Install man page
install -Dm644 man/sedx.1 %{buildroot}%{_mandir}/man1/sedx.1

# Install shell completions
install -Dm644 completions/sedx.bash %{buildroot}%{_datadir}/bash-completion/completions/sedx
install -Dm644 completions/sedx.zsh %{buildroot}%{_datadir}/zsh/site-functions/_sedx
install -Dm644 completions/sedx.fish %{buildroot}%{_datadir}/fish/vendor_completions.d/sedx.fish

%check
cargo test --release --locked

%files
%license LICENSE
%doc README.md
%{_bindir}/sedx
%{_mandir}/man1/sedx.1*
%{_datadir}/bash-completion/completions/sedx
%{_datadir}/zsh/site-functions/_sedx
%{_datadir}/fish/vendor_completions.d/sedx.fish

%changelog
* Sat Dec 26 2026 InkyQuill <inkyquill@users.noreply.github.com> - 1.2.0-1
- Build from the verified SedX 1.2.0 source archive.
