#!/bin/sh
# Build release packages for arm64 and amd64 into dist/:
#   debugshare_<ver>_<arch>.deb          (Debian/Ubuntu/Raspberry Pi OS/Armbian)
#   debugshare-<ver>-linux-<arch>.tar.gz (any systemd Linux, with install.sh)
# The binaries are static (musl), so they don't depend on the distro's libc.
#
# Needs: rustup targets aarch64-unknown-linux-musl and x86_64-unknown-linux-musl,
# aarch64-linux-gnu-gcc (see .cargo/config.toml) and dpkg-deb.
set -e
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -n1)
DIST=dist
PKG=packaging
mkdir -p "$DIST"

build() {
    target=$1 debarch=$2
    echo "== $debarch ($target)"
    cargo build --release --target "$target"
    bin=target/$target/release/debugshare

    # --- .deb ---
    root=$(mktemp -d); chmod 755 "$root"
    install -Dm755 "$bin" "$root/usr/bin/debugshare"
    sed 's|^ExecStart=/usr/local/bin/debugshare|ExecStart=/usr/bin/debugshare|' debugshare.service \
        | install -Dm644 /dev/stdin "$root/lib/systemd/system/debugshare.service"
    install -Dm644 "$PKG/debugshare.default" "$root/etc/default/debugshare"
    install -Dm644 README.md "$root/usr/share/doc/debugshare/README.md"
    install -Dm644 CHANGELOG.md "$root/usr/share/doc/debugshare/CHANGELOG.md"
    install -Dm644 cloudflared-debugshare.service \
        "$root/usr/share/doc/debugshare/examples/cloudflared-debugshare.service"
    mkdir -p "$root/DEBIAN"
    for s in postinst prerm postrm; do install -m755 "$PKG/deb/$s" "$root/DEBIAN/$s"; done
    echo /etc/default/debugshare > "$root/DEBIAN/conffiles"
    size=$(du -sk "$root" | cut -f1)
    cat > "$root/DEBIAN/control" <<EOF
Package: debugshare
Version: $VERSION
Architecture: $debarch
Maintainer: DebugShare maintainers <noreply@localhost>
Installed-Size: $size
Depends: adduser, systemd
Section: web
Priority: optional
Homepage: https://github.com/RichardPar/DebugShare
Description: self-hosted file dump, messenger and browser serial terminal
 A small self-hosted web app: per-user file spaces with sharing, chunked
 uploads, a messenger with group chats and audio/video calls, and a
 shareable serial terminal in the browser. One static binary, no database.
 It serves plain HTTP and is meant to run behind an HTTPS proxy or tunnel.
EOF
    deb="$DIST/debugshare_${VERSION}_${debarch}.deb"
    dpkg-deb --root-owner-group -Zxz --build "$root" "$deb" >/dev/null
    rm -rf "$root"
    echo "   $deb"

    # --- .tar.gz ---
    name="debugshare-$VERSION-linux-$debarch"
    stage=$(mktemp -d)
    mkdir -m755 "$stage/$name"
    install -m755 "$bin" "$stage/$name/debugshare"
    install -m755 "$PKG/install.sh" "$PKG/uninstall.sh" "$stage/$name/"
    install -m644 debugshare.service cloudflared-debugshare.service README.md CHANGELOG.md "$stage/$name/"
    install -m644 "$PKG/debugshare.default" "$stage/$name/debugshare.default"
    tar -C "$stage" --owner=0 --group=0 -czf "$DIST/$name.tar.gz" "$name"
    rm -rf "$stage"
    echo "   $DIST/$name.tar.gz"
}

build aarch64-unknown-linux-musl arm64
build x86_64-unknown-linux-musl amd64

(cd "$DIST" && sha256sum debugshare_"${VERSION}"_*.deb debugshare-"${VERSION}"-linux-*.tar.gz > SHA256SUMS-"$VERSION")
echo "== done"
cat "$DIST/SHA256SUMS-$VERSION"
