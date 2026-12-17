#!/usr/bin/env python3
"""Orquestador del modo aprendizaje: instancias en papel con configuración evolutiva.

Cada candidato es un proceso normal del bot, aislado con su propio STATE_DIR,
LOG_DIR y DASHBOARD_PORT, siempre en modo papel y sin claves live. Al terminar
cada ventana se detiene con SIGINT, se leen sus métricas, se puntúa y se generan
élites/mutaciones/cruces para la siguiente generación.

Uso típico:
    python3 scripts/learning.py --hours 8 --instances 4 --generation-hours 2
    python3 scripts/learning.py --hours 8 --instances 4 --quote EUR --dry-run
"""

import argparse
import copy
import datetime as dt
import json
import math
import os
import random
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Campos que se pueden mutar. Se mantienen fijos ritmo, velas, exclusiones,
# moneda, comisión, saldo inicial, rutas y conexión para que la comparación
# entre candidatos sea justa y el consumo de API predecible.
FLOAT_BOUNDS = {
    "min_score": (45.0, 85.0),
    "min_rsi": (25.0, 80.0),
    "max_rsi": (30.0, 90.0),
    "min_volume_ratio": (0.5, 2.5),
    "min_atr_pct": (0.3, 3.0),
    "max_atr_pct": (1.5, 10.0),
    "max_spread_pct": (0.10, 2.0),
    "max_slippage_pct": (0.10, 1.5),
    "risk_per_trade_pct": (0.05, 2.0),
    "max_position_pct": (5.0, 50.0),
    "min_order_quote": (5.0, 50.0),
    "buy_buffer_pct": (0.2, 2.0),
    "stop_atr_multiplier": (1.0, 4.0),
    "min_stop_pct": (0.8, 5.0),
    "max_stop_pct": (2.0, 12.0),
    "risk_reward_ratio": (1.2, 4.0),
    "trailing_stop_pct": (0.0, 8.0),
    "breakeven_at_r": (0.3, 3.0),
    "max_daily_loss_pct": (0.5, 15.0),
    "max_drawdown_pct": (3.0, 30.0),
}
INT_BOUNDS = {
    "max_open_positions": (1, 6),
    "max_new_positions_per_scan": (1, 3),
    "cooldown_after_stop_minutes": (0, 480),
}
MUTABLE_FIELDS = list(FLOAT_BOUNDS.keys()) + list(INT_BOUNDS.keys()) + ["require_uptrend"]
FILTER_FIELDS = [
    "min_score",
    "min_rsi",
    "max_rsi",
    "min_volume_ratio",
    "min_atr_pct",
    "max_atr_pct",
    "max_spread_pct",
    "max_slippage_pct",
    "require_uptrend",
    "max_open_positions",
    "max_new_positions_per_scan",
]
RISK_FIELDS = [
    "risk_per_trade_pct",
    "max_position_pct",
    "min_order_quote",
    "buy_buffer_pct",
    "stop_atr_multiplier",
    "min_stop_pct",
    "max_stop_pct",
    "risk_reward_ratio",
    "trailing_stop_pct",
    "breakeven_at_r",
    "cooldown_after_stop_minutes",
    "max_daily_loss_pct",
    "max_drawdown_pct",
]
# Bloques de búsqueda: cada generación muta solo un bloque para reducir el espacio.
MUTATION_BLOCKS = {
    "filtro": FILTER_FIELDS,
    "riesgo": [
        "risk_per_trade_pct",
        "max_position_pct",
        "min_order_quote",
        "buy_buffer_pct",
        "max_daily_loss_pct",
        "max_drawdown_pct",
    ],
    "salidas": [
        "stop_atr_multiplier",
        "min_stop_pct",
        "max_stop_pct",
        "risk_reward_ratio",
        "trailing_stop_pct",
        "breakeven_at_r",
        "cooldown_after_stop_minutes",
    ],
}
REQUIRED_FIELDS = [
    "scan_interval_secs",
    "sell_check_interval_secs",
    "heartbeat_interval_secs",
    "min_quote_volume",
    "max_candidates",
    "analysis_interval",
    "analysis_candles",
    "min_score",
    "min_rsi",
    "max_rsi",
    "min_volume_ratio",
    "min_atr_pct",
    "max_atr_pct",
    "max_spread_pct",
    "max_slippage_pct",
    "require_uptrend",
    "max_open_positions",
    "max_new_positions_per_scan",
    "risk_per_trade_pct",
    "max_position_pct",
    "min_order_quote",
    "buy_buffer_pct",
    "stop_atr_multiplier",
    "min_stop_pct",
    "max_stop_pct",
    "risk_reward_ratio",
    "trailing_stop_pct",
    "breakeven_at_r",
    "cooldown_after_stop_minutes",
    "max_daily_loss_pct",
    "max_drawdown_pct",
]

STOP_REQUESTED = False
ACTIVE_PROCS = []


def now_iso():
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def clamp(value, low, high):
    return max(low, min(high, value))


def find_bot(explicit):
    if explicit:
        path = Path(explicit).expanduser()
        if not path.is_file():
            raise SystemExit(f"No existe el binario del bot: {path}")
        return str(path)
    env_bin = os.environ.get("BOT_BIN")
    if env_bin and Path(env_bin).is_file():
        return env_bin
    for candidate in ("target/release/trading-crypto-bot", "target/debug/trading-crypto-bot"):
        path = ROOT / candidate
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
    raise SystemExit(
        "No se encontró el binario del bot. Compila con `cargo build --release` "
        "o pasa --bot-bin / ruta al ejecutable."
    )


def load_preset(bot_bin, preset):
    result = subprocess.run(
        [bot_bin, "--print-preset-config", preset],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=30,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"El bot no pudo imprimir el perfil {preset}: {result.stderr.strip()}"
        )
    return json.loads(result.stdout)


def normalize_config(cfg):
    """Aplica límites duros y coherencia para que la configuración pase la validación del bot."""
    c = copy.deepcopy(cfg)
    missing = [key for key in REQUIRED_FIELDS if key not in c]
    if missing:
        raise RuntimeError(f"Faltan campos en la configuración base: {missing}")

    for key, (low, high) in FLOAT_BOUNDS.items():
        c[key] = round(clamp(float(c[key]), low, high), 4)
    for key, (low, high) in INT_BOUNDS.items():
        c[key] = int(clamp(int(round(float(c[key]))), low, high))
    c["require_uptrend"] = bool(c["require_uptrend"])

    # RSI: mínimo < máximo con margen.
    if c["min_rsi"] >= c["max_rsi"] - 2.0:
        c["min_rsi"] = max(FLOAT_BOUNDS["min_rsi"][0], c["max_rsi"] - 5.0)
        if c["min_rsi"] >= c["max_rsi"] - 2.0:
            c["max_rsi"] = min(FLOAT_BOUNDS["max_rsi"][1], c["min_rsi"] + 5.0)
    # ATR: mínimo < máximo.
    if c["min_atr_pct"] >= c["max_atr_pct"] - 0.2:
        c["min_atr_pct"] = max(FLOAT_BOUNDS["min_atr_pct"][0], c["max_atr_pct"] - 1.0)
        if c["min_atr_pct"] >= c["max_atr_pct"] - 0.1:
            c["max_atr_pct"] = min(
                FLOAT_BOUNDS["max_atr_pct"][1], c["min_atr_pct"] + 0.5
            )
    # Stops: mínimo <= máximo.
    if c["max_stop_pct"] < c["min_stop_pct"]:
        c["max_stop_pct"] = min(
            FLOAT_BOUNDS["max_stop_pct"][1], c["min_stop_pct"] + 1.0
        )
        if c["max_stop_pct"] < c["min_stop_pct"]:
            c["min_stop_pct"] = max(0.8, c["max_stop_pct"] - 0.5)

    c["max_new_positions_per_scan"] = min(
        c["max_new_positions_per_scan"], c["max_open_positions"]
    )
    # Riesgo nominal alcanzable con tope de posición × stop máximo.
    max_risk = c["max_position_pct"] * c["max_stop_pct"] / 100.0
    if c["risk_per_trade_pct"] > max_risk or round(c["risk_per_trade_pct"], 4) > max_risk:
        c["risk_per_trade_pct"] = math.floor(max_risk * 10000.0) / 10000.0
    if not math.isfinite(c["risk_per_trade_pct"]) or c["risk_per_trade_pct"] <= 0.0:
        c["risk_per_trade_pct"] = 0.05
    return c


