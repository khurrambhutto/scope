%global debug_package %{nil}
Name: scope
Version: %{scope_version}
Release: 1
Summary: Scope for Linux app manager
License: MIT
URL: https://github.com/khurrambhutto/scope
ExclusiveArch: x86_64
Requires: dnf5, rpm, polkit, curl, squashfs-tools, glib2, vulkan-loader
Requires: fontconfig, freetype, libwayland-client, libX11

%description
Scope for Linux lists installed apps and previews updates and removals.

%install
install -Dm755 %{_sourcedir}/scope %{buildroot}%{_bindir}/scope
install -Dm644 %{_sourcedir}/scope.desktop %{buildroot}%{_datadir}/applications/scope.desktop
install -Dm644 %{_sourcedir}/scope.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/scope.svg
install -Dm644 %{_sourcedir}/LICENSE %{buildroot}%{_datadir}/licenses/scope/LICENSE
install -Dm644 /dev/null %{buildroot}%{_datadir}/scope/rpm-install

%files
%{_bindir}/scope
%{_datadir}/applications/scope.desktop
%{_datadir}/icons/hicolor/scalable/apps/scope.svg
%{_datadir}/scope
%license %{_datadir}/licenses/scope/LICENSE
