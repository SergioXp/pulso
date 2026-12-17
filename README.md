<div align="center">
  <img src="docs/screenshots/pulso-logo.png" alt="Logo de Pulso" width="120">
  <h1>Pulso</h1>
  <p><strong>Bot de trading spot en Bitvavo escrito en Rust, con modo papel por defecto, dashboard web local y app macOS nativa.</strong></p>
  <p>
    <a href="https://github.com/SergioXp/pulso/actions/workflows/ci.yml"><img src="https://github.com/SergioXp/pulso/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
    <img src="https://img.shields.io/badge/Rust-stable-orange?style=flat-square&logo=rust&logoColor=white" alt="Rust">
    <img src="https://img.shields.io/badge/modo-paper%20por%20defecto-2ea043?style=flat-square" alt="Modo papel por defecto">
    <a href="LICENSE"><img src="https://img.shields.io/badge/licencia-MIT-blue?style=flat-square" alt="Licencia MIT"></a>
  </p>
</div>

Bot de trading **spot** en Rust para operar pares de **Bitvavo** con datos públicos reales. Funciona en **modo papel** por defecto (wallet y órdenes simuladas) y admite **modo live** con claves privadas para enviar órdenes `MARKET` reales. Incluye un dashboard web local con pausa/reanudación sin matar el proceso, contadores de escaneo, ayuda contextual `(?)` en cada valor de configuración y gestión separada del estado paper/live.

> **Aviso de dinero real.** El modo papel es el predeterminado y no usa claves. Si activas el modo live, el bot enviará órdenes de mercado reales a Bitvavo con tu saldo real. Empieza con importes pequeños y revisa los límites de riesgo. El cambio de modo se aplica al reiniciar y nunca mezcla estado paper con live.

> **Estado del proyecto.** El modo papel es el modo recomendado y está cubierto por pruebas y autoprueba de integración. El modo live está implementado, pero no se ha validado con una cuenta real en este repositorio. El take profit y el trailing los vigila el bot; en live, el stop loss se envía además como orden nativa stopLoss de Bitvavo como respaldo.

## Capturas

Capturas reales del dashboard en modo papel, con datos públicos de Bitvavo y cartera simulada.

![Resumen del dashboard de Pulso](docs/screenshots/dashboard-resumen.png)

| Posiciones | Mercado |
| --- | --- |
| ![Gestión de posiciones](docs/screenshots/dashboard-posiciones.png) | ![Mercado analizado](docs/screenshots/dashboard-mercado.png) |

![Configuración del dashboard](docs/screenshots/dashboard-configuracion.png)

## Inicio rápido

Requisitos: Rust estable y conexión a Internet. Para la autoprueba, `curl` y `python3`. No hace falta base de datos ni claves API para el modo papel.

```bash
cp .env.example .env        # opcional
cargo run --release
```

Abre `http://127.0.0.1:8787` (o la URL real que indique `state/dashboard.json`). El primer escaneo empieza al arrancar. Para detener el bot de forma ordenada usa `Ctrl+C` o `SIGTERM`; para detener solo la operativa usa **Pausar** en el panel.

```bash
cargo build --release
./scripts/smoke-test.sh     # autoprueba aislada en modo papel
```

Para generar la app macOS local:

```bash
./scripts/build-macos-app.sh
open dist/Pulso.app
```

La carpeta `dist/` es un artefacto local y no se versiona.

## Contenido

