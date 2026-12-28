#!/usr/bin/env bash
# Prueba check-release.sh en un repositorio temporal.
# Uso: scripts/check-release.test.sh
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/check-release.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
failures=0

# project <versión>: crea un proyecto cuyos cuatro archivos declaran esa versión
project() {
  rm -rf "$work/repo"
  git init -q "$work/repo"
  cd "$work/repo"
  mkdir src-tauri
  echo "{\"version\": \"$1\"}" > package.json
  echo "{\"version\": \"$1\"}" > src-tauri/tauri.conf.json
  printf '[package]\nname = "entropy-client"\nversion = "%s"\n\n[dependencies.otro]\nversion = "9.9.9"\n' "$1" > src-tauri/Cargo.toml
  printf '[[package]]\nname = "otro"\nversion = "9.9.9"\n\n[[package]]\nname = "entropy-client"\nversion = "%s"\n' "$1" > src-tauri/Cargo.lock
  printf '# Changelog\n\n## [Sin publicar]\n\n- pendiente\n\n## [v1.0.0] - 2026-01-02\n\n- nota estable\n\n## [v0.9.0] - En desarrollo\n\n- nota vieja\n\n---\n\npie\n' > CHANGELOG.md
}

# matches <texto>: stderr lo contiene, o está vacío si no se espera nada
matches() {
  if [ -z "$1" ]; then [ ! -s "$work/err" ]; else grep -qF -- "$1" "$work/err"; fi
}

# check <nombre> <código> <stdout exacto> <texto en stderr> <tag>
check() {
  local name="$1" want="$2" out="$3" err="$4" tag="$5" got=0
  bash "$script" "$tag" > "$work/out" 2> "$work/err" || got=$?
  if [ "$got" -eq "$want" ] && [ "$(cat "$work/out")" = "$out" ] && matches "$err"; then
    echo "ok     $name"
  else
    echo "FALLA  $name (código $got, se esperaba $want)"
    cat "$work/out" "$work/err"
    failures=$((failures + 1))
  fi
}

project 1.0.0
check "versión estable" 0 "- nota estable" "" v1.0.0
for tag in 1.0.0 v1.0 v01.0.0 v1.0.0-beta v1.0.0-beta.01 v1.0.0-x.1 "v1.0.0 "; do
  check "tag inválido: '$tag'" 1 "" "Tag inválido" "$tag"
done

project 1.0.0-beta.2
check "la beta usa las notas de su versión" 0 "- nota estable" "" v1.0.0-beta.2
printf '\n## [v1.0.0-beta.2] - 2026-01-01\n\n- nota beta\n' >> CHANGELOG.md
check "la beta prefiere su propia sección" 0 "- nota beta" "" v1.0.0-beta.2

for file in package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock; do
  project 1.0.0
  sed 's/1\.0\.0/1.0.1/' "$file" > "$work/edit" && cp "$work/edit" "$file"
  check "versión distinta en $file" 1 "" "$file declara '1.0.1'" v1.0.0
done

project 0.9.0
check "estable sin fecha" 1 "" "necesita su fecha" v0.9.0
project 0.9.0-rc.1
check "beta de una versión sin fecha" 0 "- nota vieja" "" v0.9.0-rc.1
project 2.0.0
check "sin sección en el changelog" 1 "" "CHANGELOG.md no tiene notas para v2.0.0" v2.0.0
project 1.0.0
printf '## [v1.0.0] - 2026-01-02\n\n## [v0.9.0] - 2026-01-01\n\n- vieja\n' > CHANGELOG.md
check "sección vacía" 1 "" "CHANGELOG.md no tiene notas para v1.0.0" v1.0.0

if [ "$failures" -gt 0 ]; then
  echo "$failures casos fallaron" >&2
  exit 1
fi
