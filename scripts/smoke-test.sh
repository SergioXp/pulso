#!/usr/bin/env bash
# Autoprueba integral del bot en modo papel.
# - Usa directorios temporales y un puerto libre: no toca state/, logs/ ni el 8787.
# - Fase 1: umbrales relajados para forzar compras contra el libro real de Bitvavo.
# - Fase 2: fuerza take profit en positions.json y verifica el cierre, las métricas,
#   los informes, los logs y el dashboard.
# - Limpia todo al terminar. Requiere conexión a Internet, curl y python3.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

command -v curl >/dev/null 2>&1 || { echo "Falta curl" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "Falta python3" >&2; exit 1; }

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/pulso-smoke.XXXXXX")"
STATE_DIR="$TMP_DIR/state"
LOG_DIR="$TMP_DIR/logs"
BOT_LOG="$TMP_DIR/bot.log"
BIN="${PULSO_SMOKE_BIN:-$ROOT/target/debug/trading-crypto-bot}"
PID=""
PORT="${PULSO_SMOKE_PORT:-$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')}"
URL="http://127.0.0.1:$PORT"

cleanup() {
  local status=$?
  if [[ -n "$PID" ]] && kill -0 "$PID" 2>/dev/null; then
    kill -INT "$PID" 2>/dev/null || true
    for _ in $(seq 1 50); do
      kill -0 "$PID" 2>/dev/null || break
      sleep 0.2
    done
    if kill -0 "$PID" 2>/dev/null; then
      kill -KILL "$PID" 2>/dev/null || true
    fi
    wait "$PID" 2>/dev/null || true
  fi
  if [[ $status -ne 0 && -f "$BOT_LOG" ]]; then
    echo "--- últimas líneas del bot ---" >&2
    tail -n 80 "$BOT_LOG" >&2 || true
  fi
  rm -rf "$TMP_DIR"
  exit "$status"
}
trap cleanup EXIT

fail() {
  echo "FALLO: $*" >&2
  exit 1
}

if [[ "${PULSO_SMOKE_SKIP_BUILD:-0}" != "1" ]]; then
  echo "Compilando binario de prueba (debug)..."
  cargo build --quiet
fi
[[ -x "$BIN" ]] || fail "no existe el binario $BIN"

# Ejecutar dentro de TMP_DIR aísla la autoprueba de cualquier .env del proyecto.
COMMON_ENV=(
  "STATE_DIR=$STATE_DIR"
  "LOG_DIR=$LOG_DIR"
  "DASHBOARD_HOST=127.0.0.1"
  "DASHBOARD_PORT=$PORT"
  "PAPER_STARTING_QUOTE=1000"
  "PAPER_FEE_PCT=0.05"
  "HEARTBEAT_INTERVAL_SECS=2"
  "SELL_CHECK_INTERVAL_SECS=2"
  "RUST_LOG=info"
)

start_bot() {
  local label="$1"
  shift
  echo "[$label] arrancando bot de prueba en $URL..."
  ( cd "$TMP_DIR" && exec env "${COMMON_ENV[@]}" "$@" "$BIN" ) >>"$BOT_LOG" 2>&1 &
  PID=$!
  for _ in $(seq 1 150); do
    if ! kill -0 "$PID" 2>/dev/null; then
      wait "$PID" || true
      PID=""
      fail "$label: el bot terminó antes de abrir el dashboard"
    fi
    if curl -fsS --max-time 2 "$URL/api/health" -o "$TMP_DIR/health.json" 2>/dev/null; then
      if python3 - "$TMP_DIR/health.json" "$URL" <<'PY'
import json, sys
health = json.load(open(sys.argv[1], encoding="utf-8"))
assert health.get("app") == "pulso", health
assert health.get("status") == "ok", health
assert health.get("mode") == "paper", health
assert isinstance(health.get("pid"), int) and health["pid"] > 0, health
assert health.get("dashboard_url") == sys.argv[2], health
PY
      then
        [[ -s "$STATE_DIR/dashboard.json" ]] || fail "$label: falta state/dashboard.json"
        python3 - "$STATE_DIR/dashboard.json" "$URL" "$PID" <<'PY'
import json, sys
discovery = json.load(open(sys.argv[1], encoding="utf-8"))
url = sys.argv[2]
assert discovery.get("app") == "pulso", discovery
assert discovery.get("url") == url, discovery
assert discovery.get("host") == "127.0.0.1", discovery
assert discovery.get("port") == int(url.rsplit(":", 1)[1]), discovery
assert discovery.get("pid") == int(sys.argv[3]), discovery
assert discovery.get("mode") == "paper", discovery
assert discovery.get("started_at"), discovery
PY
        echo "[$label] dashboard listo"
        return 0
      fi
    fi
    sleep 0.2
  done
  fail "$label: timeout esperando /api/health"
}

