#!/bin/sh
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
case "$data" in /*) ;; *) echo 'XDG_DATA_HOME must be an absolute path.' >&2; exit 1 ;; esac
home=$data/reloc
bindir=${XDG_BIN_HOME:-"$HOME/.local/bin"}
case "$bindir" in /*) ;; *) echo 'XDG_BIN_HOME must be an absolute path.' >&2; exit 1 ;; esac
cli=$bindir/reloc
target=$home/bin/reloc
if [ "$cli" != "$target" ] && { [ -e "$cli" ] || [ -L "$cli" ]; }; then
    [ "$(readlink -- "$cli")" = "$target" ] || { echo "Command already exists, not overwriting: $cli" >&2; exit 1; }
fi
cargo install --locked --force --path "$here" --root "$home"
mkdir -p "$bindir"
if [ "$cli" != "$target" ] && [ ! -L "$cli" ]; then ln -s -- "$target" "$cli"; fi
install -Dm644 "$here/assets/icon.svg" "$data/icons/hicolor/scalable/apps/reloc.svg"
mkdir -p "$data/applications"
# Exec uses double-quoted tokens, percent field codes, and a second layer of desktop escapes.
exe=$(printf '%s' "$home/bin/reloc" | sed -e 's/[\\"$`]/\\&/g' -e 's/\\/\\\\/g' -e 's/%/%%/g')
printf '[Desktop Entry]\nType=Application\nName=Reloc\nComment=YouTube Music ASCII terminal player\nExec="%s"\nIcon=reloc\nTerminal=true\nCategories=AudioVideo;Audio;Player;\n' "$exe" > "$data/applications/reloc.desktop"
printf 'Installed: Application menu > Reloc\nTerminal:  reloc (%s)\n' "$cli"
case ":$PATH:" in *":$bindir:"*) ;; *) printf 'Add this directory to your shell PATH: %s\n' "$bindir";; esac
