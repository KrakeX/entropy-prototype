#!/usr/bin/env bash
# Mide la RAM (RSS) de una app de escritorio en macOS, sumando TODOS sus procesos.
#
# Uso:
#   scripts/measure-app-ram.sh entropy <etiqueta> [segundos]   # app Entropy (Tauri)
#   scripts/measure-app-ram.sh discord <etiqueta> [segundos]   # Discord (Electron), para comparar
# Ej.:
#   scripts/measure-app-ram.sh entropy reposo 60
#   scripts/measure-app-ram.sh entropy llamada 60
#   scripts/measure-app-ram.sh discord llamada 60
#
# Cómo cuenta los procesos:
# - Entropy = proceso `entropy-client` (Rust) + procesos WebKit (WebContent,
#   Networking, GPU) que aparecieron DESPUÉS de abrir la app. Por eso el script
#   toma una foto de los procesos WebKit antes y te pide abrir la app recién ahí.
#   Cierra Safari y otras apps WebKit mientras mides.
# - Discord = todos los procesos cuyo nombre contiene "Discord" (app + helpers).
#
# Resultado: CSV con una muestra por segundo y un resumen (mín/promedio/máx) en
# ./mediciones/.
set -euo pipefail

APP="${1:?uso: measure-app-ram.sh entropy|discord <etiqueta> [segundos]}"
LABEL="${2:?falta la etiqueta (ej. reposo, llamada)}"
SECONDS_TO_RUN="${3:-60}"
OUT="$(cd "$(dirname "$0")/.." && pwd)/mediciones"
STAMP="$(date +%Y%m%d-%H%M%S)"
CSV="$OUT/ram-$APP-$LABEL-$STAMP.csv"
mkdir -p "$OUT"

webkit_pids() { pgrep -f 'com.apple.WebKit\.' 2>/dev/null | sort -n || true; }

case "$APP" in
  entropy)
    BEFORE="$(webkit_pids)"
    if ! pgrep -x entropy-client >/dev/null; then
      read -r -p "Abre Entropy ahora y presiona Enter cuando esté en la pantalla a medir… " _
    fi
    APP_PID="$(pgrep -x entropy-client | head -1)"
    [[ -n "$APP_PID" ]] || { echo "No encuentro el proceso entropy-client"; exit 1; }
    AFTER="$(webkit_pids)"
    WEBKIT="$(comm -13 <(echo "$BEFORE") <(echo "$AFTER") | tr '\n' ' ')"
    pids() { echo "$APP_PID $WEBKIT"; }
    ;;
  discord)
    pids() { pgrep -f 'Discord' | tr '\n' ' '; }
    ;;
  *) echo "app desconocida: $APP"; exit 2 ;;
esac

echo "segundo,rss_mb,procesos" > "$CSV"
echo "› Midiendo $APP ($LABEL) durante ${SECONDS_TO_RUN}s… procesos: $(pids)"
for s in $(seq 1 "$SECONDS_TO_RUN"); do
  P="$(pids)"
  # shellcheck disable=SC2086
  TOTAL_KB="$(ps -o rss= -p ${P// /,} 2>/dev/null | awk '{t+=$1} END {print t+0}')"
  COUNT="$(echo $P | wc -w | tr -d ' ')"
  awk -v s="$s" -v kb="$TOTAL_KB" -v n="$COUNT" 'BEGIN {printf "%d,%.1f,%d\n", s, kb/1024, n}' >> "$CSV"
  sleep 1
done

SUMMARY="$OUT/ram-$APP-$LABEL-$STAMP.txt"
awk -F, 'NR>1 {v=$2; s+=v; n++; if(min==""||v<min)min=v; if(v>max)max=v} END {printf "muestras: %d\nmin: %.1f MB\npromedio: %.1f MB\nmax: %.1f MB\n", n, min, s/n, max}' "$CSV" \
  | { echo "app: $APP · etiqueta: $LABEL · equipo: $(sysctl -n hw.model 2>/dev/null || uname -m) · macOS $(sw_vers -productVersion 2>/dev/null || echo '?')"; cat; } | tee "$SUMMARY"
echo "› Detalle en $CSV"