stop_bot() {
  local label="$1"
  local signal="${2:-INT}"
  [[ -n "$PID" ]] || return 0
  if kill -0 "$PID" 2>/dev/null; then
    kill -"$signal" "$PID" 2>/dev/null || true
  fi
  for _ in $(seq 1 100); do
    kill -0 "$PID" 2>/dev/null || break
    sleep 0.2
  done
  if kill -0 "$PID" 2>/dev/null; then
    kill -KILL "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
    PID=""
    fail "$label: el bot no terminó tras SIG$signal"
  fi
  local code=0
  wait "$PID" || code=$?
  PID=""
  [[ $code -eq 0 ]] || fail "$label: el bot salió con código $code"
  [[ ! -e "$STATE_DIR/dashboard.json" ]] || fail "$label: state/dashboard.json no se borró al apagar"
  echo "[$label] detenido correctamente (SIG$signal)"
}

wait_positions() {
  for _ in $(seq 1 120); do
    kill -0 "$PID" 2>/dev/null || fail "el bot terminó mientras se esperaban posiciones"
    if curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json" 2>/dev/null; then
      if python3 - "$TMP_DIR/dashboard.json" 2>/dev/null <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
assert len(data["positions"]) >= 1, "aún no hay posiciones abiertas"
PY
      then
        return 0
      fi
    fi
    sleep 1
  done
  fail "timeout esperando la primera compra simulada"
}

wait_closed() {
  local expected="$1"
  for _ in $(seq 1 120); do
    kill -0 "$PID" 2>/dev/null || fail "el bot terminó mientras se esperaban los cierres"
    if curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json" 2>/dev/null; then
      if python3 - "$TMP_DIR/dashboard.json" "$expected" 2>/dev/null <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
expected = int(sys.argv[2])
assert len(data["positions"]) == 0, f"quedan {len(data['positions'])} posiciones abiertas"
assert len(data["trades"]) >= expected, f"faltan operaciones cerradas ({len(data['trades'])}/{expected})"
PY
      then
        return 0
      fi
    fi
    sleep 1
  done
  fail "timeout esperando el cierre forzado de las posiciones"
}

echo "Directorio temporal: $TMP_DIR (puerto $PORT)"

# Fase 1: compras con umbrales relajados.
start_bot "compra" \
  "SCAN_INTERVAL_SECS=60" \
  "MIN_SCORE=0" \
  "REQUIRE_UPTREND=false" \
  "MIN_VOLUME_RATIO=0" \
  "MIN_RSI=1" \
  "MAX_RSI=100" \
  "MIN_ATR_PCT=0.05" \
  "MAX_ATR_PCT=50" \
  "MAX_SPREAD_PCT=5.0" \
  "MAX_SLIPPAGE_PCT=5.0" \
  "MIN_QUOTE_VOLUME=1000" \
  "MAX_CANDIDATES=15" \
  "MAX_NEW_POSITIONS_PER_SCAN=2" \
  "MAX_OPEN_POSITIONS=2"

