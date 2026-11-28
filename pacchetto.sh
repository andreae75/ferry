#!/usr/bin/env bash
# Costruisce il pacchetto .deb di Ferry in dist/ (non installa niente).
# Va eseguito sulla versione di Debian/Ubuntu per cui si vuole il pacchetto.
set -euo pipefail
umask 022
cd "$(dirname "$(readlink -f "$0")")"

PACCHETTO=ferry
ID=org.ferry.Ferry
VERSIONE=$(sed -n '0,/^version = "\(.*\)"/s//\1/p' Cargo.toml | head -1)
ARCH=$(dpkg --print-architecture)

# Nel programma non devono finire i percorsi di chi lo compila (nome utente
# compreso). Cartella di compilazione a parte, per non rifare quella normale.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$PWD=$PACCHETTO --remap-path-prefix=$HOME=~"
export CARGO_TARGET_DIR="$PWD/target/pacchetto"
cargo build --release --locked

lavoro=$(mktemp -d)
trap 'rm -rf "$lavoro"' EXIT
radice="$lavoro/$PACCHETTO"

install -Dm755 "$CARGO_TARGET_DIR/release/$PACCHETTO" "$radice/usr/bin/$PACCHETTO"
strip "$radice/usr/bin/$PACCHETTO"
install -Dm644 "data/$ID.desktop" "$radice/usr/share/applications/$ID.desktop"
install -Dm644 "data/$ID.svg" "$radice/usr/share/icons/hicolor/scalable/apps/$ID.svg"
install -Dm644 "data/$ID.metainfo.xml" "$radice/usr/share/metainfo/$ID.metainfo.xml"
install -Dm644 LICENSE "$radice/usr/share/doc/$PACCHETTO/copyright"
for po in po/*.po; do
    lingua=$(basename "$po" .po)
    mkdir -p "$radice/usr/share/locale/$lingua/LC_MESSAGES"
    msgfmt -o "$radice/usr/share/locale/$lingua/LC_MESSAGES/$PACCHETTO.mo" "$po"
done

# Le librerie da cui dipende le calcola Debian guardando il programma.
mkdir -p "$lavoro/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$PACCHETTO" "$PACCHETTO" > "$lavoro/debian/control"
dipendenze=$(cd "$lavoro" && dpkg-shlibdeps -O "$PACCHETTO/usr/bin/$PACCHETTO" | sed -n 's/^shlibs:Depends=//p')

mkdir -p "$radice/DEBIAN"
cat > "$radice/DEBIAN/control" <<EOF
Package: $PACCHETTO
Version: $VERSIONE
Architecture: $ARCH
Maintainer: andreae75 <10085653+andreae75@users.noreply.github.com>
Installed-Size: $(du -sk "$radice/usr" | cut -f1)
Depends: $dipendenze
Section: utils
Priority: optional
Homepage: https://github.com/andreae75/$PACCHETTO
Description: Copy and move files with a queue
 A progress window with speed graph, pause and resume, and a queue you can reorder.
EOF

mkdir -p dist
file="dist/${PACCHETTO}_${VERSIONE}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$radice" "$file" >/dev/null
echo "Pacchetto pronto: $file"
