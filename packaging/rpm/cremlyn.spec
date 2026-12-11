Name:           cremlyn
Version:        0.1.0
Release:        1%{?dist}
Summary:        CLI-first Linux System Observatory and Personal Dev Environment Manager

License:        MIT
URL:            https://github.com/CettaOstr1xs/Cremlyn
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz

Requires:       curl
Recommends:     bubblewrap
Recommends:     ImageMagick
BuildRequires:  cargo >= 1.85
BuildRequires:  rust >= 1.85
BuildRequires:  gcc

Recommends:     git
Recommends:     iproute
Recommends:     libnotify
Recommends:     xdg-utils

%description
Cremlyn pairs a live interactive terminal observatory dashboard (cremlyn)
with scriptable --json subcommands for Linux host telemetry, project and
localhost orchestration, database configuration, SFTP/Git sync, SQLite
history, and redacted AI diagnostics.

%prep
%autosetup -n Cremlyn-%{version}

%build
cargo build --release --locked --bin cremlyn

%install
install -Dm755 target/release/cremlyn %{buildroot}%{_bindir}/cremlyn

%check
cargo test --release --locked --workspace

%files
%license LICENSE
%doc README.md
%{_bindir}/cremlyn

%changelog
* Tue Dec 08 2026 Cetta Ostrixs <https://github.com/CettaOstr1xs/Cremlyn> - 0.1.0-1
- Initial RPM package for Fedora Workstation
