#!/usr/bin/env bash
set -euo pipefail

version=${1:?version required}
binary=${2:-target/release/scope-gpui}
top=$(mktemp -d)
trap 'rm -rf "$top"' EXIT
mkdir -p "$top/SOURCES"
install -m755 "$binary" "$top/SOURCES/scope"
install -m644 assets/scope-icon.svg "$top/SOURCES/scope.svg"
install -m644 LICENSE "$top/SOURCES/LICENSE"
sed -e 's|^Exec=scope-gpui %f$|Exec=/usr/bin/scope %f|' \
    -e 's|application/vnd.debian.binary-package;application/x-deb;||' \
    -e 's|;apt;|;dnf;rpm;|' assets/scope.desktop > "$top/SOURCES/scope.desktop"
grep -Fx 'Exec=/usr/bin/scope %f' "$top/SOURCES/scope.desktop"
grep -Fx 'MimeType=application/vnd.appimage;application/x-iso9660-appimage;' "$top/SOURCES/scope.desktop"

rpmbuild -bb --define "_binary_payload w6.zstdio" --define "_topdir $top" --define "scope_version $version" .github/scripts/scope.spec
artifact="scope-$version.x86_64.rpm"
cp "$top/RPMS/x86_64/scope-$version-1.x86_64.rpm" "$artifact"
test "$(rpm -qp --qf '%{VERSION}.%{ARCH}' "$artifact")" = "$version.x86_64"
rpm -qpR "$artifact" | grep 'libc.so.6'
