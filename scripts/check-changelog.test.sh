#!/usr/bin/env bash
# Prueba check-changelog.sh en un repositorio temporal.
# Uso: scripts/check-changelog.test.sh
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/check-changelog.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
repo="$work/repo"
git init -q "$repo"
cd "$repo"
git config user.name test
git config user.email test@example.com
mkdir src
echo a > src/a.rs
printf 'uno\ndos\n' > CHANGELOG.md
git add -A
git commit -qm base
base="$(git rev-parse HEAD)"
failures=0

# check <nombre> <código esperado> <texto esperado> <comandos que hacen el cambio>
check() {
  local name="$1" want="$2" text="$3" got=0
  git checkout -q --detach "$base"
  bash -euc "$4"
  git add -A
  git commit -qm "$name"
  bash "$script" "$base" > "$work/output" 2>&1 || got=$?
  if [ "$got" -eq "$want" ] && grep -qF -- "$text" "$work/output"; then
    echo "ok     $name"
  else
    echo "FALLA  $name (código $got, se esperaba $want)"
    cat "$work/output"
    failures=$((failures + 1))
  fi
}

missing="Falta la entrada en CHANGELOG.md"
exempt="Sin cambios de funcionalidad"

check "código sin entrada" 1 "$missing" 'echo b >> src/a.rs'
check "código con entrada" 0 "CHANGELOG.md actualizado" 'echo b >> src/a.rs; echo tres >> CHANGELOG.md'
check "el changelog solo pierde líneas" 1 "$missing" 'echo b >> src/a.rs; echo uno > CHANGELOG.md'
check "borrar código" 1 "src/a.rs" 'rm src/a.rs'
check "mover código a docs" 1 "src/a.rs" 'mkdir docs; mv src/a.rs docs/a.rs'
check "nombre con espacios y ñ" 1 "src/con espacio ñ.rs" 'echo b > "src/con espacio ñ.rs"'

for file in README.md docs/x.html openspec/x.yaml odd/x.txt .github/x.yml .atl/x .vite-hooks/x \
  .gitignore src/.gitignore src/a.test.js src/tests.rs src/tests/a.rs \
  scripts/check-changelog.sh scripts/check-changelog.test.sh; do
  check "exento: $file" 0 "$exempt" "mkdir -p '$(dirname "$file")'; echo x > '$file'"
done

if [ "$failures" -gt 0 ]; then
  echo "$failures casos fallaron" >&2
  exit 1
fi
