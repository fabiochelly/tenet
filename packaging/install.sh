#!/bin/sh
# Installe tenet pour l'utilisateur courant, sans droits administrateur :
#   curl -fsSL https://github.com/fabiochelly/tenet/releases/latest/download/install.sh | sh
# ou, depuis une archive décompressée : ./install.sh
set -eu
repo="fabiochelly/tenet"
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
here="$(cd "$(dirname "$0")" && pwd)"

if [ ! -x "$here/tenet" ]; then
    # Lancé seul : on récupère la dernière version.
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    url="$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | grep -o '"browser_download_url": *"[^"]*x86_64-linux.tar.gz"' | cut -d'"' -f4)"
    [ -n "$url" ] || { echo "Aucune version trouvée sur github.com/$repo" >&2; exit 1; }
    curl -fsSL "$url" -o "$tmp/tenet.tar.gz"
    curl -fsSL "$url.sha256" -o "$tmp/tenet.tar.gz.sha256" && (cd "$tmp" && sed "s|  .*|  tenet.tar.gz|" tenet.tar.gz.sha256 | sha256sum -c - >/dev/null)
    tar xzf "$tmp/tenet.tar.gz" -C "$tmp"
    here="$(find "$tmp" -maxdepth 1 -type d -name 'tenet-*' | head -1)"
fi

mkdir -p "$bin" "$data/applications" "$data/icons/hicolor/scalable/apps"
install -m 755 "$here/tenet" "$bin/tenet"
install -m 755 "$here/tenet-mago" "$bin/tenet-mago"
install -m 644 "$here/tenet.desktop" "$data/applications/tenet.desktop"
install -m 644 "$here/tenet.svg" "$data/icons/hicolor/scalable/apps/tenet.svg"
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" 2>/dev/null || true
echo "tenet installé dans $bin/tenet"
case ":$PATH:" in *":$bin:"*) ;; *) echo "Ajoutez $bin à votre PATH." ;; esac
