#!/bin/bash
# Makes target/dist/*.deb and *.rpm of the program built before by
#   cargo build --profile dist -p uc-app
# Needs dpkg-dev, rpm and python3. A package runs on systems with the same or a
# newer glibc than the one here; .github/workflows/release.yml takes an old one.
set -euo pipefail
cd "$(dirname "$0")/../.."
name=ultimatecommander
id=win.miho.ultimatecommander
out="${CARGO_TARGET_DIR:-$PWD/target}/dist"
# In both formats 1.0~beta is older than 1.0.
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1 | tr - '~')
maintainer="Ultimate Commander <noreply@ultimatecommander.invalid>"
summary="Dual-pane file manager in the spirit of Total Commander"
about="Two panels, servers and archives as directories, background transfers, search, multi-rename and synchronisation."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT

root="$tmp/root"
doc="$root/usr/share/doc/$name"
install -Dm755 "$out/uc" "$root/usr/bin/uc"
install -Dm644 packaging/linux/$id.desktop -t "$root/usr/share/applications"
install -Dm644 packaging/linux/$id.svg -t "$root/usr/share/icons/hicolor/scalable/apps"
# Built on Windows by packaging/windows/plugin-host.ps1. Without them the program
# only says that it cannot use plugins.
hosts=("$out"/../plugin-host/*.exe)
if [ -e "${hosts[0]}" ]; then
    install -Dm644 "${hosts[@]}" -t "$root/usr/lib/$name"
fi
install -Dm644 "$out"/manual/* -t "$doc/manual"
install -Dm644 LICENSE LICENSE-GPL-3.0 -t "$doc"
python3 packaging/third-party.py "$(rustc -vV | sed -n 's/^host: //p')" >"$doc/THIRD-PARTY"

# Fedora, openSUSE. rpm finds out which libraries the program is linked with;
# the ones here it opens only when it runs. Without any font it does not start.
mkdir "$tmp/rpm"
cat >"$tmp/spec" <<SPEC
Name: $name
Version: $version
Release: 1
Summary: $summary
License: GPL-3.0-or-later
Requires: libwayland-client.so.0()(64bit) libwayland-egl.so.1()(64bit) libEGL.so.1()(64bit)
Requires: font(dejavusans) font(dejavusansmono) hicolor-icon-theme xdg-utils
Recommends: libvulkan.so.1()(64bit) polkit
Suggests: wine
%description
$about
%install
cp -r "$root/." "%{buildroot}"
%files
/usr/bin/uc
/usr/share/applications/$id.desktop
/usr/share/icons/hicolor/scalable/apps/$id.svg
/usr/share/doc/$name
$([ -d "$root/usr/lib/$name" ] && echo "/usr/lib/$name")
SPEC
rpmbuild -bb --quiet --define "_topdir $tmp/rpm" --define "_dbpath $tmp/rpm/db" --define "_rpmdir $out" \
  --define "_rpmfilename %{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm" \
  --define "_build_id_links none" --define "__os_install_post %{nil}" "$tmp/spec"

# Debian, Ubuntu.
cat >"$doc/copyright" <<TEXT
Ultimate Commander is free software under the GNU General Public License,
version 2 or later. With the libraries it contains, see THIRD-PARTY, this
program may be passed on under version 3 or later:
/usr/share/common-licenses/GPL-3
TEXT
mkdir -p "$root/DEBIAN" "$tmp/debian"
echo "Source: $name" >"$tmp/debian/control"
libraries=$(cd "$tmp" && dpkg-shlibdeps -O root/usr/bin/uc | sed -n 's/^shlibs:Depends=//p')
[ -n "$libraries" ]
arch=$(dpkg --print-architecture)
cat >"$root/DEBIAN/control" <<CONTROL
Package: $name
Version: $version
Architecture: $arch
Maintainer: $maintainer
Section: utils
Priority: optional
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $libraries, libwayland-client0, libwayland-egl1, libegl1, fonts-dejavu-core, hicolor-icon-theme, xdg-utils
Recommends: libvulkan1, mesa-vulkan-drivers, pkexec | policykit-1
Suggests: wine
Description: $summary
 $about
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/${name}_${version}_$arch.deb"
ls -lh "$out"/*.deb "$out"/*.rpm
