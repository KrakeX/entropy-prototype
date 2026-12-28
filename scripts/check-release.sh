#!/usr/bin/env bash
# Comprueba que el proyecto está listo para publicar <tag> y escribe sus notas en stdout.
# Uso: scripts/check-release.sh <tag>    (por ejemplo, v1.0.0 o v1.0.0-beta.1)
# Reglas: VERSIONING.md
set -euo pipefail

tag="${1:?uso: $0 <tag>}"
cd "$(git rev-parse --show-toplevel)"

number='(0|[1-9][0-9]*)'
if [[ ! "$tag" =~ ^v$number\.$number\.$number(-(alpha|beta|rc)\.$number)?$ ]]; then
  echo "Tag inválido: '$tag'. Formato: vX.Y.Z, o vX.Y.Z-beta.N (también alpha y rc)." >&2
  exit 1
fi
version="${tag#v}"
failed=0

fail() {
  echo "$1" >&2
  failed=1
}

expect_version() {
  [ "$2" = "$version" ] || fail "$1 declara '$2' y el tag pide '$version'."
}

expect_version package.json "$(jq -r .version package.json | tr -d '\r')"
expect_version src-tauri/tauri.conf.json "$(jq -r .version src-tauri/tauri.conf.json | tr -d '\r')"
expect_version src-tauri/Cargo.toml "$(awk -F'"' '
  /^\[/ { inside = ($0 ~ /^\[package\]/) }
  inside && /^version *=/ { print $2; exit }' src-tauri/Cargo.toml)"
expect_version src-tauri/Cargo.lock "$(awk -F'"' '
  /^name = / { inside = ($2 == "entropy-client") }
  inside && /^version = / { print $2; exit }' src-tauri/Cargo.lock)"

# notes <versión>: el contenido de su sección, sin líneas vacías al principio ni al final
notes() {
  awk -v heading="## [$1]" '
    /^## / || /^---$/ { inside = (index($0, heading) == 1); next }
    inside && (NF || started) { started = 1; lines[++n] = $0; if (NF) last = n }
    END { for (i = 1; i <= last; i++) print lines[i] }' CHANGELOG.md
}

section="$tag"
body="$(notes "$section")"
if [ -z "$body" ] && [ "$tag" != "${tag%%-*}" ]; then
  # Una versión previa puede usar las notas de la versión que prepara.
  section="${tag%%-*}"
  body="$(notes "$section")"
fi

if [ -z "$body" ]; then
  fail "CHANGELOG.md no tiene notas para $tag."
elif [ "$tag" = "${tag%%-*}" ] &&
  ! grep -qE "^## \[${tag//./\\.}\] - [0-9]{4}-[0-9]{2}-[0-9]{2}$" CHANGELOG.md; then
  fail "La sección $tag de CHANGELOG.md necesita su fecha: '## [$tag] - AAAA-MM-DD'."
fi

[ "$failed" -eq 0 ] || exit 1
printf '%s\n' "$body"