wait_positions

# Recursos web y salud del dashboard.
for path in "/" "/styles.css" "/app.js" "/favicon.svg" "/api/health" "/api/dashboard"; do
  code="$(curl -sS --max-time 5 -o "$TMP_DIR/asset.tmp" -w '%{http_code}' "$URL$path")"
  [[ "$code" == "200" ]] || fail "GET $path devolvió HTTP $code"
  [[ -s "$TMP_DIR/asset.tmp" ]] || fail "GET $path devolvió cuerpo vacío"
done
curl -fsS --max-time 5 "$URL/" -o "$TMP_DIR/index.html"
grep -q "<title>Pulso" "$TMP_DIR/index.html" || fail "index.html inesperado"
grep -q 'data-view="help"' "$TMP_DIR/index.html" || fail "falta el acceso a Ayuda en el menú"
grep -q 'id="view-help"' "$TMP_DIR/index.html" || fail "falta la vista de Ayuda"
grep -q 'id="pause-btn"' "$TMP_DIR/index.html" || fail "falta el botón de pausa"
grep -q 'id="live-config"' "$TMP_DIR/index.html" || fail "falta el apartado de uso real"
curl -fsS --max-time 5 "$URL/app.js" -o "$TMP_DIR/app.js"
grep -q '"use strict"' "$TMP_DIR/app.js" || fail "app.js inesperado"
grep -q 'function renderHelp' "$TMP_DIR/app.js" || fail "falta renderHelp en app.js"
grep -q 'function renderLiveSettings' "$TMP_DIR/app.js" || fail "falta renderLiveSettings en app.js"
grep -q 'function tooltipHtml' "$TMP_DIR/app.js" || fail "falta tooltipHtml en app.js"
grep -q 'function closePosition' "$TMP_DIR/app.js" || fail "falta closePosition en app.js"
grep -q 'data-close-position' "$TMP_DIR/app.js" || fail "falta el botón de cierre manual en app.js"
grep -q '/api/positions/close' "$TMP_DIR/app.js" || fail "falta la llamada a /api/positions/close en app.js"
grep -q 'account.bitvavo.com/markets/' "$TMP_DIR/app.js" || fail "falta el enlace a la cotización de Bitvavo en app.js"
grep -q 'Posición entre stop y objetivo' "$TMP_DIR/app.js" || fail "falta la etiqueta de posición entre stop y objetivo en app.js"
grep -q 'Avance desde la entrada al objetivo' "$TMP_DIR/app.js" || fail "falta el avance desde la entrada al objetivo en app.js"
grep -q 'function renderReconciliationStatus' "$TMP_DIR/app.js" || fail "falta el aviso de reconciliación en app.js"
grep -q 'id="reconcile-banner"' "$TMP_DIR/index.html" || fail "falta el aviso de reconciliación en index.html"
grep -q 'function apiFetch' "$TMP_DIR/app.js" || fail "falta apiFetch en app.js"
grep -q '"quote_asset"' "$TMP_DIR/app.js" || fail "falta quote_asset en la exportación CSV de app.js"

# Cabeceras de seguridad y rechazo de Host/Origin ajenos en loopback.
curl -fsS --max-time 5 -D "$TMP_DIR/headers.txt" -o /dev/null "$URL/"
grep -qi '^X-Frame-Options: DENY' "$TMP_DIR/headers.txt" || fail "falta X-Frame-Options: DENY"
grep -qi '^Cross-Origin-Resource-Policy: same-origin' "$TMP_DIR/headers.txt" || fail "falta Cross-Origin-Resource-Policy"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/host-bad.json" -w '%{http_code}' -H 'Host: evil.example' "$URL/api/health")"
[[ "$code" == "400" ]] || fail "Host ajeno devolvió HTTP $code (se esperaba 400)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/origin-bad.json" -w '%{http_code}' -H 'Origin: http://evil.example' "$URL/api/health")"
[[ "$code" == "403" ]] || fail "Origin ajeno devolvió HTTP $code (se esperaba 403)"

curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json"
python3 - "$TMP_DIR/dashboard.json" <<'PY'
import json, math, sys

data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data["config"]["mode"] == "paper"
assert data["config"]["saved_mode"] == "paper"
assert data["config"]["live_configured"] is False
assert data["config"]["live_fee_pct"] == 0.25
assert abs(data["config"]["fee_pct"] - 0.05) < 1e-12
assert data["bot"]["running"] is True
assert data["bot"]["paused"] is False
assert "next_scan_at" in data["bot"]
assert data["bot"]["quote_asset"] == "USDC"
reconciliation = data["reconciliation"]
assert reconciliation["enabled"] is False and reconciliation["blocked"] is False, reconciliation
assert reconciliation["issues"] == [], reconciliation
assert "risk" in data and data["risk"]["auto_pause_reason"] is None, data.get("risk")
assert data["wallet"]["quote_free"] >= 0
assert data["performance"]["open_positions"] >= 1
assert data["performance"]["exposure_pct"] > 0
assert len(data["equity_curve"]) >= 1
api = data["api"]
assert api["total_calls"] > 0, api
assert api["total_errors"] == 0, api
endpoints = {e["endpoint"] for e in api["endpoints"]}
assert "GET /markets" in endpoints, endpoints
assert "GET /ticker/24h" in endpoints, endpoints
assert "GET /{market}/book" in endpoints, endpoints
opened = [p for p in data["positions"] if p["quantity"] > 0]
assert opened, data["positions"]
for p in opened:
    for key in ("entry_price", "mark_price", "stop_loss", "take_profit", "market_value"):
        assert math.isfinite(p[key]) and p[key] > 0, (key, p[key])
    assert p["take_profit"] > p["entry_price"], p
    assert p["stop_loss"] < p["take_profit"], p
    assert p["entry_fee_quote"] > 0
    assert p["estimated_exit_fee_quote"] > 0
    assert math.isfinite(p["entry_slippage_pct"])
    assert math.isfinite(p["entry_spread_pct"]) and p["entry_spread_pct"] >= 0
    assert p["entry_order_id"] and p["base_asset"]
kinds = {e["kind"] for e in data["events"]}
for kind in ("bot_started", "scan_completed", "filter_completed", "position_opened"):
    assert kind in kinds, (kind, sorted(kinds))
print(f"Compra verificada: {len(opened)} posición(es), {api['total_calls']} llamadas API, 0 errores")
PY

# Pausa y reanudación sin matar el proceso.
code="$(curl -sS --max-time 5 -o "$TMP_DIR/control.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"paused":true}' "$URL/api/control")"
[[ "$code" == "200" ]] || fail "POST /api/control (pausa) devolvió HTTP $code"
sleep 1
python3 - "$TMP_DIR/control.json" <<'PY'
import json, sys
res = json.load(open(sys.argv[1], encoding="utf-8"))
assert res["paused"] is True and res["changed"] is True, res
PY
curl -fsS --max-time 5 "$URL/api/health" -o "$TMP_DIR/health.json"
python3 - "$TMP_DIR/health.json" <<'PY'
import json, sys
health = json.load(open(sys.argv[1], encoding="utf-8"))
assert health["paused"] is True and health["mode"] == "paper", health
assert health.get("app") == "pulso" and health.get("pid", 0) > 0, health
PY
curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json"
python3 - "$TMP_DIR/dashboard.json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data["bot"]["paused"] is True, data["bot"]
assert data["bot"]["next_scan_at"] is None, data["bot"]
assert any(e["kind"] == "bot_paused" for e in data["events"]), "falta evento bot_paused"
PY
code="$(curl -sS --max-time 5 -o "$TMP_DIR/control-bad.json" -w '%{http_code}' -X POST -d '{"paused":false}' "$URL/api/control")"
[[ "$code" == "415" ]] || fail "POST /api/control sin JSON devolvió HTTP $code (se esperaba 415)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/control.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"paused":false}' "$URL/api/control")"
[[ "$code" == "200" ]] || fail "POST /api/control (reanudar) devolvió HTTP $code"
sleep 1
curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json"
python3 - "$TMP_DIR/dashboard.json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data["bot"]["paused"] is False, data["bot"]
assert any(e["kind"] == "bot_resumed" for e in data["events"]), "falta evento bot_resumed"
PY

