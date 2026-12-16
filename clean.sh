#!/usr/bin/env bash
# Libère la place prise par la compilation (cargo clean) en gardant les binaires finaux :
# les exécutables et bibliothèques dynamiques à la racine de chaque profil (target/release/x,
# target/fast/x, target/<cible>/release/x…). Tout le reste (deps, build, incremental) part.
set -euo pipefail
cd "$(dirname "$0")"

target=$(cargo metadata --format-version 1 --no-deps 2>/dev/null | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
target=${target:-target}
if [ ! -d "$target" ]; then
    echo "Rien à nettoyer ($target absent)."
    exit 0
fi

before=$(du -sh "$target" | cut -f1)
keep=$(mktemp -d)
trap 'rm -rf "$keep"' EXIT

# Les binaires : fichiers à la racine d'un profil (profondeur 2, ou 3 avec une cible), hors
# fichiers de dépendances et d'état de cargo.
find "$target" -mindepth 2 -maxdepth 3 -type f \
    \( -perm -u+x -o -name '*.so' -o -name '*.dylib' -o -name '*.dll' -o -name '*.node' -o -name '*.exe' \) \
    ! -name '*.d' ! -name '*.rlib' ! -name '*.rmeta' ! -name '.cargo-lock' \
    ! -path '*/deps/*' ! -path '*/build/*' ! -path '*/.fingerprint/*' ! -path '*/incremental/*' ! -path '*/examples/*' \
    -print0 | while IFS= read -r -d '' f; do
        rel=${f#"$target"/}
        mkdir -p "$keep/$(dirname "$rel")"
        cp -p "$f" "$keep/$rel"
        echo "  gardé : $target/$rel"
    done

cargo clean --quiet
mkdir -p "$target"
cp -a "$keep/." "$target/"

echo "$target : $before → $(du -sh "$target" | cut -f1)"
