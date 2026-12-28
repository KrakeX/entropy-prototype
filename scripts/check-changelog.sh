#!/usr/bin/env bash
# Falla si hay cambios de funcionalidad respecto de <base> y CHANGELOG.md no suma líneas.
# Uso: scripts/check-changelog.sh <base>    (por ejemplo, origin/master)
# Reglas: VERSIONING.md
set -euo pipefail

base="${1:?uso: $0 <commit o rama base>}"
cd "$(git rev-parse --show-toplevel)"
from="$(git merge-base "$base" HEAD)"
changed="$(git -c core.quotePath=false diff --name-only --no-renames "$from" HEAD)"

# Archivos exentos. Si cambia esta lista, actualizar VERSIONING.md y check-changelog.test.sh.
functional=()
while IFS= read -r file; do
  case "$file" in
    "" | *.md | docs/* | openspec/* | odd/* | .github/* | .atl/* | .vite-hooks/*) ;;
    .gitignore | */.gitignore | scripts/check-changelog.sh | scripts/check-changelog.test.sh) ;;
    *.test.js | */tests.rs | */tests/*) ;;
    *) functional+=("$file") ;;
  esac
done <<< "$changed"

if [ "${#functional[@]}" -eq 0 ]; then
  echo "Sin cambios de funcionalidad: no hace falta una entrada en CHANGELOG.md."
  exit 0
fi

added="$(git diff --numstat "$from" HEAD -- CHANGELOG.md | cut -f1)"
if [ "${added:-0}" -gt 0 ]; then
  echo "CHANGELOG.md actualizado."
  exit 0
fi

{
  echo "Falta la entrada en CHANGELOG.md. Archivos con cambios de funcionalidad:"
  printf '  %s\n' "${functional[@]}"
  echo "Si no cambia lo que hace el proyecto, usa la etiqueta 'sin-changelog' en el pull request."
} >&2
exit 1