# Uso real: rechazo de live sin credenciales y guardado de modo paper en execution.json.
code="$(curl -sS --max-time 5 -o "$TMP_DIR/execution-live.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"mode":"live"}' "$URL/api/execution")"
[[ "$code" == "400" ]] || fail "POST /api/execution live sin claves devolvió HTTP $code (se esperaba 400)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/execution-paper.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"mode":"paper","live_fee_pct":0.25}' "$URL/api/execution")"
[[ "$code" == "200" ]] || fail "POST /api/execution paper devolvió HTTP $code"
[[ -s "$STATE_DIR/execution.json" ]] || fail "falta state/execution.json"
[[ ! -e "$STATE_DIR/live/secrets.json" ]] || fail "no debe existir secrets.json en la prueba"
python3 - "$TMP_DIR/execution-paper.json" "$STATE_DIR/execution.json" <<'PY'
import json, sys
view = json.load(open(sys.argv[1], encoding="utf-8"))
saved = json.load(open(sys.argv[2], encoding="utf-8"))
assert view["mode"] == "paper" and view["saved_mode"] == "paper", view
assert view["live_configured"] is False and "api_secret" not in view, view
assert saved["trading_mode"] == "paper" and saved["live_fee_pct"] == 0.25, saved
PY
code="$(curl -sS --max-time 5 -o "$TMP_DIR/execution-bad.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"mode":"paper","live_fee_pct":9}' "$URL/api/execution")"
[[ "$code" == "400" ]] || fail "POST /api/execution con comisión inválida devolvió HTTP $code (se esperaba 400)"
# Cierre manual: validación de la ruta sin vender posiciones reales de la prueba.
code="$(curl -sS --max-time 5 -o "$TMP_DIR/close-bad.json" -w '%{http_code}' -X POST -d '{"symbol":"BTC-USDC"}' "$URL/api/positions/close")"
[[ "$code" == "415" ]] || fail "POST /api/positions/close sin JSON devolvió HTTP $code (se esperaba 415)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/close-bad.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"symbol":""}' "$URL/api/positions/close")"
[[ "$code" == "400" ]] || fail "POST /api/positions/close sin símbolo devolvió HTTP $code (se esperaba 400)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/close-bad.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"symbol":"NOEXISTE-USDC"}' "$URL/api/positions/close")"
[[ "$code" == "404" ]] || fail "POST /api/positions/close con posición inexistente devolvió HTTP $code (se esperaba 404)"
echo "Pausa, reanudación, uso real y validación de cierre manual verificados (sin credenciales live)"

stop_bot "compra"

POSITIONS_FILE="$STATE_DIR/paper/positions.json"
[[ -f "$POSITIONS_FILE" ]] || fail "no se creó $POSITIONS_FILE"
python3 - "$POSITIONS_FILE" <<'PY'
import json, sys
path = sys.argv[1]
with open(path, encoding="utf-8") as handle:
    positions = json.load(handle)
assert isinstance(positions, list) and positions, "no hay posiciones para forzar el cierre"
for position in positions:
    entry = float(position["entry_price"])
    assert entry > 0
    position["take_profit"] = entry * 0.5
    position["stop_loss"] = entry * 2.0
with open(path, "w", encoding="utf-8") as handle:
    json.dump(positions, handle, indent=2, ensure_ascii=False)
