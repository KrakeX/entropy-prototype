#!/usr/bin/env bash
# Crea o reemplaza la clave de solo lectura con la que el release lee el repositorio del servidor.
# La clave privada va directo al secret de GitHub: nunca se muestra ni queda en el equipo.
# Uso: scripts/rotate-server-deploy-key.sh    (requiere gh con permisos de administración)
set -euo pipefail

client=KrakeX/entropy-prototype
server=KrakeX/entropy-architecture
title="entropy-prototype release"

umask 077
work="$(mktemp -d)"
new=""
finish() {
  rm -rf "$work"
  # Si algo falló antes de guardar el secret, la clave nueva no sirve.
  if [ -n "$new" ]; then gh api -X DELETE "repos/$server/keys/$new" --silent; fi
}
trap finish EXIT

old="$(gh api --paginate "repos/$server/keys" --jq ".[] | select(.title == \"$title\") | .id")"
ssh-keygen -q -t ed25519 -N "" -C "$title" -f "$work/key"
new="$(gh api "repos/$server/keys" -f title="$title" -f key="$(cat "$work/key.pub")" -F read_only=true --jq .id)"
gh secret set SERVER_DEPLOY_KEY --env release --repo "$client" < "$work/key"
created="$new"
new=""

for id in $old; do gh api -X DELETE "repos/$server/keys/$id" --silent; done
echo "Clave $created activa en $server, solo lectura."
