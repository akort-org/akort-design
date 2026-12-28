%global cargo_install_lib 0

Name:           akort-design
Version:        1.1.0
Release:        1%{?dist}
Summary:        Pure-Rust headless UI design engine, .fig codec, linter, and MCP server

License:        MIT AND OFL-1.1 AND ISC
URL:            https://github.com/akort-org/akort-design
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz
# Offline crates tarball for rpmbuild/Copr: cargo vendor vendor && tar -cJf akort-design-%%{version}-vendor.tar.xz vendor
Source1:        %{name}-%{version}-vendor.tar.xz

ExclusiveArch:  %{rust_arches}

BuildRequires:  cargo >= 1.100.1
BuildRequires:  cargo-rpm-macros >= 26
BuildRequires:  rust >= 1.100.1
BuildRequires:  twitter-twemoji-fonts

Recommends:     vulkan-loader

%description
Standalone pure-Rust headless UI design engine, .akdesign DSL compiler,
lossless binary .fig importer/exporter, deterministic GPU/CPU rasterizer,
linter, Git VCS toolkit, and read-only Figma-compatible MCP server.

%prep
%autosetup -p1 -a1
%cargo_prep -v vendor

%build
%cargo_build -- --locked
%cargo_vendor_manifest

%install
%cargo_install -- --locked

%check
# Full suite is GPU-bound and slow; run CPU-only --lib tests with bundled fonts.
export OPENPENCIL_FONT_DIRS="$PWD/assets/fonts:/usr/share/fonts/twemoji"
%cargo_test -n -- --locked --lib
test "$("%{buildroot}%{_bindir}/%{name}" --version)" = "%{name} %{version}"

%files
%license LICENSE
%license THIRD_PARTY_NOTICES.md
%license assets/fonts/OFL-Inter.txt
%license assets/fonts/OFL-JetBrainsMono.txt
%license assets/icons/Lucide-LICENSE.txt
%license cargo-vendor.txt
%doc README.md
%{_bindir}/%{name}

%changelog
* Mon Dec 28 2026 Akort <https://github.com/akort-org> - 1.0.0-1
- Initial package for akort-design 1.0.0 (replace packager identity before submitting)