def mutate(cfg, rng, scale=1.0, fields=None):
    child = copy.deepcopy(cfg)
    pool = list(fields) if fields else MUTABLE_FIELDS
    count = rng.randint(2, min(5, len(pool)))
    for key in rng.sample(pool, k=count):
        if key == "require_uptrend":
            if rng.random() < 0.35:
                child[key] = not bool(child[key])
            continue
        if key in INT_BOUNDS:
            low, high = INT_BOUNDS[key]
            current = float(child[key])
            if key == "cooldown_after_stop_minutes":
                delta = int(round(rng.uniform(-30, 30) * scale))
                if delta == 0:
                    delta = rng.choice([-15, 15])
            else:
                delta = rng.choice([-1, 1])
            child[key] = int(clamp(round(current) + delta, low, high))
            continue
        low, high = FLOAT_BOUNDS[key]
        current = float(child[key])
        factor = 1.0 + rng.uniform(-0.20, 0.20) * scale
        value = current * factor
        if rng.random() < 0.20:
            value = current + rng.uniform(-1.0, 1.0) * (high - low) * 0.05 * scale
        child[key] = round(clamp(value, low, high), 4)
    return normalize_config(child)


def crossover(parent_a, parent_b, rng, fields=None):
    child = copy.deepcopy(parent_a)
    pool = list(fields) if fields else (FILTER_FIELDS + RISK_FIELDS)
    for key in rng.sample(pool, k=max(1, len(pool) // 2)):
        child[key] = parent_b[key]
    return mutate(normalize_config(child), rng, scale=0.5, fields=fields)


def config_key(cfg):
    return json.dumps(cfg, sort_keys=True, separators=(",", ":"))


def unique_variant(base, rng, seen, scale=1.0, fields=None):
    candidate = normalize_config(base)
    for _ in range(40):
        candidate = mutate(
            candidate if _ == 0 else base,
            rng,
            scale=scale + 0.1 * _,
            fields=fields,
        )
        key = config_key(candidate)
        if key not in seen:
            seen.add(key)
            return candidate
    # Último recurso: variación más amplia de un campo.
    pool = list(fields) if fields else MUTABLE_FIELDS
    for _ in range(100):
        candidate = copy.deepcopy(base)
        key = rng.choice(pool)
        if key in INT_BOUNDS:
            low, high = INT_BOUNDS[key]
            candidate[key] = rng.randint(low, high)
        elif key == "require_uptrend":
            candidate[key] = rng.choice([True, False])
        else:
            low, high = FLOAT_BOUNDS[key]
            candidate[key] = round(rng.uniform(low, high), 4)
        candidate = normalize_config(candidate)
        ck = config_key(candidate)
        if ck not in seen:
            seen.add(ck)
            return candidate
    return candidate


def explorer_config(base, rng, variant=0):
    """Perfil permisivo para aumentar la probabilidad de que el bot entre al mercado.

    Mantiene el bloqueo de tendencia bajista del filtro, pero relaja umbrales de
    score, RSI, volumen, ATR, spread y deslizamiento, y permite tendencia neutral.
    """
    c = copy.deepcopy(base)
    c.update(
        {
            "min_score": rng.uniform(45.0, 52.0),
            "min_rsi": rng.uniform(30.0, 40.0),
            "max_rsi": rng.uniform(72.0, 82.0),
            "min_volume_ratio": rng.uniform(0.5, 0.8),
            "min_atr_pct": rng.uniform(0.3, 0.45),
            "max_atr_pct": rng.uniform(8.0, 10.0),
            "max_spread_pct": rng.uniform(0.8, 1.5),
            "max_slippage_pct": rng.uniform(0.6, 1.2),
            "require_uptrend": False,
            "max_open_positions": rng.choice([4, 5, 6]),
            "max_new_positions_per_scan": rng.choice([2, 3]),
            "risk_per_trade_pct": rng.uniform(0.5, 1.5),
            "max_position_pct": rng.uniform(20.0, 35.0),
            "min_order_quote": 10.0,
            "cooldown_after_stop_minutes": rng.choice([15, 30, 60]),
            "max_daily_loss_pct": rng.uniform(4.0, 8.0),
            "max_drawdown_pct": rng.uniform(12.0, 20.0),
        }
    )
    if variant % 2 == 1:
        c["min_score"] = rng.uniform(45.0, 48.0)
        c["min_volume_ratio"] = rng.uniform(0.5, 0.65)
        c["max_spread_pct"] = rng.uniform(1.0, 1.8)
    return normalize_config(c)


def build_population(
    generation,
    instances,
    base_configs,
    elites,
    rng,
    seen_global,
    focus_fields=None,
    focus_name=None,
):
    """Devuelve lista de (etiqueta, config, padres). Incluye siempre el control default."""
    default_cfg = base_configs["default"]
    population = []
    seen_this = set(seen_global)
    if generation == 0:
        planned = [("control default", default_cfg, [])]
        if instances >= 2:
            planned.append(("explorador permisivo 1", explorer_config(base_configs["high"], rng, 0), []))
        if instances >= 3:
            planned.append(("explorador permisivo 2", explorer_config(base_configs["default"], rng, 1), []))
        if instances >= 4:
            planned.append(("perfil high", base_configs["high"], []))
        if instances >= 5:
            planned.append(("perfil low", base_configs["low"], []))
        while len(planned) < instances:
            idx = len(planned) + 1
            base = rng.choice([base_configs["default"], base_configs["high"]])
            candidate = explorer_config(base, rng, idx)
            planned.append((f"explorador inicial {idx}", candidate, []))
        for label, cfg, parents in planned[:instances]:
            key = config_key(cfg)
            if key in seen_this:
                cfg = unique_variant(cfg, rng, seen_global, scale=0.8)
                key = config_key(cfg)
            seen_this.add(key)
            population.append((label, cfg, parents))
        return population

    # Generaciones siguientes: control default + explorador permisivo + élites + cruce + diversidad.
    population.append(("control default", default_cfg, []))
    seen_this.add(config_key(default_cfg))
    if instances >= 2:
        explorer = explorer_config(rng.choice([base_configs["high"], base_configs["default"]]), rng, generation)
        if config_key(explorer) in seen_this:
            explorer = unique_variant(explorer, rng, seen_global, scale=0.8)
        seen_this.add(config_key(explorer))
        population.append((f"explorador permisivo g{generation}", explorer, []))
    cursor = 0
    crossover_done = False
    elite_budget = max(1, (instances - 2) // 2) if elites else 0
    focus_suffix = f" [{focus_name}]" if focus_name else ""
    while len(population) < instances:
        if elites and cursor < min(len(elites), elite_budget):
            elite = elites[cursor]
            cursor += 1
            candidate = unique_variant(
                elite["config"], rng, seen_this, scale=0.8, fields=focus_fields
            )
            population.append(
                (f"mutación de {elite['id']}{focus_suffix}", candidate, [elite["id"]])
            )
            continue
        if len(elites) >= 2 and not crossover_done:
            crossover_done = True
            a, b = rng.sample(elites[: min(3, len(elites))], 2)
            candidate = crossover(a["config"], b["config"], rng, fields=focus_fields)
            key = config_key(candidate)
            if key in seen_this:
                candidate = unique_variant(
                    candidate, rng, seen_this, scale=1.0, fields=focus_fields
                )
            else:
                seen_this.add(key)
            population.append(
                (
                    f"cruce {a['id']} × {b['id']}{focus_suffix}",
                    candidate,
                    [a["id"], b["id"]],
                )
            )
            continue
        base = rng.choice([base_configs["low"], base_configs["default"], base_configs["high"]])
        if elites and rng.random() < 0.5:
            base = rng.choice(elites)["config"]
            candidate = unique_variant(base, rng, seen_this, scale=1.0, fields=focus_fields)
            population.append((f"mutación de élite{focus_suffix}", candidate, []))
        else:
            candidate = unique_variant(base, rng, seen_this, scale=1.0, fields=focus_fields)
            population.append((f"variante aleatoria{focus_suffix}", candidate, []))
    return population[:instances]


def free_port(start, used):
    port = start
    while port < 65535:
        if port in used:
            port += 1
            continue
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                sock.bind(("127.0.0.1", port))
                used.add(port)
                return port
            except OSError:
                port += 1
    raise RuntimeError("No hay puertos libres en el rango solicitado")


def write_json_atomic(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    tmp.replace(path)


def append_jsonl(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(value, ensure_ascii=False) + "\n")


def clean_child_env(state_dir, log_dir, port, quote, base_url):
    remove = {
        "TRADING_MODE",
        "STATE_DIR",
        "LOG_DIR",
        "DASHBOARD_HOST",
        "DASHBOARD_PORT",
        "QUOTE_ASSET",
        "QUOTE_ASSETS",
        "PAPER_STARTING_QUOTE",
        "BITVAVO_BASE_URL",
        "BITVAVO_API_KEY",
        "BITVAVO_API_SECRET",
        "BITVAVO_OPERATOR_ID",
    }
    env = {k: v for k, v in os.environ.items() if k not in remove}
    env.update(
        {
            "TRADING_MODE": "paper",
            "STATE_DIR": str(state_dir),
            "LOG_DIR": str(log_dir),
            "DASHBOARD_HOST": "127.0.0.1",
            "DASHBOARD_PORT": str(port),
            "QUOTE_ASSET": quote,
            "PAPER_STARTING_QUOTE": "1000",
            "BITVAVO_BASE_URL": base_url,
            "BITVAVO_API_KEY": "",
            "BITVAVO_API_SECRET": "",
            "BITVAVO_OPERATOR_ID": "",
        }
    )
    return env


def launch_candidate(bot_bin, candidate_dir, config, port, quote, base_url):
    state_dir = Path(candidate_dir) / "state"
    log_dir = Path(candidate_dir) / "logs"
    config_path = state_dir / "paper" / "config.json"
    write_json_atomic(Path(candidate_dir) / "config.json", config)
    write_json_atomic(config_path, config)
    log_dir.mkdir(parents=True, exist_ok=True)
    env = clean_child_env(state_dir, log_dir, port, quote, base_url)
    log_path = log_dir / "bot.log"
    with log_path.open("ab") as log_handle:
        proc = subprocess.Popen(
            [bot_bin],
            cwd=str(candidate_dir),
            env=env,
            stdout=log_handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    return proc, log_path


def stop_item(item, timeout=30.0):
    proc = item["proc"]
    if proc.poll() is not None:
        return True
    try:
        os.killpg(os.getpgid(proc.pid), signal.SIGINT)
    except (ProcessLookupError, PermissionError):
        try:
            proc.send_signal(signal.SIGINT)
        except ProcessLookupError:
            pass
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return True
        time.sleep(0.25)
    try:
        os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        try:
            proc.kill()
        except ProcessLookupError:
            pass
    try:
        proc.wait(timeout=5)
    except Exception:
        pass
    return False


def stop_all(items, timeout=30.0):
    alive = [item for item in items if item["proc"].poll() is None]
    for item in alive:
        try:
            os.killpg(os.getpgid(item["proc"].pid), signal.SIGINT)
        except (ProcessLookupError, PermissionError):
            try:
                item["proc"].send_signal(signal.SIGINT)
            except ProcessLookupError:
                pass
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if all(item["proc"].poll() is not None for item in items):
            break
        time.sleep(0.25)
    killed = set()
    for item in items:
        if item["proc"].poll() is None:
            killed.add(id(item))
            try:
                os.killpg(os.getpgid(item["proc"].pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                try:
                    item["proc"].kill()
                except ProcessLookupError:
                    pass
    for item in items:
        try:
            item["proc"].wait(timeout=5)
        except Exception:
            pass
    return killed


def read_json(path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except Exception:
        return None


def read_jsonl(path):
    values = []
    try:
        for line in Path(path).read_text(encoding="utf-8").splitlines():
            if line.strip():
                values.append(json.loads(line))
    except Exception:
        pass
    return values


def remove_file_if_exists(path):
    try:
        Path(path).unlink()
    except FileNotFoundError:
        pass


def closed_trades_count(candidate_dir):
    analytics = read_json(Path(candidate_dir) / "state" / "paper" / "analytics.json")
    if isinstance(analytics, dict) and isinstance(analytics.get("trades"), list):
        return len(analytics["trades"])
    return 0


def rate_limit_low(candidate_dir, min_remaining):
    if min_remaining <= 0:
        return False
    metrics = read_json(
        Path(candidate_dir) / "state" / "paper" / "reports" / "api_metrics.json"
    )
    if not isinstance(metrics, dict):
        return False
    recent = metrics.get("recent")
    if not isinstance(recent, list):
        return False
    now_ms = time.time() * 1000.0
    for record in recent:
        if not isinstance(record, dict):
            continue
        remaining = record.get("rate_limit_remaining")
        if not isinstance(remaining, (int, float)):
            continue
        reset_at = record.get("rate_limit_reset_at")
        if isinstance(reset_at, (int, float)) and reset_at < now_ms:
            return False
        limit = record.get("rate_limit_limit")
        return remaining <= min_remaining or (
            isinstance(limit, (int, float))
            and limit > 0
            and remaining / limit < 0.05
        )
    return False


def run_window(items, window_seconds, target_trades, min_rate_limit):
    """Espera la ventana, para candidatos al llegar a target_trades y vigila la API."""
    window_end = time.monotonic() + window_seconds
    rate_limited = False
    last_check = 0.0
    while time.monotonic() < window_end and not STOP_REQUESTED:
        for item in items:
            code = item["proc"].poll()
            if code is not None and item["status"] == "running":
                item["status"] = "early_exit"
                item["error"] = (
                    f"el bot terminó antes de tiempo (código {code}); revisa {item['log_path']}"
                )
        if all(item["proc"].poll() is not None for item in items):
            break
        now = time.monotonic()
        if now - last_check >= 5.0:
            last_check = now
            for item in items:
                if item["status"] != "running":
                    continue
                if target_trades > 0 and closed_trades_count(item["candidate_dir"]) >= target_trades:
                    if stop_item(item):
                        item["status"] = "target_reached"
                    else:
                        item["status"] = "early_exit"
                        item["error"] = (
                            f"no respondió a SIGINT; se envió SIGKILL ({item['log_path']})"
                        )
                    item["ended_at"] = now_iso()
                elif rate_limit_low(item["candidate_dir"], min_rate_limit):
                    rate_limited = True
                    break
            if rate_limited:
                break
        time.sleep(1.0)
    if STOP_REQUESTED:
        for item in items:
            if item["proc"].poll() is None:
                item["status"] = "stopped"
    if rate_limited:
        for item in items:
            if item["proc"].poll() is None:
                item["status"] = "rate_limited"
    killed = stop_all(items)
    for item in items:
        if item in ACTIVE_PROCS:
            ACTIVE_PROCS.remove(item)
        item["ended_at"] = now_iso()
        if id(item) in killed and item["status"] in ("running", "target_reached"):
            item["status"] = "early_exit"
            item["error"] = (
                f"no respondió a SIGINT; se envió SIGKILL ({item['log_path']})"
            )
        elif item["status"] == "running":
            item["status"] = "ok"
    return rate_limited


def count_errors(snapshot):
    events = snapshot.get("events") if isinstance(snapshot, dict) else None
    if not isinstance(events, list):
        return 0
    return sum(1 for event in events if isinstance(event, dict) and event.get("level") == "error")


def downsample_curve(points, max_points=80):
    """Reduce una curva de capital conservando primero, último y puntos intermedios."""
    if not isinstance(points, list) or not points:
        return []
    if len(points) <= max_points:
        return points
    step = (len(points) - 1) / float(max_points - 1)
    sampled = []
    for i in range(max_points):
        idx = int(round(i * step))
        if sampled and sampled[-1] is points[idx]:
            continue
        sampled.append(points[idx])
    return sampled


def extract_equity_curve(analytics, snapshot, starting_balance=None, max_points=80):
    """Extrae la curva de capital del candidato en formato compacto y comparable."""
    raw = []
    if isinstance(analytics, dict) and isinstance(analytics.get("equity_curve"), list):
        raw = analytics["equity_curve"]
    elif isinstance(snapshot, dict) and isinstance(snapshot.get("equity_curve"), list):
        raw = snapshot["equity_curve"]
    if not isinstance(raw, list):
        return []
    points = []
    for entry in raw:
        if not isinstance(entry, dict):
            continue
        equity = entry.get("equity")
        if not isinstance(equity, (int, float)) or not math.isfinite(float(equity)):
            continue
        points.append(
            {
                "ts": entry.get("ts"),
                "equity": round(float(equity), 6),
                "open_positions": int(entry.get("open_positions") or 0),
            }
        )
    if not points:
        return []
    base = None
    if isinstance(starting_balance, (int, float)) and float(starting_balance) > 0:
        base = float(starting_balance)
    elif points[0]["equity"] > 0:
        base = points[0]["equity"]
    if base:
        for point in points:
            point["return_pct"] = round((point["equity"] / base - 1.0) * 100.0, 4)
    return downsample_curve(points, max_points)


def evaluate_candidate(candidate_dir, min_trades):
    state_dir = Path(candidate_dir) / "state" / "paper"
    analytics_path = state_dir / "analytics.json"
    report_dir = state_dir / "reports"
    session_latest = report_dir / "session-latest.json"
    analytics = read_json(analytics_path)
    snapshot = read_json(session_latest)
    risk = read_json(state_dir / "risk.json")
    metrics = {
        "return_pct": 0.0,
        "max_drawdown_pct": 0.0,
        "profit_factor": 0.0,
        "trades": 0,
        "wins": 0,
        "win_rate_pct": 0.0,
        "fees_quote": 0.0,
        "auto_pause_reason": None,
        "errors": 0,
        "fitness": -100.0,
        "valid": False,
        "invalid_reason": None,
        "equity_curve": [],
    }
    starting_balance = None
    if isinstance(analytics, dict) and isinstance(analytics.get("trades"), list):
        trades = analytics["trades"]
        metrics["trades"] = len(trades)
        metrics["wins"] = sum(1 for t in trades if isinstance(t, dict) and (t.get("net_pnl_quote") or 0) > 0)
        metrics["win_rate_pct"] = (
            metrics["wins"] / metrics["trades"] * 100.0 if metrics["trades"] else 0.0
        )
        metrics["fees_quote"] = round(
            sum(float(t.get("fees_quote") or 0.0) for t in trades if isinstance(t, dict)), 6
        )
    if isinstance(snapshot, dict):
        perf = snapshot.get("performance") or {}
        risk_view = snapshot.get("risk") or {}
        starting = perf.get("starting_balance") if isinstance(perf, dict) else None
        if isinstance(starting, (int, float)) and float(starting) > 0:
            starting_balance = float(starting)
        if isinstance(perf, dict):
            if perf.get("total_return_pct") is not None:
                metrics["return_pct"] = float(perf.get("total_return_pct") or 0.0)
            elif starting and perf.get("total_pnl_net") is not None:
                metrics["return_pct"] = float(perf.get("total_pnl_net") or 0.0) / float(starting) * 100.0
            metrics["max_drawdown_pct"] = float(perf.get("max_drawdown_pct") or 0.0)
            pf = perf.get("profit_factor")
            if pf is not None:
                metrics["profit_factor"] = float(pf)
            elif metrics["wins"] > 0:
                metrics["profit_factor"] = 3.0
            else:
                metrics["profit_factor"] = 0.0
            if perf.get("total_trades") is not None:
                metrics["trades"] = int(perf.get("total_trades") or 0)
        metrics["auto_pause_reason"] = risk_view.get("auto_pause_reason") if isinstance(risk_view, dict) else None
        metrics["errors"] = count_errors(snapshot)
    elif isinstance(risk, dict):
        metrics["auto_pause_reason"] = (risk.get("auto_pause") or {}).get("reason") if isinstance(risk.get("auto_pause"), dict) else None
    metrics["equity_curve"] = extract_equity_curve(analytics, snapshot, starting_balance)

    pf = metrics["profit_factor"]
    pf_term = min(max(pf, 0.0), 3.0) if math.isfinite(pf) else 3.0
    fitness = (
        metrics["return_pct"]
        - 0.5 * metrics["max_drawdown_pct"]
        + 0.25 * pf_term
    )
    if metrics["trades"] < min_trades:
        fitness -= 5.0 * (min_trades - metrics["trades"])
    fitness -= min(3.0, 0.25 * metrics["errors"])
    metrics["fitness"] = round(fitness, 6)
    metrics["return_pct"] = round(metrics["return_pct"], 6)
    metrics["max_drawdown_pct"] = round(metrics["max_drawdown_pct"], 6)
    metrics["profit_factor"] = round(metrics["profit_factor"], 6)
    metrics["win_rate_pct"] = round(metrics["win_rate_pct"], 4)
    return metrics


class MarketCacheProxy:
    """Proxy local de solo lectura para compartir respuestas públicas entre candidatos."""

    def __init__(self, ttl):
        self.ttl = ttl
        self.cache = {}
        self.lock = threading.Lock()
        self.hits = 0
        self.misses = 0
        proxy = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format, *args):
                return

            def do_GET(self):
                parsed = urllib.parse.urlsplit(self.path)
                key = parsed.path + ("?" + parsed.query if parsed.query else "")
                now = time.monotonic()
                with proxy.lock:
                    entry = proxy.cache.get(key)
                    if entry and now - entry[0] <= proxy.ttl:
                        proxy.hits += 1
                    else:
                        proxy.misses += 1
                        upstream = "https://api.bitvavo.com/v2" + parsed.path
                        if parsed.query:
                            upstream += "?" + parsed.query
                        request = urllib.request.Request(
                            upstream,
                            headers={"User-Agent": "trading-crypto-learning-cache/1.0"},
                        )
                        try:
                            with urllib.request.urlopen(request, timeout=15) as response:
                                status = response.status
                                body = response.read()
                                headers = {
                                    name: value
                                    for name, value in response.headers.items()
                                    if name.lower() == "content-type"
                                    or name.lower().startswith("bitvavo-ratelimit")
                                }
                        except urllib.error.HTTPError as error:
                            status = error.code
                            body = error.read()
                            headers = {
                                name: value
                                for name, value in error.headers.items()
                                if name.lower() == "content-type"
                                or name.lower().startswith("bitvavo-ratelimit")
                            }
                        except Exception as error:
                            status = 502
                            body = json.dumps({"error": str(error)}).encode("utf-8")
                            headers = {"Content-Type": "application/json"}
                        entry = (time.monotonic(), status, body, headers)
                        if 200 <= status < 300:
                            proxy.cache[key] = entry
                _, status, body, headers = entry
                self.send_response(status)
                for name, value in headers.items():
                    self.send_header(name, value)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    @property
    def url(self):
        return f"http://127.0.0.1:{self.port}"

    def start(self):
        self.thread.start()

    def stop(self):
        if self.thread.is_alive():
            self.server.shutdown()
        self.server.server_close()


def metric_summary(record):
    return {
        "id": record["id"],
        "label": record["label"],
        "status": record["status"],
        "valid": record.get("valid", False),
        "invalid_reason": record.get("invalid_reason"),
        "fitness": record["fitness"],
        "return_pct": record["return_pct"],
        "max_drawdown_pct": record["max_drawdown_pct"],
        "profit_factor": record["profit_factor"],
        "trades": record["trades"],
        "win_rate_pct": record["win_rate_pct"],
        "fees_quote": record["fees_quote"],
        "errors": record["errors"],
        "auto_pause_reason": record["auto_pause_reason"],
        "equity_curve": record.get("equity_curve") or [],
    }


def build_record(item, generation, metrics):
    return {
        "id": item["id"],
        "generation": generation,
        "index": item["index"],
        "label": item["label"],
        "parents": item["parents"],
        "config": item["config"],
        "port": item["port"],
        "started_at": item["started_at"],
        "ended_at": item["ended_at"],
        "status": item["status"],
        "error": item["error"],
        **metrics,
    }


def print_generation_table(records):
    print(
        f"{'Candidato':<20} {'Retorno':>9} {'DD máx':>8} {'PF':>6} {'Trades':>7} {'Fitness':>9}  Estado"
    )
    for rec in records:
        pf = rec["profit_factor"]
        pf_text = "∞" if rec.get("wins", 0) > 0 and pf >= 3.0 else f"{pf:.2f}"
        status = rec["status"]
        if not rec.get("valid", False) and status in ("ok", "target_reached"):
            status = "sin muestra"
        detail = rec.get("invalid_reason") or rec.get("error")
        print(
            f"{rec['id']:<20} {rec['return_pct']:>+8.2f}% {rec['max_drawdown_pct']:>7.2f}% "
            f"{pf_text:>6} {rec['trades']:>7} {rec['fitness']:>+9.2f}  {status}"
            + (f" ({detail})" if detail else "")
        )


def parse_iso(ts):
    if not isinstance(ts, str):
        return None
    try:
        return dt.datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except ValueError:
        return None


def lock_is_active(run_dir):
    lock_path = Path(run_dir) / "run.lock"
    if not lock_path.is_file():
        return None
    try:
        pid = int(lock_path.read_text(encoding="utf-8").strip())
    except Exception:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def write_lock(run_dir):
    path = Path(run_dir)
    if lock_is_active(path) is True:
        raise SystemExit(f"La ejecución {path.name} sigue activa en otro proceso.")
    (path / "run.lock").write_text(str(os.getpid()), encoding="utf-8")


def release_lock(run_dir):
    lock_path = Path(run_dir) / "run.lock"
    try:
        if lock_path.read_text(encoding="utf-8").strip() == str(os.getpid()):
            lock_path.unlink()
    except Exception:
        pass


def find_resume_dir(explicit):
    if explicit:
        path = Path(explicit).expanduser().resolve()
        if not (path / "run.json").is_file():
            raise SystemExit(f"No hay run.json para reanudar en {path}")
        if lock_is_active(path) is True:
            raise SystemExit(f"La ejecución {path.name} sigue activa en otro proceso.")
        return path
    learning_dir = ROOT / "learning"
    candidates = []
    if learning_dir.is_dir():
        for path in learning_dir.iterdir():
            if not (path.is_dir() and (path / "run.json").is_file()):
                continue
            meta = read_json(path / "run.json")
            if not isinstance(meta, dict):
                continue
            if meta.get("status") not in ("running", "stopped", "rate_limited", "error"):
                continue
            active = lock_is_active(path)
            if active is True:
                continue
            if active is None and meta.get("status") == "running":
                # Ejecución antigua sin run.lock: no se reanuda sola para no pisar un proceso vivo.
                continue
            candidates.append(path)
    if not candidates:
        raise SystemExit("No hay ejecuciones sin terminar para reanudar.")
    candidates.sort(key=lambda path: path.name, reverse=True)
    return candidates[0]


def record_is_valid(record, min_trades):
    if "valid" in record:
        return bool(record["valid"])
    return record.get("status") == "ok" and int(record.get("trades") or 0) >= min_trades


def apply_validity(metrics, item_status, min_trades, rate_limited):
    process_ok = item_status in ("ok", "target_reached")
    valid = (
        process_ok
        and not rate_limited
        and metrics["trades"] >= min_trades
        and metrics["errors"] == 0
    )
    metrics["valid"] = valid
    if valid:
        metrics["invalid_reason"] = None
    elif rate_limited:
        metrics["invalid_reason"] = "límite de API"
    elif not process_ok:
        metrics["invalid_reason"] = f"proceso: {item_status}"
    elif metrics["trades"] < min_trades:
        metrics["invalid_reason"] = (
            f"muestra insuficiente: {metrics['trades']} < {min_trades} trades"
        )
    elif metrics["errors"] > 0:
        metrics["invalid_reason"] = f"{metrics['errors']} errores de API"
    else:
        metrics["invalid_reason"] = "no válido"
    if not process_ok:
        metrics["fitness"] = -100.0
    return metrics


def parse_args():
    parser = argparse.ArgumentParser(
        description="Modo aprendizaje: varias instancias en papel con configuraciones evolutivas."
    )
    parser.add_argument("--hours", type=float, default=8.0, help="Duración total del experimento en horas (defecto 8).")
    parser.add_argument("--instances", type=int, default=4, help="Instancias simultáneas (defecto 4).")
    parser.add_argument("--generation-hours", type=float, default=2.0, help="Duración de cada ventana/generación en horas (defecto 2).")
    parser.add_argument("--validation-hours", type=float, default=1.0, help="Duración de la validación final contra default (0 la desactiva; defecto 1).")
    parser.add_argument("--base-port", type=int, default=8790, help="Primer puerto del dashboard para los candidatos (defecto 8790; evita el 8787).")
    parser.add_argument("--quote", default="USDC", help="Moneda cotizada: USDC o EUR (defecto USDC).")
    parser.add_argument("--min-trades", type=int, default=10, help="Mínimo de operaciones cerradas para considerar válido un candidato (defecto 10).")
    parser.add_argument("--target-trades", type=int, default=10, help="Detiene un candidato al llegar a este número de operaciones cerradas (0 lo desactiva; defecto 10).")
    parser.add_argument("--min-rate-limit", type=int, default=20, help="Aborta la generación si quedan estas llamadas o menos, o menos del 5 % del límite (0 lo desactiva; defecto 20).")
    parser.add_argument("--cache-ttl", type=float, default=5.0, help="Segundos de caché del proxy de mercado compartido (0 lo desactiva; defecto 5).")
    parser.add_argument("--resume", action="store_true", help="Reanuda una ejecución existente (usa --run-dir o la última sin terminar).")
    parser.add_argument("--seed", type=int, default=None, help="Semilla aleatoria para reproducibilidad.")
    parser.add_argument("--run-dir", default=None, help="Carpeta de salida (defecto learning/run-AAAAMMDD-HHMMSS).")
    parser.add_argument("--bot-bin", default=None, help="Ruta al binario del bot (defecto target/release o target/debug).")
    parser.add_argument("--dry-run", action="store_true", help="Genera y muestra la población inicial sin lanzar procesos ni escribir archivos.")
    return parser.parse_args()


def run_validation(run_dir, best, default_cfg, args, quote, bot_bin, base_url):
    validation_dir = run_dir / "validation"
    if validation_dir.exists():
        shutil.rmtree(validation_dir)
    if config_key(best["config"]) == config_key(default_cfg):
        return {
            "status": "failed",
            "hours": args.validation_hours,
            "min_trades": args.min_trades,
            "best": None,
            "control": None,
            "promoted": False,
        }
    validation_dir.mkdir(parents=True, exist_ok=True)
    used_ports = set()
    items = []
    specs = [
        ("validation-best", "validación mejor", best["config"]),
        ("validation-control", "control default", default_cfg),
    ]
    for index, (candidate_id, label, cfg) in enumerate(specs):
        candidate_dir = validation_dir / f"cand-{index:02d}"
        candidate_dir.mkdir(parents=True, exist_ok=True)
        port = free_port(args.base_port, used_ports)
        started_at = now_iso()
        proc, log_path = launch_candidate(bot_bin, candidate_dir, cfg, port, quote, base_url)
        item = {
            "id": candidate_id,
            "index": index,
            "label": label,
            "parents": [],
            "config": cfg,
            "candidate_dir": candidate_dir,
            "port": port,
            "started_at": started_at,
            "proc": proc,
            "log_path": log_path,
            "status": "running",
            "error": None,
        }
        items.append(item)
        ACTIVE_PROCS.append(item)
        time.sleep(0.5)
    print(
        f"\nValidación final: {args.validation_hours:g} h, mínimo {args.min_trades} trades",
        flush=True,
    )
    rate_limited = run_window(
        items,
        args.validation_hours * 3600.0,
        args.target_trades,
        args.min_rate_limit,
    )
    records = []
    for item in items:
        metrics = evaluate_candidate(item["candidate_dir"], args.min_trades)
        apply_validity(metrics, item["status"], args.min_trades, rate_limited)
        records.append(build_record(item, -1, metrics))
    best_record = records[0]
    control_record = records[1]
    if rate_limited:
        status = "rate_limited"
    elif not best_record["valid"] or not control_record["valid"]:
        status = "insufficient_sample"
    elif best_record["fitness"] > control_record["fitness"]:
        status = "passed"
    else:
        status = "failed"
    promoted = status == "passed"
    return {
        "status": status,
        "hours": args.validation_hours,
        "min_trades": args.min_trades,
        "best": metric_summary(best_record),
        "control": metric_summary(control_record),
        "promoted": promoted,
    }


def main():
    global STOP_REQUESTED
    args = parse_args()
    if args.hours <= 0 or args.generation_hours <= 0:
        raise SystemExit("--hours y --generation-hours deben ser mayores que 0.")
    if args.validation_hours < 0:
        raise SystemExit("--validation-hours no puede ser negativo.")
    if args.instances < 1:
        raise SystemExit("--instances debe ser al menos 1.")
    if args.instances > 8:
        raise SystemExit("Por el límite de la API de Bitvavo, usa como máximo 8 instancias (recomendado 4).")
    if args.min_trades < 1:
        raise SystemExit("--min-trades debe ser al menos 1.")
    if args.target_trades < 0:
        raise SystemExit("--target-trades no puede ser negativo.")
    if args.target_trades > 0 and args.target_trades < args.min_trades:
        raise SystemExit("--target-trades debe ser 0 o mayor o igual que --min-trades.")
    if args.min_rate_limit < 0:
        raise SystemExit("--min-rate-limit no puede ser negativo.")
    if args.cache_ttl < 0:
        raise SystemExit("--cache-ttl no puede ser negativo.")
    quote = args.quote.strip().upper()
    if not quote or not quote.isalnum():
        raise SystemExit("--quote debe ser un activo como USDC o EUR.")
    bot_bin = find_bot(args.bot_bin)
    try:
        base_configs = {
            "default": normalize_config(load_preset(bot_bin, "default")),
            "low": normalize_config(load_preset(bot_bin, "low")),
            "high": normalize_config(load_preset(bot_bin, "high")),
        }
    except Exception as error:
        raise SystemExit(f"No se pudieron cargar los perfiles base: {error}")

    if args.dry_run:
        seed = args.seed if args.seed is not None else random.SystemRandom().randint(0, 2**31 - 1)
        rng = random.Random(seed)
        seen_global = set()
        initial_population = build_population(0, args.instances, base_configs, [], rng, seen_global)
        print(f"Simulación (--dry-run): {args.instances} instancias, {args.hours:g} h, ventana {args.generation_hours:g} h, quote {quote}, semilla {seed}")
        for index, (label, cfg, _parents) in enumerate(initial_population):
            print(
                f"  cand-{index:02d} [{label}]: score={cfg['min_score']} RSI={cfg['min_rsi']}-{cfg['max_rsi']} "
                f"riesgo={cfg['risk_per_trade_pct']}% pos_max={cfg['max_position_pct']}% "
                f"stop={cfg['min_stop_pct']}-{cfg['max_stop_pct']}% cooldown={cfg['cooldown_after_stop_minutes']}m "
                f"perdida_diaria={cfg['max_daily_loss_pct']}% dd={cfg['max_drawdown_pct']}%"
            )
        print("OK: configuración válida. No se han lanzado procesos ni creado archivos.")
        return 0

    proxy = None
    run_dir = None
    try:
        if args.resume:
            run_dir = find_resume_dir(args.run_dir)
            run_meta = read_json(run_dir / "run.json")
            if not isinstance(run_meta, dict):
                raise SystemExit(f"run.json inválido en {run_dir}")
            if run_meta.get("status") in ("finished", "insufficient_sample"):
                raise SystemExit(f"La ejecución {run_dir.name} ya terminó; no se puede reanudar.")
            args.instances = int(run_meta.get("instances") or args.instances)
            args.generation_hours = float(run_meta.get("generation_hours") or args.generation_hours)
            args.min_trades = int(run_meta.get("min_trades") or args.min_trades)
            if run_meta.get("target_trades") is not None:
                args.target_trades = int(run_meta["target_trades"])
            if run_meta.get("validation_hours") is not None:
                args.validation_hours = float(run_meta["validation_hours"])
            if run_meta.get("min_rate_limit") is not None:
                args.min_rate_limit = int(run_meta["min_rate_limit"])
            if run_meta.get("cache_ttl") is not None:
                args.cache_ttl = float(run_meta["cache_ttl"])
            if run_meta.get("base_port") is not None:
                args.base_port = int(run_meta["base_port"])
            quote = str(run_meta.get("quote") or quote)
            seed = (
                int(run_meta["seed"])
                if run_meta.get("seed") is not None
                else random.SystemRandom().randint(0, 2**31 - 1)
            )
            lineage = read_jsonl(run_dir / "lineage.jsonl")
            all_records = lineage
            generations = [int(r.get("generation") or 0) for r in lineage]
            existing_gen_dirs = []
            for path in run_dir.glob("gen-*"):
                if path.is_dir():
                    try:
                        existing_gen_dirs.append(int(path.name.split("-")[1]))
                    except (ValueError, IndexError):
                        pass
            last_known = max(
                generations
                + existing_gen_dirs
                + [int(run_meta.get("generations_completed") or 0) - 1]
            )
            generation = max(0, last_known + 1)
            last_gen = max(generations) if generations else None
            elites = []
            if last_gen is not None:
                last_records = [
                    r
                    for r in lineage
                    if int(r.get("generation") or 0) == last_gen
                    and record_is_valid(r, args.min_trades)
                ]
                last_records.sort(key=lambda r: r.get("fitness", -100.0), reverse=True)
                elites = last_records[: max(1, args.instances // 2)]
            best = read_json(run_dir / "best.json")
            if (
                not isinstance(best, dict)
                or best.get("valid") is False
                or int(best.get("trades") or 0) < args.min_trades
                or not isinstance(best.get("config"), dict)
                or not all(
                    isinstance(best.get(key), (int, float))
                    for key in (
                        "fitness",
                        "return_pct",
                        "max_drawdown_pct",
                        "profit_factor",
                        "trades",
                    )
                )
            ):
                best = None
                remove_file_if_exists(run_dir / "best.json")
            else:
                best["validation"] = None
                best["promoted"] = False
                best["note"] = "Pendiente de validación final contra default."
                best["updated_at"] = now_iso()
                write_json_atomic(run_dir / "best.json", best)
            remove_file_if_exists(run_dir / "best-config.json")
            seen_global = {
                config_key(r["config"])
                for r in lineage
                if isinstance(r.get("config"), dict)
            }
            started_at = parse_iso(run_meta.get("started_at"))
            hours = float(run_meta.get("hours") or args.hours)
            args.hours = hours
            if started_at is not None:
                elapsed = (dt.datetime.now(dt.timezone.utc) - started_at).total_seconds()
                remaining_seconds = max(0.0, hours * 3600.0 - elapsed)
            else:
                remaining_seconds = args.hours * 3600.0
            run_meta["status"] = "running"
            run_meta["updated_at"] = now_iso()
            run_meta["resumed_at"] = now_iso()
            run_meta["resume_count"] = int(run_meta.get("resume_count") or 0) + 1
            run_meta["min_trades"] = args.min_trades
            run_meta["target_trades"] = args.target_trades
            run_meta["validation_hours"] = args.validation_hours
            run_meta["min_rate_limit"] = args.min_rate_limit
            run_meta["cache_ttl"] = args.cache_ttl
            run_meta["validation_status"] = None
            run_meta["promoted"] = False
            run_meta["best_id"] = best["id"] if best else None
            run_meta.pop("finished_at", None)
            run_meta.pop("error", None)
            write_json_atomic(run_dir / "run.json", run_meta)
            print(
                f"Reanudando {run_dir.name} en generación {generation}; quedan {remaining_seconds / 60.0:.1f} min",
                flush=True,
            )
        else:
            seed = args.seed if args.seed is not None else random.SystemRandom().randint(0, 2**31 - 1)
            timestamp = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
            run_dir = Path(args.run_dir) if args.run_dir else ROOT / "learning" / f"run-{timestamp}"
            run_dir = run_dir.expanduser().resolve()
            if run_dir.exists() and any(run_dir.iterdir()):
                run_dir = run_dir.with_name(run_dir.name + f"-{os.getpid()}")
            run_dir.mkdir(parents=True, exist_ok=True)
            run_meta = {
                "run_id": run_dir.name,
                "started_at": now_iso(),
                "updated_at": now_iso(),
                "status": "running",
                "hours": args.hours,
                "generation_hours": args.generation_hours,
                "validation_hours": args.validation_hours,
                "instances": args.instances,
                "quote": quote,
                "min_trades": args.min_trades,
                "target_trades": args.target_trades,
                "min_rate_limit": args.min_rate_limit,
                "cache_ttl": args.cache_ttl,
                "base_port": args.base_port,
                "seed": seed,
                "bot_bin": bot_bin,
                "generations_completed": 0,
                "best_id": None,
                "validation_status": None,
                "promoted": False,
            }
            write_json_atomic(run_dir / "run.json", run_meta)
            all_records = []
            elites = []
            best = None
            seen_global = set()
            generation = 0
            remaining_seconds = args.hours * 3600.0

        write_lock(run_dir)
        if args.cache_ttl > 0:
            proxy = MarketCacheProxy(args.cache_ttl)
            proxy.start()
            base_url = proxy.url
        else:
            base_url = "https://api.bitvavo.com/v2"

        rng = random.Random(seed + generation * 1000003)

        def handle_signal(signum, _frame):
            global STOP_REQUESTED
            STOP_REQUESTED = True
            print(f"\nSeñal {signum} recibida: deteniendo candidatos y cerrando la generación…", flush=True)

        signal.signal(signal.SIGINT, handle_signal)
        signal.signal(signal.SIGTERM, handle_signal)

        started_monotonic = time.monotonic()
        deadline = started_monotonic + remaining_seconds
        rate_limited = False
        fatal_early_exit = False
        print(
            f"Aprendizaje en papel | run={run_dir} | quote={quote} | {args.instances} instancias | "
            f"{args.hours:g} h totales | ventana {args.generation_hours:g} h | "
            f"mín. {args.min_trades} trades | objetivo {args.target_trades or 'sin límite'} | "
            f"validación {args.validation_hours:g} h | caché {args.cache_ttl:g} s | semilla {seed}",
            flush=True,
        )

        try:
            while time.monotonic() < deadline and not STOP_REQUESTED:
                remaining = deadline - time.monotonic()
                window_seconds = min(args.generation_hours * 3600.0, remaining)
                if window_seconds < 5.0:
                    break
                focus_name = None
                focus_fields = None
                if generation > 0:
                    focus_name = list(MUTATION_BLOCKS.keys())[generation % len(MUTATION_BLOCKS)]
                    focus_fields = MUTATION_BLOCKS[focus_name]
                population = build_population(
                    generation,
                    args.instances,
                    base_configs,
                    elites,
                    rng,
                    seen_global,
                    focus_fields,
                    focus_name,
                )
                generation_dir = run_dir / f"gen-{generation:03d}"
                generation_dir.mkdir(parents=True, exist_ok=True)
                used_ports = set()
                items = []
                seen_this_gen = set()
                for index, (label, cfg, parents) in enumerate(population):
                    key = config_key(cfg)
                    if key in seen_this_gen and index > 0:
                        cfg = unique_variant(
                            cfg, rng, seen_global, scale=1.2, fields=focus_fields
                        )
                        label = label + " (ajustada)"
                    seen_this_gen.add(config_key(cfg))
                    seen_global.add(config_key(cfg))
                    candidate_id = f"gen-{generation:03d}-cand-{index:02d}"
                    candidate_dir = generation_dir / f"cand-{index:02d}"
                    candidate_dir.mkdir(parents=True, exist_ok=True)
                    port = free_port(args.base_port, used_ports)
                    started_at = now_iso()
                    proc, log_path = launch_candidate(
                        bot_bin, candidate_dir, cfg, port, quote, base_url
                    )
                    item = {
                        "id": candidate_id,
                        "index": index,
                        "label": label,
                        "parents": parents,
                        "config": cfg,
                        "candidate_dir": candidate_dir,
                        "port": port,
                        "started_at": started_at,
                        "proc": proc,
                        "log_path": log_path,
                        "status": "running",
                        "error": None,
                    }
                    items.append(item)
                    ACTIVE_PROCS.append(item)
                    time.sleep(0.5)
                generation_started = time.monotonic()
                print(
                    f"\nGeneración {generation}: {len(items)} candidatos, ventana {window_seconds / 60.0:.1f} min, foco {focus_name or 'inicial'}",
                    flush=True,
                )
                rate_limited = run_window(
                    items,
                    window_seconds,
                    args.target_trades,
                    args.min_rate_limit,
                )
                records = []
                for item in items:
                    metrics = evaluate_candidate(item["candidate_dir"], args.min_trades)
                    apply_validity(metrics, item["status"], args.min_trades, rate_limited)
                    record = build_record(item, generation, metrics)
                    records.append(record)
                    all_records.append(record)
                    append_jsonl(run_dir / "lineage.jsonl", {"ts": now_iso(), **record})
                records_sorted = sorted(
                    records, key=lambda r: (r["valid"], r["fitness"]), reverse=True
                )
                print_generation_table(records_sorted)
                if records and all(r["status"] == "early_exit" for r in records):
                    fatal_early_exit = True
                valid_records = [r for r in records if r["valid"]]
                elites = sorted(
                    valid_records, key=lambda r: r["fitness"], reverse=True
                )[: max(1, args.instances // 2)]
                if valid_records:
                    top = elites[0]
                    if best is None or top["fitness"] > best["fitness"]:
                        best = {
                            "updated_at": now_iso(),
                            "id": top["id"],
                            "generation": generation,
                            "fitness": top["fitness"],
                            "return_pct": top["return_pct"],
                            "max_drawdown_pct": top["max_drawdown_pct"],
                            "profit_factor": top["profit_factor"],
                            "trades": top["trades"],
                            "win_rate_pct": top["win_rate_pct"],
                            "fees_quote": top["fees_quote"],
                            "auto_pause_reason": top["auto_pause_reason"],
                            "equity_curve": top.get("equity_curve") or [],
                            "config": top["config"],
                            "valid": True,
                            "promoted": False,
                            "validation": None,
                            "note": "Pendiente de validación final contra default.",
                        }
                        write_json_atomic(run_dir / "best.json", best)
                        remove_file_if_exists(run_dir / "best-config.json")
                append_jsonl(
                    run_dir / "history.jsonl",
                    {
                        "ts": now_iso(),
                        "generation": generation,
                        "window_seconds": round(time.monotonic() - generation_started, 1),
                        "best_id": elites[0]["id"] if elites else None,
                    },
                )
                generation += 1
                completed_generations = len(
                    {int(r.get("generation") or 0) for r in all_records}
                )
                run_meta.update(
                    {
                        "updated_at": now_iso(),
                        "generations_completed": completed_generations,
                        "best_id": best["id"] if best else None,
                    }
                )
                write_json_atomic(run_dir / "run.json", run_meta)
                if rate_limited or fatal_early_exit:
                    break
                if STOP_REQUESTED:
                    break
                if generation >= 1000:
                    break

            if (
                best is not None
                and not STOP_REQUESTED
                and not rate_limited
                and not fatal_early_exit
                and args.validation_hours > 0
            ):
                validation = run_validation(
                    run_dir,
                    best,
                    base_configs["default"],
                    args,
                    quote,
                    bot_bin,
                    base_url,
                )
                best["validation"] = validation
                best["promoted"] = bool(validation["promoted"])
                best["updated_at"] = now_iso()
                if best["promoted"]:
                    best["note"] = (
                        "Validado contra default. Promoción manual: copia best-config.json a state/paper/config.json."
                    )
                elif validation["status"] == "rate_limited":
                    best["note"] = "No promocionar: se alcanzó el límite de API durante la validación."
                elif validation["status"] == "insufficient_sample":
                    best["note"] = "No promocionar: muestra insuficiente en la validación."
                else:
                    best["note"] = "No promocionar: no supera al control default."
                write_json_atomic(run_dir / "best.json", best)
                if best["promoted"]:
                    write_json_atomic(run_dir / "best-config.json", best["config"])
                else:
                    remove_file_if_exists(run_dir / "best-config.json")
                run_meta["validation_status"] = validation["status"]
                run_meta["promoted"] = best["promoted"]
                if validation["status"] == "rate_limited":
                    rate_limited = True
            elif best is not None:
                run_meta["validation_status"] = "skipped"
                run_meta["promoted"] = False
                remove_file_if_exists(run_dir / "best-config.json")
                if fatal_early_exit:
                    skipped_note = "Validación no realizada: los candidatos terminaron antes de tiempo."
                elif rate_limited:
                    skipped_note = "Validación no realizada: se alcanzó el límite de API."
                elif STOP_REQUESTED:
                    skipped_note = "Validación no realizada: ejecución detenida."
                else:
                    skipped_note = "Validación desactivada; no se genera best-config.json."
                best["validation"] = None
                best["promoted"] = False
                best["note"] = skipped_note
                best["updated_at"] = now_iso()
                write_json_atomic(run_dir / "best.json", best)

            if STOP_REQUESTED:
                run_meta["status"] = "stopped"
            elif fatal_early_exit:
                run_meta["status"] = "error"
                run_meta["error"] = "todos los candidatos terminaron antes de tiempo; revisa sus logs"
            elif rate_limited:
                run_meta["status"] = "rate_limited"
            elif best is None:
                run_meta["status"] = "insufficient_sample"
            else:
                run_meta["status"] = "finished"
            run_meta["finished_at"] = now_iso()
            run_meta["updated_at"] = now_iso()
            run_meta["best_id"] = best["id"] if best else None
            write_json_atomic(run_dir / "run.json", run_meta)
        except Exception as error:
            run_meta["status"] = "error"
            run_meta["error"] = str(error)
            run_meta["updated_at"] = now_iso()
            write_json_atomic(run_dir / "run.json", run_meta)
            raise
        finally:
            stop_all(ACTIVE_PROCS)
            ACTIVE_PROCS.clear()
            if run_meta.get("status") == "running":
                run_meta["status"] = "stopped"
                run_meta["updated_at"] = now_iso()
                write_json_atomic(run_dir / "run.json", run_meta)
            release_lock(run_dir)

        print("\nResumen del aprendizaje:", flush=True)
        print(f"  Resultados en: {run_dir}")
        if best:
            print(
                f"  Mejor: {best['id']} fitness={best['fitness']:+.2f} retorno={best['return_pct']:+.2f}% "
                f"drawdown={best['max_drawdown_pct']:.2f}% PF={best['profit_factor']:.2f} trades={best['trades']}"
            )
            if best.get("validation"):
                validation = best["validation"]
                print(
                    f"  Validación: {validation['status']} | promocionable: {'sí' if best.get('promoted') else 'no'}"
                )
            if best.get("promoted"):
                print("  Configuración validada: best-config.json (promoción manual).")
            else:
                print("  No se generó best-config.json: no hay validación superada.")
        else:
            print("  No hubo candidatos válidos; revisa los logs de la ejecución.")
        if proxy is not None:
            print(f"  Caché de mercado: {proxy.hits} aciertos, {proxy.misses} llamadas a Bitvavo.")
        print("  La instancia activa del 8787 no se ha tocado; todo queda en learning/ y puertos propios.")
        return 0
    finally:
        if proxy is not None:
            proxy.stop()


if __name__ == "__main__":
    sys.exit(main())