print(f"Posiciones preparadas para cierre forzado: {len(positions)}")
PY
EXPECTED_TOTAL="$(python3 -c 'import json, sys; print(len(json.load(open(sys.argv[1], encoding="utf-8"))))' "$POSITIONS_FILE")"

# Fase 2: umbrales imposibles para no abrir compras nuevas; solo debe cerrar.
start_bot "cierre" \
  "SCAN_INTERVAL_SECS=3600" \
  "MIN_SCORE=100" \
  "REQUIRE_UPTREND=true" \
  "MIN_VOLUME_RATIO=50" \
  "MIN_RSI=99" \
  "MAX_RSI=100" \
  "MIN_ATR_PCT=40" \
  "MAX_ATR_PCT=50" \
  "MIN_QUOTE_VOLUME=1000" \
  "MAX_CANDIDATES=1" \
  "MAX_NEW_POSITIONS_PER_SCAN=1" \
  "MAX_OPEN_POSITIONS=2"

wait_closed "$EXPECTED_TOTAL"

curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json"
python3 - "$TMP_DIR/dashboard.json" "$EXPECTED_TOTAL" <<'PY'
import json, math, sys

data = json.load(open(sys.argv[1], encoding="utf-8"))
expected = int(sys.argv[2])
trades = data["trades"]
assert len(trades) >= expected, (len(trades), expected)
assert len(data["positions"]) == 0, data["positions"]
assert data["bot"]["running"] is True
assert data["performance"]["total_trades"] >= expected
assert data["performance"]["open_positions"] == 0
api = data["api"]
assert api["total_calls"] > 0 and api["total_errors"] == 0, api
endpoints = {e["endpoint"]: e for e in api["endpoints"]}
assert "GET /ticker/24h" in endpoints, endpoints.keys()
assert endpoints.get("GET /ticker/price", {}).get("calls", 0) <= 2, endpoints.get("GET /ticker/price")
assert "GET /{market}/book" in endpoints, endpoints.keys()
assert len(data["equity_curve"]) >= 2
assert "position_closed" in {e["kind"] for e in data["events"]}
for trade in trades[:expected]:
    assert trade["exit_reason"] == "take_profit", trade["exit_reason"]
    for key in (
        "quantity", "entry_price", "exit_price", "quote_invested", "quote_received",
        "entry_fee_quote", "exit_fee_quote", "fees_quote", "gross_pnl_quote",
        "gross_pnl_pct", "net_pnl_quote", "net_pnl_pct", "entry_slippage_pct",
        "exit_slippage_pct", "entry_spread_pct", "exit_spread_pct", "score",
    ):
        assert math.isfinite(trade[key]), (key, trade[key])
    assert trade["quantity"] > 0 and trade["entry_price"] > 0 and trade["exit_price"] > 0
    assert trade["entry_fee_quote"] > 0 and trade["exit_fee_quote"] > 0
    assert abs(trade["fees_quote"] - (trade["entry_fee_quote"] + trade["exit_fee_quote"])) < 1e-6
    assert abs(trade["net_pnl_quote"] - (trade["gross_pnl_quote"] - trade["fees_quote"])) < 1e-6
    assert trade["entry_spread_pct"] >= 0 and trade["exit_spread_pct"] >= 0
    assert trade["entry_order_id"] and trade["exit_order_id"]
    assert trade["entry_order_id"] != trade["exit_order_id"]
    assert trade["duration_secs"] >= 0
    assert abs(trade["quote_received"] - (trade["exit_price"] * trade["quantity"] - trade["exit_fee_quote"])) < 0.01