- [Características principales](#características-principales)
- [Cómo funciona](#cómo-funciona)
- [Modo papel y modo live](#modo-papel-y-modo-live)
- [Dashboard integrado](#dashboard-integrado)
- [Puesta en marcha](#puesta-en-marcha)
- [Backtest histórico y modo aprendizaje](#backtest-histórico-y-modo-aprendizaje)
- [Configuración](#configuración)
- [Archivos de estado y logs](#archivos-de-estado-y-logs)
- [Seguridad y límites](#seguridad-y-límites)
- [Contribuir](#contribuir)
- [Licencia](#licencia)

## Características principales

- **Puerto dinámico y panel más ligero:** si el puerto del dashboard está ocupado por otro programa, el bot prueba los 20 siguientes y escribe la URL real en `state/dashboard.json`; si ya hay otra instancia de Pulso, no arranca una segunda. La app macOS lee ese archivo y reconecta sola. El panel reduce el sondeo a 4 s, espacia la lectura de saldos privados en live (15 s) y evita redibujar gráfica, eventos y métricas sin cambios.
- **Reconciliación live al arrancar y periódica:** en modo live compara las posiciones locales con los saldos reales (disponible + bloqueado en órdenes) y las órdenes abiertas de Bitvavo. Si no coinciden, bloquea compras nuevas, lo registra en el log y muestra un aviso en el panel; las ventas y el cierre manual siguen activos. Intervalo configurable con `RECONCILE_INTERVAL_SECS` (60 s por defecto).
- **Límites de riesgo:** enfriamiento por símbolo tras stop loss (`COOLDOWN_AFTER_STOP_MINUTES`), pérdida diaria máxima (`MAX_DAILY_LOSS_PCT`) y drawdown máximo (`MAX_DRAWDOWN_PCT`). Al superar la pérdida diaria o el drawdown, el bot se pausa automáticamente, bloquea compras y emite `RiskAutoPaused`; se reanuda a mano desde el panel. `0` desactiva cada límite. El control lo ejecuta un agente de riesgo independiente del dashboard, que calcula la cartera a mercado, publica el snapshot que usan los límites de cartera y mide el capital operativo solo por PnL (capital inicial + realizado + abierto neto), sin contar depósitos ni retiradas. Una valoración incompleta no actualiza la curva operativa ni provoca pausas o reanudaciones falsas.
- **Límites de cartera:** exposición total máxima (`MAX_PORTFOLIO_EXPOSURE_PCT`, 80 %), concentración por moneda base (`MAX_BASE_CONCENTRATION_PCT`, 40 %), concentración por cotización (`MAX_QUOTE_CONCENTRATION_PCT`, 80 %) y correlación de rentabilidades (`MAX_CORRELATION`, 0,85, calculada con velas reales y mínimo 20 retornos comunes; si no se puede verificar, la compra se rechaza). `0` desactiva cada límite. El comprador los comprueba antes de ejecutar. Si falta un tipo de cambio o la cartera no se puede valorar, la compra se rechaza: el snapshot marca `valuation_complete = false` y `missing_fx_quotes`, y nunca sustituye una tasa ausente por 1,0.
- **Protección nativa en live:** tras la compra se coloca una orden `stopLoss` de venta en Bitvavo como respaldo; se recrea al subir el trailing y se cancela antes de vender o cerrar. La reconciliación ignora las órdenes de protección propias.
- **Botón de emergencia:** pausa persistente (solo se quita con reanudación manual) y cierre de todas las posiciones abiertas con el flujo de venta manual.
- **Métricas persistentes:** el capital inicial real, el pico y drawdown máximo, el inicio del día y el PnL realizado por cotización se guardan en `state/<modo>/risk.json`. Sobreviven a reinicios y no se reinician con depósitos o retiradas. «PnL de hoy» incluye la variación de posiciones abiertas.
- **Ventas con bid/ask:** las cotizaciones de posiciones usan `/ticker/24h`; el **bid** (precio al que se puede vender) dispara take profit, stop loss, trailing y cierre manual, y el último precio se usa para la marca y el PnL.
- **Backtest histórico (`--backtest`):** descarga velas reales de Bitvavo, simula la estrategia con comisiones y deslizamiento y la compara con mantener el activo (BTC y ETH por defecto).
- **Modo aprendizaje (`scripts/learning.py`):** orquestador en Python sin dependencias que lanza varias instancias aisladas en papel, las puntúa, conserva las mejores y genera mutaciones/cruces para las siguientes generaciones. Ver [`docs/MODO_APRENDIZAJE.md`](docs/MODO_APRENDIZAJE.md).
- **Stops y riesgo visible:** en papel, los stops y objetivos los vigila el bot cada 10 s. En live, el take profit y el trailing los vigila el bot y el stop loss tiene además una orden nativa `stopLoss` en Bitvavo como respaldo; si el bot se apaga, la protección nativa sigue activa, aunque el trailing no se actualiza hasta que el bot vuelve.
- **Pausa y reanudación en caliente:** botón en la barra superior + `POST /api/control`. La pausa detiene scanner, analizador, filtro y comprador (no se abren compras nuevas). El vigilante de ventas **sigue activo** y puede cerrar posiciones abiertas por stop, take profit o trailing. Al reanudar se fuerza un escaneo inmediato sin reiniciar el proceso.
- **Cierre manual de posiciones:** cada tarjeta de posición tiene un botón **Cerrar posición** que pide confirmación y ejecuta una venta a mercado con la misma validación de saldo, mínimos, comisiones y PnL que el vigilante (`POST /api/positions/close`). Funciona también en pausa; en live envía una orden real a Bitvavo.
- **Contadores de escaneo:** Resumen y Mercado muestran cuándo fue el último escaneo y una cuenta atrás en vivo para el siguiente (`last_scan_at`, `next_scan_at`); en pausa indican «En pausa».
- **Ayudas `(?)`:** cada campo editable de Configuración (36), y los campos de uso real, tienen un icono `(?)` con explicación al pasar el ratón y al enfocarlo con teclado.
- **Mercados por exchange con checks:** en **Configuración → Mercados por exchange** se eligen las monedas a operar en cada cotización que permita el exchange (EUR, USDC, etc.). Cada grupo tiene **Todas**, **Ninguna** y checks individuales; **Restaurar por defecto** marca solo la selección inicial de fábrica (USDC sin stablecoins). La selección se guarda por exchange en `state/<modo>/exchanges/<exchange>.json` y se aplica en caliente al siguiente escaneo. Si no existe, se siembra desde `QUOTE_ASSET`/`QUOTE_ASSETS` y las exclusiones legacy `EXCLUDED_BASES`/`EXCLUDED_SYMBOLS`.
- **Multi-cotización:** se pueden operar varias cotizaciones a la vez (por ejemplo EUR y USDC). Cada posición y operación conserva su cotización; el panel convierte el capital y el PnL agregados a la moneda de valoración (`QUOTE_ASSET`) con el par de cambio del exchange. En papel, cada cotización habilitada recibe `PAPER_STARTING_QUOTE` al arrancar.
- **Modo live desde Configuración:** apartado **Uso real (modo live)** para elegir paper/live, guardar API key, API secret y operator ID de Bitvavo y ajustar la comisión estimada live. Las claves se guardan en `state/live/secrets.json` (permisos `0600`), nunca se muestran completas ni se registran en logs. También se pueden pasar por entorno.

## Cómo funciona

```text
API de Bitvavo v2 (públicos: markets, ticker/24h, candles, book;
                    privados en live: balance, order)
                    │
                    ▼
[1] Scanner ──► [2] Analizador ──► [3] Filtro + riesgo ──► [4] Comprador
          ▲ pausa detiene 1-4        │
                                     ▼
             paper: orden MARKET simulada contra el libro real
             live:  orden MARKET real (HMAC-SHA256, operatorId, clientOrderId UUID,
                    polling, cancelación y reconciliación)
[6] Logger ◄── EventBus ◄── [5] Vigilante de ventas ◄── posiciones
     │                         (siempre activo, incluso en pausa)
     ├──► logs/trading-AAAA-MM-DD.jsonl
     └──► Dashboard (127.0.0.1:8787 o siguiente puerto libre) + métricas API + informes de sesión
```

| Agente | Archivo | Qué hace |
| --- | --- | --- |
| **Scanner** | `src/agents/scanner.rs` | Descarga tickers de 24 h, filtra mercados `TRADING` seleccionados en la configuración de mercados del exchange (por cotización y base), descarta volumen bajo o bid/ask inválidos, calcula ranking por liquidez y envía hasta `MAX_CANDIDATES` al analizador. Se salta el escaneo si el bot está en pausa. |
| **Analizador** | `src/agents/analyzer.rs` | Pide velas, descarta la vela en formación y calcula EMA 9/21/50, RSI 14, ATR 14, volumen relativo y momentum. Score 0–100 con motivos. No analiza si el bot está en pausa. |
| **Filtro** | `src/agents/filter.rs` | Aplica umbrales de score, RSI, volumen, ATR, spread, tendencia (bajista bloqueada siempre) y enfriamiento por stop loss. Calcula stop, take profit y cantidad con las reglas reales de Bitvavo. No propone compras en pausa. |
| **Comprador** | `src/agents/buyer.rs` | Revalida límites y saldo, comprueba reconciliación, pausa automática, enfriamiento por símbolo, spread y deslizamiento contra el libro real y ejecuta. En paper simula la orden contra bids/asks; en live envía una orden `MARKET` real a Bitvavo. En pausa rechaza compras nuevas. |
| **Vigilante de ventas** | `src/agents/sell_monitor.rs` | Revisa cada `SELL_CHECK_INTERVAL_SECS` las cotizaciones de las posiciones abiertas. Dispara stop, objetivo y trailing con el **bid**; la marca y el PnL usan el último precio. Sigue funcionando en pausa y registra el enfriamiento tras stop loss. |
| **Reconciliación** | `src/agents/reconcile.rs` | Solo en modo live: compara las posiciones locales con los saldos reales (disponible + bloqueado) y las órdenes abiertas de Bitvavo al arrancar y cada `RECONCILE_INTERVAL_SECS`. Si no coinciden, bloquea compras nuevas y avisa; el vigilante de ventas sigue activo. |
| **Agente de riesgo** | `src/agents/risk_monitor.rs` | Agente independiente del dashboard: calcula la cartera a mercado, publica el snapshot que usan los límites de cartera, mide el capital operativo solo por PnL (capital inicial + realizado + abierto neto, sin depósitos ni retiradas) y aplica la pausa automática por pérdida diaria o drawdown. |
| **Logger** | `src/agents/logger.rs` | Emite eventos a consola y `logs/trading-AAAA-MM-DD.jsonl`. |

## Modo papel y modo live

### Modo papel (por defecto)

- Datos reales de Bitvavo vía `GET` públicos.
- Wallet simulada en `state/paper/paper_wallet.json`, saldo inicial `PAPER_STARTING_QUOTE` (1000) por cada cotización habilitada.
- Compra/venta simulada recorriendo el libro real con VWAP, spread y deslizamiento medidos.
- Comisión simulada `PAPER_FEE_PCT` (0,05 % por lado).
- No usa claves ni endpoints privados.

### Modo live (dinero real)

1. En el panel ve a **Configuración → Uso real (modo live)**.
2. Pega tu **API key**, tu **API secret** y tu **operator ID** de Bitvavo (permisos de lectura y negociación).
3. Elige **Live** y guarda. La sesión actual sigue en su modo; el cambio se aplica **al reiniciar**.
4. Reinicia el bot. Si falta alguna credencial, el arranque en live falla con un mensaje claro.

Alternativa por entorno: `BITVAVO_API_KEY`, `BITVAVO_API_SECRET`, `BITVAVO_OPERATOR_ID` (se usan si no existe `state/live/secrets.json`; el archivo tiene prioridad). El archivo se guarda con permisos `0600`, se muestra solo la clave enmascarada y el secreto nunca se escribe en logs ni en el dashboard.

Detalles de ejecución live:

- Firma HMAC-SHA256 de `timestamp + method + path + query + body` con los headers `Bitvavo-Access-Key`, `Bitvavo-Access-Timestamp`, `Bitvavo-Access-Signature` y `Bitvavo-Access-Window: 10000`.
- Órdenes `POST /v2/order` de tipo `MARKET` con `operatorId`, `clientOrderId` UUID y `responseRequired: true`.
- Si la orden no queda llena, se consulta cada 300 ms (hasta 30 intentos); si sigue abierta se cancela con `DELETE /order`. Si el `POST` falla de forma incierta (red, 5xx, 408 o errorCode 109), se reconcilia por `clientOrderId` antes de reintentar o informar del error.
- Antes de comprar se comprueba el libro real (spread y deslizamiento); un fallo de libro no bloquea las ventas de cierre.
- Las comisiones reales salen de los fills y se normalizan a la moneda cotizada. `LIVE_FEE_PCT` (0,25 % por defecto) es solo una estimación para márgenes y PnL abierto; `state/execution.json` guarda el modo y esa comisión estimada.
- Al arrancar en live se consulta `GET /balance` real; si las claves o permisos no sirven, el bot no arranca. La wallet mostrada es la real.
- **Reconciliación automática:** al arrancar (antes de permitir compras) y cada `RECONCILE_INTERVAL_SECS`, consulta `GET /balance` y `GET /ordersOpen` y compara:
  - cada posición local (cantidad por activo base) con el saldo total real (disponible + en órdenes abiertas);
  - los saldos de activos con mercado `TRADING` en la moneda cotizada que no tienen posición local (ignora activos excluidos en la configuración, polvo por debajo del mínimo del par y activos sin mercado en esa cotización);
  - cualquier orden abierta en la cuenta.
  Si hay diferencias, bloquea solo las compras nuevas, mantiene ventas y cierre manual, lo registra con nivel aviso/error y muestra un aviso visible en el panel. La primera comprobación bloquea por defecto hasta terminar. Los importes con tolerancia mínima de redondeo no cuentan como descuadre.
- El estado live es independiente: `state/live/` (posiciones, config, analytics, informes). Nunca se mezcla con `state/paper/`. Al volver a paper se retoma el estado paper anterior.

### Cambiar de modo y archivos

- `state/execution.json` guarda `trading_mode` y `live_fee_pct`. Tiene prioridad sobre `TRADING_MODE` y `LIVE_FEE_PCT` del entorno para el arranque.
- La estrategia editable se guarda por modo: `state/paper/config.json` o `state/live/config.json`.
- Cambiar de modo **no** se aplica en caliente: siempre requiere reiniciar. El panel muestra el modo activo y el modo guardado pendiente.
- Al activar live desde paper, la estrategia editable actual sigue siendo la de paper hasta que edites la de live tras reiniciar.
- `state/live/secrets.json` contiene las credenciales privadas. Protégelo; no lo subas a ningún repositorio.

## Qué es real y qué es simulado

| Pieza | Modo papel | Modo live |
| --- | --- | --- |
| Datos de mercado | Reales (`GET` públicos) | Reales (`GET` públicos) |
| Símbolos y precisión | Reales (`/markets`) | Reales (`/markets`) |
| Saldos | Simulados (`state/paper/paper_wallet.json`) | Reales (`GET /balance`) |
| Ejecución | Simulada contra el libro real (VWAP) | Órdenes `MARKET` reales en Bitvavo |
| Comisiones | Simuladas (`PAPER_FEE_PCT`) | Reales de los fills (`LIVE_FEE_PCT` solo estima) |
| Posiciones e histórico | `state/paper/` | `state/live/` |
| Claves privadas | No se usan | `state/live/secrets.json` o `BITVAVO_*` |
| Latencia API | Real, cada llamada HTTP | Real, pública y privada |

**Límites:** en papel la orden usa una foto del libro y asume ejecución inmediata. En live el exchange puede ejecutar parcialmente, tardar o rechazar; el bot consulta, cancela y reconcilia, pero el precio y la comisión finales dependen de Bitvavo. **En live, el stop loss se envía como orden nativa `stopLoss` de Bitvavo como respaldo; el take profit y el trailing los vigila el bot cada 10 s.** Si el bot se apaga, la orden nativa sigue protegiendo la posición, pero el trailing y el take profit no se actualizan y el stop nativo puede quedar en un nivel anterior; en modo papel no hay stops nativos y, si el bot se apaga, la pérdida puede superar el nivel previsto. Esto es una herramienta técnica, no asesoramiento financiero.

## Dashboard integrado

Al arrancar se levanta un servidor local en `http://127.0.0.1:8787` (configurable). Si el puerto está ocupado por otro programa, prueba los 20 siguientes; si ya hay otra instancia de Pulso, no arranca una segunda. La URL real se escribe en `state/dashboard.json` y se borra al apagar. Cada 4 s actualiza los datos; la cuenta atrás de escaneo se refresca cada segundo. La app macOS (`macos/main.swift`, `scripts/build-macos-app.sh` → `dist/Pulso.app`) lee `state/dashboard.json`, abre la URL real y reintenta la conexión si el bot cambia de puerto.

- **Resumen:** capital, saldo, posiciones, PnL, KPIs, curva de capital, rendimiento y posiciones abiertas. Incluye estado activo/en pausa, último escaneo, próximo escaneo con cuenta atrás, estado de la reconciliación live, pausa automática por riesgo y botón de emergencia en la barra superior.
- **Posiciones:** tarjetas con recuadros separados de mercado, entrada y objetivo; barra de posición entre stop y objetivo; avance desde la entrada hasta el objetivo; trailing, comisiones, PnL, motivos, enlace **Ver cotización ↗** a la página del par en Bitvavo y botón **Cerrar posición** para cerrar manualmente; wallet (simulada o real según modo).
- **Mercado:** tarjetas con último escaneo, próximo escaneo, tickers, elegibles/candidatos y universo analizado; tabla detallada con indicadores, columna **Liquidez** (ranking scanner 0–1, 60 % volumen 24 h + 40 % calidad de spread) y decisión del filtro.
- **Operaciones:** histórico cerrado con desglose, exportación CSV y trazabilidad.
- **Latencia API:** métricas reales por endpoint y últimas llamadas (incluye llamadas privadas en live).
- **Registro:** eventos filtrables por nivel, agente y texto.
- **Configuración:** **Uso real (modo live)** (modo, claves, operator ID, comisión estimada), perfiles y edición de los 36 campos con ayuda `(?)`, nota sobre activos base/símbolos excluidos y moneda cotizada, datos de solo lectura y reglas de `/markets`.
- **Ayuda:** guía integrada actualizada (pausa, modos, live, cotizaciones, exclusiones, archivos y FAQ).

Si la reconciliación live detecta un descuadre, aparece un aviso encima del contenido y el estado de sesión muestra «Compras bloqueadas» con el detalle. El snapshot incluye el objeto `reconciliation` (`enabled`, `blocked`, `checked_at`, `issues`, contadores) y `risk` (`auto_pause_reason`, `auto_pause_kind`, `active_cooldowns`).

Botones de la barra superior: **Pausar / Reanudar**, **Emergencia** (pausa persistente y cierre de todas las posiciones abiertas, con confirmación), ayuda `?`, actualizar ahora, tema claro/oscuro y exportar snapshot JSON.

Endpoints HTTP: `GET /`, `/styles.css`, `/app.js`, `/favicon.svg`, `/api/health`, `/api/dashboard`; `POST /api/config`, `/api/control`, `/api/execution`, `/api/positions/close` y `/api/emergency`. Los `POST` exigen `Content-Type: application/json` y responden `415` si falta. El dashboard no tiene autenticación: por defecto escucha solo en `127.0.0.1`; cuando el bind es loopback valida `Host` y `Origin`, aplica CSP misma-origen, `X-Frame-Options: DENY`, `Permissions-Policy`, `Cross-Origin-Resource-Policy: same-origin` y un timeout total de petición de 10 s. No lo expongas a redes no confiables.

- `POST /api/control`: `{"paused": true|false}`. Devuelve estado y posiciones abiertas.
- `POST /api/execution`: `{"mode":"paper"|"live","api_key":"...","api_secret":"...","operator_id":123,"live_fee_pct":0.25}`. Las claves vacías u omitidas conservan las guardadas; para activar live deben existir credenciales completas. Devuelve la configuración sin secretos.
- `POST /api/positions/close`: `{"symbol":"BTC-USDC"}`. Cierra la posición abierta a mercado y devuelve `symbol`, `quantity_sold`, `exit_price`, `net_pnl_quote` y `net_pnl_pct`. Responde `404` si no existe la posición y `409` si no se pudo vender (saldo, mínimos o exchange).
- `POST /api/emergency`: `{"action":"close_all"|"pause"}`. Activa una pausa de emergencia persistente que solo se quita con `POST /api/control {"paused":false}`; con `close_all` cierra todas las posiciones abiertas con el flujo manual y devuelve `closed` y `failed`.
- `POST /api/config`: `{"preset":"default"|"low_risk"|"high_risk"}` o `{"values":{...}}`.

## Puesta en marcha

Requisitos: Rust estable reciente, conexión a Internet y `curl`/`python3` solo para la autoprueba. No hay base de datos.

```bash
cp .env.example .env   # opcional
cargo run --release
```

Abre la URL que indique la consola o `state/dashboard.json` (por defecto `http://127.0.0.1:8787`). El primer escaneo ocurre al arrancar. Para parar de forma ordenada pulsa `Ctrl+C` o envía `SIGTERM`; para detener solo la operativa usa **Pausar** en el panel.

Comprobaciones:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
./scripts/smoke-test.sh
```

El smoke test usa un directorio temporal y un puerto libre (no toca `state/`, `logs/` ni el 8787), verifica compras/ventas en papel, dashboard, `state/dashboard.json`, validación de `Host`/`Origin`, pausa/reanudación, configuración, apagado con `SIGINT`/`SIGTERM` y rechazo de live sin credenciales, y borra todo al terminar. No envía órdenes reales.

## Backtest histórico y modo aprendizaje

### Backtest (`--backtest`)

Descarga velas históricas reales de Bitvavo (públicas, sin claves; último tramo de hasta 1000 velas) y simula la estrategia con la misma lógica de indicadores, score, filtros, stop, objetivo, trailing y enfriamiento. Aplica comisión, deslizamiento base, mitad del spread y un impacto adicional por participación en el volumen de la vela. Genera dos vistas:

- **Por símbolo:** una posición por símbolo a la vez, comparada con **mantener** ese activo (también con costes).
- **Cartera multi-posición:** todos los símbolos comparten caja y respetan `MAX_OPEN_POSITIONS` y `MAX_NEW_POSITIONS_PER_SCAN`; incluye curva de capital, exposición media y posiciones concurrentes máximas.
- **Holdout fuera de muestra:** separa el tramo final (30 % por defecto), calcula los indicadores con el histórico previo y solo permite entradas desde el corte, en ambos modos.

```bash
./target/release/trading-crypto-bot --backtest
./target/release/trading-crypto-bot --backtest --symbols BTC-EUR,ETH-EUR,SOL-EUR --interval 1h --candles 1000 --fee 0.05 --slippage 0.10 --spread 0.10 --holdout-pct 30
./target/release/trading-crypto-bot --backtest --json
```

- Flags: `--symbols` (lista separada por comas; por defecto `BTC-<QUOTE>,ETH-<QUOTE>`), `--interval` (por defecto el de la configuración, `1h`), `--candles` (60–1000, por defecto 1000), `--fee` (% por lado; por defecto la comisión del modo activo), `--slippage` (% por lado; por defecto 0,10 %), `--spread` (% del punto medio; por defecto 0,10 %), `--holdout-pct` (porcentaje final fuera de muestra; 30 por defecto, 0 lo desactiva) y `--json` (imprime `{symbols, portfolio}` con curvas y holdout).
- Usa la configuración editable guardada si existe (incluidos los perfiles y límites de riesgo).
- Limitaciones: el backtest no modela pausas por pérdida diaria/drawdown ni los límites de cartera por concentración o correlación; el tramo depende de lo que sirva Bitvavo y un backtest positivo no garantiza resultados futuros.
- Validación de la estrategia en papel: deja el bot funcionando varias semanas y compara el rendimiento del panel contra mantener BTC o ETH; el backtest sirve como primera criba, no como prueba definitiva.

### Modo aprendizaje (varias instancias en papel)

`scripts/learning.py` (Python 3, solo librería estándar) abre varias instancias aisladas del bot en **modo papel**, con `STATE_DIR`, `LOG_DIR` y puerto propios, sin claves live. Cada generación se evalúa durante una ventana o hasta alcanzar `--target-trades` cierres, se para con `SIGINT`, se leen `analytics.json` y `session-latest.json`, se calcula `fitness = retorno_neto_pct − 0,5 × drawdown_máx_pct + 0,25 × min(profit_factor, 3)` con penalización por pocas operaciones y errores, y se generan mutaciones/cruces de las mejores para la siguiente generación. Un candidato solo es válido con al menos `--min-trades` operaciones cerradas y sin errores de API; si no hay muestra suficiente, la ejecución termina como `insufficient_sample` y no se guarda `best-config.json`. Al final, el mejor se valida contra el control `default` en una ventana nueva; solo se marca como promocionable si gana con muestra suficiente.

```bash
# Ensayo sin lanzar procesos ni escribir archivos
python3 scripts/learning.py --dry-run --instances 4 --quote EUR

# Noche completa (ejemplo: 8 h, 4 instancias, ventanas de 2 h)
python3 scripts/learning.py --hours 8 --instances 4 --generation-hours 2 --quote USDC

# En primer plano o con nohup si cierras la terminal
mkdir -p learning && nohup python3 scripts/learning.py --hours 8 --instances 4 --generation-hours 2 > learning/noche.log 2>&1 &

# Reanudar una ejecución detenida o caída (usa --run-dir o la última sin terminar)
python3 scripts/learning.py --resume --run-dir learning/run-AAAAMMDD-HHMMSS
```

- Opciones: `--hours`, `--instances` (1–8; recomendado 4), `--generation-hours`, `--validation-hours` (1 h por defecto; 0 la desactiva), `--base-port` (8790 por defecto; no toca el 8787), `--quote` (`USDC` o `EUR`), `--min-trades` (10 por defecto), `--target-trades` (10 por defecto; 0 lo desactiva), `--min-rate-limit` (20 por defecto; aborta si quedan 20 llamadas o menos, o menos del 5 % del límite), `--cache-ttl` (5 s por defecto; proxy local que comparte las respuestas públicas entre candidatos), `--resume`, `--seed`, `--run-dir`, `--bot-bin` y `--dry-run`. Requiere el binario compilado (`cargo build --release`).
- El **control `default`** se incluye en cada generación para comparar en la misma ventana; los perfiles `low` y `high` arrancan la primera población. En las generaciones siguientes se muta un bloque por vez (filtro, riesgo o salidas) para reducir el espacio de búsqueda. `Ctrl+C` detiene los hijos y cierra la generación de forma ordenada; si un hijo no responde en 30 s se envía `SIGKILL`.
- Resultados en `learning/run-AAAAMMDD-HHMMSS/`: `run.json`, `lineage.jsonl`, `history.jsonl`, `best.json` y, solo si supera la validación, `best-config.json`; por candidato `config.json`, `state/paper/...` y `logs/bot.log`. Cada candidato guarda una curva de capital reducida (`equity_curve` con retorno acumulado) en `lineage.jsonl`, `best.json` y resúmenes de validación; el panel **Aprendizaje** dibuja la comparación del mejor candidato frente al control default de su generación y una curva por candidato al desplegarlo. `learning/` está ignorado por git.
- La promoción es manual: solo si `best.json` queda como promocionable se genera `best-config.json`; revísalo y cópialo a `state/paper/config.json` antes de arrancar, o aplícalo desde Configuración. El script no toca la instancia activa ni `state/paper/` del bot principal.
- Para no saturar la API pública de Bitvavo usa `--instances 4` y ventanas largas. Revisa los logs de `learning/.../cand-*/logs/bot.log` si un candidato termina antes de tiempo; el panel **Aprendizaje** muestra el estado de la muestra y de la validación.

## Configuración

Todas las variables están en `.env.example`. Las variables de entorno del sistema tienen prioridad sobre `.env`, salvo los campos editables guardados en `state/<modo>/config.json` y la selección de modo en `state/execution.json`.

### Perfiles y edición en caliente

- **Perfiles:** «Mínimo riesgo», «Por defecto» y «Alto riesgo» aplican los 36 campos completos.
- **Guardar/Descartar:** los cambios sin guardar sobreviven al auto-refresco. El backend valida rangos, mínimos ≤ máximos, intervalos de velas y coherencia de riesgo.
- **Persistencia:** escritura atómica en `state/paper/config.json` o `state/live/config.json` según el modo activo.
- **Aplicación:** afecta a nuevos escaneos, compras, ventas y latidos; las posiciones abiertas conservan sus niveles.

| Perfil | Score | RSI | Vol. rel. | ATR % | Spread máx. | Desliz. máx. | Uptrend | Pos. máx. | Compras/escaneo | Riesgo/op. | Pos. máx. % | Stop máx. | Trailing | Equilibrio | Vol. mín. | Candidatos | Buffer |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **Mínimo riesgo** | 75 | 50–65 | ×1,3 | 0,8–4,0 | 0,30 % | 0,25 % | Sí | 2 | 1 | 0,4 % | 10 % | 4 % | 1,5 % | 0,5R | 25.000 | 8 | 1,0 % |
| **Por defecto** | 65 | 45–70 | ×1,0 | 0,5–6,0 | 0,50 % | 0,40 % | Sí | 3 | 1 | 1,0 % | 25 % | 6 % | 2,0 % | 1,0R | 10.000 | 20 | 0,5 % |
| **Alto riesgo** | 55 | 40–75 | ×0,8 | 0,4–8,0 | 1,00 % | 0,80 % | No (bajista bloqueada) | 5 | 2 | 2,0 % | 40 % | 8 % | 2,5 % | 1,0R | 5.000 | 25 | 1,0 % |

| Perfil | Enfriamiento tras stop | Pérdida diaria máxima | Drawdown máximo |
| --- | --- | --- | --- |
| **Mínimo riesgo** | 120 min | 1,5 % | 6 % |
| **Por defecto** | 60 min | 3 % | 10 % |
| **Alto riesgo** | 30 min | 6 % | 20 % |

| Perfil | Exposición total máx. | Concentración base máx. | Concentración cotización máx. | Correlación máx. |
| --- | --- | --- | --- | --- |
| **Mínimo riesgo** | 50 % | 25 % | 50 % | 0,75 |
| **Por defecto** | 80 % | 40 % | 80 % | 0,85 |
| **Alto riesgo** | 100 % | 60 % | 100 % | 0,95 |

`0` en cualquiera de los límites lo desactiva. La pausa automática por pérdida diaria o drawdown la aplica un agente de riesgo independiente del dashboard: calcula la cartera con saldos, marcas y cambios propios, bloquea compras, emite `RiskAutoPaused` y deja el bot en pausa hasta que pulses **Reanudar** (si la condición sigue superada, se volverá a pausar). La pausa del botón de emergencia es persistente y solo se quita con reanudación manual. Los límites de cartera (exposición, concentración por base y cotización y correlación) se comprueban en el comprador antes de cada compra; la correlación usa 60 velas reales y al menos 20 retornos comunes, y si no se puede verificar se rechaza la compra.

### Variables principales

| Variable | Por defecto | Significado |
| --- | --- | --- |
| `TRADING_MODE` | `paper` | `paper` o `live`. Si existe `state/execution.json`, su modo guardado manda. |
| `QUOTE_ASSET` | `USDC` | Moneda de valoración de las métricas y cotización principal. La selección de mercados se edita en caliente desde el panel. |
| `QUOTE_ASSETS` | `QUOTE_ASSET` | Cotizaciones habilitadas al sembrar la selección inicial (separadas por coma, p. ej. `EUR,USDC`). |
| `LIVE_FEE_PCT` | `0.25` | Comisión estimada por lado en live (0–5 %). Las comisiones reales salen de los fills. |
| `BITVAVO_API_KEY` / `BITVAVO_API_SECRET` / `BITVAVO_OPERATOR_ID` | vacío | Credenciales live alternativas a `state/live/secrets.json`. |
| `BITVAVO_BASE_URL` | `https://api.bitvavo.com/v2` | Base de la API de Bitvavo. |
| `DASHBOARD_HOST` / `DASHBOARD_PORT` | `127.0.0.1` / `8787` | Dirección y puerto del dashboard. `0` elige un puerto libre; si está ocupado prueba los 20 siguientes y escribe la URL real en `state/dashboard.json`. |
| `STATE_DIR` / `LOG_DIR` | `state` / `logs` | Carpetas de estado y logs. |
| `SCAN_INTERVAL_SECS` | `300` | Cada cuántos segundos escanea (en pausa no escanea). |
| `SELL_CHECK_INTERVAL_SECS` | `10` | Cada cuántos segundos vigila las posiciones abiertas (también en pausa). |
| `HEARTBEAT_INTERVAL_SECS` | `60` | Cada cuántos segundos emite el latido. |
| `RECONCILE_INTERVAL_SECS` | `60` | Solo live: cada cuántos segundos compara posiciones locales con saldos y órdenes abiertas de Bitvavo. |
| `MIN_QUOTE_VOLUME` | `10000` | Volumen mínimo 24 h en la moneda cotizada. |
| `MAX_CANDIDATES` | `20` | Máximo de pares que pasan al analizador por escaneo. |
| `EXCLUDED_BASES` / `EXCLUDED_SYMBOLS` | stablecoins/fiat / vacío | Legacy: solo se usan para sembrar la selección inicial si aún no existe `state/<modo>/exchanges/<exchange>.json`. Después se edita con checks en el panel. |
| `ANALYSIS_INTERVAL` / `ANALYSIS_CANDLES` | `1h` / `100` | Temporalidad y velas del análisis (60–999 velas cerradas; máximo 999 porque la última vela está en formación). |
| `MIN_SCORE` | `65` | Score técnico mínimo (0–100). |
| `MIN_RSI` / `MAX_RSI` | `45` / `70` | Rango de RSI permitido. |
| `MIN_VOLUME_RATIO` | `1.0` | Volumen reciente frente a la media anterior. |
| `MIN_ATR_PCT` / `MAX_ATR_PCT` | `0.5` / `6.0` | Rango de volatilidad permitido. |
| `MAX_SPREAD_PCT` | `0.5` | Spread máximo de entrada; se revalida contra el libro real. |
| `MAX_SLIPPAGE_PCT` | `0.4` | Deslizamiento máximo de compra; no bloquea ventas. |
| `REQUIRE_UPTREND` | `true` | `true` exige alcista; `false` permite alcista o neutral. Bajista siempre bloqueada. |
| `MAX_OPEN_POSITIONS` | `3` | Máximo de posiciones abiertas. |
| `MAX_NEW_POSITIONS_PER_SCAN` | `1` | Máximo de compras nuevas por escaneo. |
| `RISK_PER_TRADE_PCT` | `1.0` | Techo nominal de riesgo por operación; debe cumplir `≤ MAX_POSITION_PCT × MAX_STOP_PCT / 100`. |
| `MAX_POSITION_PCT` | `25.0` | Tamaño máximo de una posición respecto al saldo. |
| `MIN_ORDER_QUOTE` | `10.0` | Nocional mínimo de compra (además del mínimo de Bitvavo). No bloquea ventas. |
| `BUY_BUFFER_PCT` | `0.5` | Margen extra de saldo para comisión y deslizamiento. |
| `STOP_ATR_MULTIPLIER` | `2.0` | Distancia al stop = ATR % × multiplicador. |
| `MIN_STOP_PCT` / `MAX_STOP_PCT` | `1.5` / `6.0` | Límites de distancia al stop. |
| `RISK_REWARD_RATIO` | `2.0` | Take profit = distancia al stop × ratio. |
| `TRAILING_STOP_PCT` | `2.0` | Trailing desde el máximo favorable; `0` lo desactiva. |
| `BREAKEVEN_AT_R` | `1.0` | Múltiplo de R que activa el trailing y protege la entrada. |
| `COOLDOWN_AFTER_STOP_MINUTES` | `60` | Minutos que no se recompra un símbolo tras cerrar por stop loss; `0` lo desactiva. |
| `MAX_DAILY_LOSS_PCT` | `3.0` | Pérdida diaria máxima del capital operativo (incluye posiciones abiertas y no cuenta depósitos ni retiradas); al superarla se pausa el bot; `0` lo desactiva. |
| `MAX_DRAWDOWN_PCT` | `10.0` | Drawdown máximo desde el pico histórico del capital operativo (sin depósitos ni retiradas); persistente entre reinicios; `0` lo desactiva. |
| `PAPER_STARTING_QUOTE` | `1000` | Saldo inicial simulado en modo papel. |
| `PAPER_FEE_PCT` | `0.05` | Comisión simulada por lado. |
| `RUST_LOG` | `info` | Nivel de logs internos. |

## Archivos de estado y logs

```text
state/
  execution.json            # modo guardado (paper/live) y comisión estimada live
  dashboard.json            # URL, host, puerto y PID del dashboard activo (se borra al apagar)
  paper/
    config.json             # 36 campos editables
    risk.json               # capital inicial, pico, drawdown, inicio del día, PnL realizado, enfriamientos y pausa automática
    positions.json          # posiciones abiertas
    paper_wallet.json       # saldos simulados
    analytics.json          # operaciones cerradas + curva de capital
    reports/
      api_metrics.json
      session-sess-AAAAMMDD-HHMMSS.json
      session-latest.json
  live/
    secrets.json            # API key, API secret y operator ID (permisos 0600)
    config.json             # estrategia editable de live
    positions.json
    analytics.json
    reports/...
logs/
  trading-AAAA-MM-DD.jsonl  # un evento JSON por línea
```

- Las posiciones, la wallet, la configuración y `execution.json` se escriben de forma atómica (temporal + renombrado).
- `analytics.json` se guarda al cerrar una operación, cada 15 s y al apagar; los informes de sesión incluyen el snapshot completo.
- El JSONL diario incluye todos los eventos; `position_marked` se limita a una marca por símbolo cada 60 s.
- `state/` y `logs/` están ignorados por git.

## Seguridad y límites

- **Modo papel por defecto:** no hay claves en el proyecto ni en `.env.example`; `.env` está ignorado por git.
- **Claves live:** se guardan en `state/live/secrets.json` con permisos `0600` o se leen del entorno. Nunca se muestran completas en el panel ni se registran en logs o eventos. Aun así, están en disco local en texto claro con permisos de archivo: protege tu usuario y no copies esa carpeta.
- **Dashboard sin autenticación:** escucha en `127.0.0.1` por defecto. Cualquiera con acceso a esa interfaz puede pausar el bot, cambiar configuración o guardar claves live; no lo expongas a redes no confiables. Los `POST` exigen `Content-Type: application/json`; en loopback se validan `Host` y `Origin`, con CSP misma-origen, `X-Frame-Options: DENY`, `Permissions-Policy`, `Cross-Origin-Resource-Policy: same-origin` y timeout de petición de 10 s.
- **Protección de las posiciones:** en papel los stops son niveles vigilados por el bot (no hay órdenes nativas). En live el stop loss se envía además a Bitvavo como orden nativa `stopLoss`, que sigue protegiendo la posición si el proceso se apaga; el take profit y el trailing los sigue gestionando el bot, y la orden nativa se cancela y recrea cuando sube el stop por trailing. Si el bot está en pausa, las posiciones abiertas se siguen vigilando. Sin conexión a internet o con el exchange caído, el take profit y el trailing no se ejecutan.
- **Reconciliación live:** bloquea compras si las posiciones locales no coinciden con saldos y órdenes abiertas de Bitvavo, pero no corrige ni vende automáticamente esas diferencias. Revisa la cuenta y ajusta el estado antes de reanudar compras.
- **Límites de liquidez:** el libro se consulta una vez por orden; en live las ejecuciones pueden ser parciales y el bot intenta cancelar y reconciliar.
- **Riesgo:** herramienta técnica, no asesoramiento financiero. Los resultados pasados o simulados no garantizan resultados futuros.

## Dónde personalizar

- Indicadores y puntuación: `src/indicators.rs`, `src/agents/analyzer.rs`.
- Scanner, filtro, comprador, reconciliación y agente de riesgo: `src/agents/{scanner,filter,buyer,sell_monitor,reconcile,risk_monitor}.rs`.
- Brokers: `src/exchange/paper.rs` y `src/exchange/live.rs` (Bitvavo privado).
- Pausa: `src/control.rs`.
- Dashboard y UI: `src/dashboard/mod.rs` y `src/dashboard/assets/`.
- Configuración, credenciales y perfiles: `src/config.rs`.
- Backtest histórico: `src/backtest.rs` y `--backtest` en `src/main.rs`.
- Orquestador del modo aprendizaje (solo papel): `scripts/learning.py`; diseño y uso en [`docs/MODO_APRENDIZAJE.md`](docs/MODO_APRENDIZAJE.md).

## Contribuir

Las contribuciones son bienvenidas. Lee [CONTRIBUTING.md](CONTRIBUTING.md) antes de abrir un pull request. Para reportar una vulnerabilidad, sigue [SECURITY.md](SECURITY.md).

## Licencia

Distribuido bajo la licencia MIT. Consulta [LICENSE](LICENSE).

## Descargo de responsabilidad

Pulso es una herramienta técnica y educativa, no asesoramiento financiero. Los resultados pasados, simulados o de backtest no garantizan resultados futuros. Opera en modo live solo con dinero que puedas permitirte perder y revisa siempre la configuración de riesgo.