perf = data["performance"]
assert abs(perf["cash"] - data["wallet"]["quote_free"]) < 1e-6
assert abs(perf["equity"] - perf["cash"]) < 1e-6
assert abs(perf["total_pnl_net"] - perf["realized_pnl_net"]) < 1e-6
assert perf["cash"] > 0
assert abs((perf["equity"] - perf["starting_balance"]) - perf["total_pnl_net"]) < 0.01, (
    perf["equity"], perf["starting_balance"], perf["total_pnl_net"]
)
print(
    f"Cierre verificado: {len(trades)} operación(es), PnL neto {perf['total_pnl_net']:+.4f} USDC, "
    f"{api['total_calls']} llamadas API, 0 errores"
)
PY

# Configuración editable: perfiles, edición campo a campo, validación y persistencia.
CONFIG_FILE="$STATE_DIR/paper/config.json"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/config-low.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"preset":"low_risk"}' "$URL/api/config")"
[[ "$code" == "200" ]] || fail "POST /api/config (low_risk) devolvió HTTP $code"
python3 - "$TMP_DIR/config-low.json" "$CONFIG_FILE" <<'PY'
import json, sys
cfg = json.load(open(sys.argv[1], encoding="utf-8"))
assert cfg["min_score"] == 75.0 and cfg["risk_per_trade_pct"] == 0.4, cfg
assert cfg["max_spread_pct"] == 0.3 and cfg["max_slippage_pct"] == 0.25, cfg
assert cfg["max_open_positions"] == 2 and cfg["require_uptrend"] is True
assert cfg["cooldown_after_stop_minutes"] == 120 and cfg["max_daily_loss_pct"] == 1.5, cfg
assert cfg["max_drawdown_pct"] == 6.0, cfg
saved = json.load(open(sys.argv[2], encoding="utf-8"))
assert saved["min_score"] == 75.0 and saved["trailing_stop_pct"] == 1.5, saved
assert saved["cooldown_after_stop_minutes"] == 120 and saved["max_drawdown_pct"] == 6.0, saved
PY
code="$(curl -sS --max-time 5 -o "$TMP_DIR/config-bad.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"values":{"scan_interval_secs":300}}' "$URL/api/config")"
[[ "$code" == "400" ]] || fail "POST /api/config incompleto devolvió HTTP $code (se esperaba 400)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/config-bad.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"preset":"extremo"}' "$URL/api/config")"
[[ "$code" == "400" ]] || fail "POST /api/config con preset desconocido devolvió HTTP $code (se esperaba 400)"
code="$(curl -sS --max-time 5 -o "$TMP_DIR/config-custom.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"preset":"default"}' "$URL/api/config")"
[[ "$code" == "200" ]] || fail "POST /api/config (default) devolvió HTTP $code"
python3 - "$CONFIG_FILE" "$TMP_DIR/config-values.json" <<'PY'
import json, sys
values = json.load(open(sys.argv[1], encoding="utf-8"))
assert values["min_score"] == 65.0, values
values["min_score"] = 66.5
json.dump({"values": values}, open(sys.argv[2], "w", encoding="utf-8"))
PY
code="$(curl -sS --max-time 5 -o "$TMP_DIR/config-custom.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' --data-binary "@$TMP_DIR/config-values.json" "$URL/api/config")"
[[ "$code" == "200" ]] || fail "POST /api/config (values) devolvió HTTP $code"
curl -fsS --max-time 5 "$URL/api/dashboard" -o "$TMP_DIR/dashboard.json"
python3 - "$TMP_DIR/dashboard.json" "$TMP_DIR/config-custom.json" "$CONFIG_FILE" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
response = json.load(open(sys.argv[2], encoding="utf-8"))
saved = json.load(open(sys.argv[3], encoding="utf-8"))
assert response["min_score"] == 66.5 and data["config"]["min_score"] == 66.5, data["config"]
assert saved["min_score"] == 66.5, saved
assert "quote_assets" in data["config"] and data["config"]["quote_assets"], data["config"]
PY
code="$(curl -sS --max-time 5 -o "$TMP_DIR/config-reset.json" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"preset":"default"}' "$URL/api/config")"
[[ "$code" == "200" ]] || fail "POST /api/config (restaurar default) devolvió HTTP $code"
echo "Configuración verificada: perfiles, edición manual, validación y persistencia"

stop_bot "cierre" TERM

# Archivos persistentes, informes y logs tras el apagado ordenado.
[[ -s "$STATE_DIR/paper/analytics.json" ]] || fail "falta analytics.json"
[[ -s "$STATE_DIR/paper/config.json" ]] || fail "falta config.json"
[[ -s "$STATE_DIR/paper/risk.json" ]] || fail "falta risk.json"
[[ -s "$STATE_DIR/paper/reports/api_metrics.json" ]] || fail "falta api_metrics.json"
[[ -s "$STATE_DIR/paper/reports/session-latest.json" ]] || fail "falta session-latest.json"
compgen -G "$STATE_DIR/paper/reports/session-sess-*.json" >/dev/null || fail "falta el informe session-sess-*.json"

python3 - "$STATE_DIR" "$EXPECTED_TOTAL" <<'PY'
import glob, json, os, sys

state_dir = sys.argv[1]
expected = int(sys.argv[2])
paper_dir = os.path.join(state_dir, "paper")
analytics = json.load(open(os.path.join(paper_dir, "analytics.json"), encoding="utf-8"))
assert len(analytics["trades"]) >= expected
assert len(analytics["equity_curve"]) >= 2

metrics = json.load(open(os.path.join(paper_dir, "reports", "api_metrics.json"), encoding="utf-8"))
assert metrics["total_calls"] > 0 and metrics["total_errors"] == 0
assert len(metrics["endpoints"]) > 0 and len(metrics["recent"]) > 0

latest = json.load(open(os.path.join(paper_dir, "reports", "session-latest.json"), encoding="utf-8"))
assert latest["bot"]["running"] is False
assert latest["bot"]["stopped_at"] is not None
assert len(latest["positions"]) == 0
assert latest["performance"]["total_trades"] >= expected
assert latest["api"]["total_calls"] > 0 and latest["api"]["total_errors"] == 0
assert len(latest["events"]) > 0
assert any(event["kind"] == "bot_stopped" for event in latest["events"])
saved_config = json.load(open(os.path.join(paper_dir, "config.json"), encoding="utf-8"))
assert saved_config["min_score"] == 65.0 and saved_config["risk_per_trade_pct"] == 1.0, saved_config
reports = glob.glob(os.path.join(paper_dir, "reports", "session-sess-*.json"))
assert len(reports) >= 1, reports
print(f"Informes y métricas verificados: {len(reports)} informe(s) de sesión")
PY

python3 - "$LOG_DIR" "$EXPECTED_TOTAL" <<'PY'
import glob, json, os, sys

log_dir = sys.argv[1]
expected = int(sys.argv[2])
files = sorted(glob.glob(os.path.join(log_dir, "trading-*.jsonl")))
assert files, f"no hay JSONL en {log_dir}"
counts = {}
for path in files:
    with open(path, encoding="utf-8") as handle:
        for number, line in enumerate(handle, 1):
            line = line.strip()
            if not line:
                continue
            try:
                event = json.loads(line)
            except json.JSONDecodeError as error:
                raise AssertionError(f"JSON inválido en {path}:{number}: {error}") from error
            kind = event.get("event")
            counts[kind] = counts.get(kind, 0) + 1
for required in (
    "bot_started", "scan_completed", "analysis_completed", "filter_completed",
    "buy_order_submitted", "order_filled", "position_opened", "position_marked",
    "sell_triggered", "position_closed", "config_updated", "bot_stopped",
):
    assert counts.get(required, 0) > 0, (required, sorted(counts))
assert counts["position_closed"] >= expected, counts
print(f"Logs JSONL verificados: {sum(counts.values())} eventos, {counts['position_closed']} cierre(s)")
PY

echo "SMOKE TEST OK (directorios temporales eliminados)"
