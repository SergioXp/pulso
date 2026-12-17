# Estudio: modo aprendizaje con varias instancias

Estado: **implementado en `scripts/learning.py`** (fases 1, 2 y 3). Este documento
describe cómo funciona el modo «aprendizaje» sin mezclarlo con la instancia
principal. El bot ya admite modo live, pero el modo aprendizaje sigue siendo
**solo papel**: no usa claves ni órdenes reales y cada candidato se aísla en su
propio `STATE_DIR` (sin `execution.json` en live) y `LOG_DIR`.

## Uso actual

```bash
# Ensayo sin procesos ni archivos
python3 scripts/learning.py --dry-run --instances 4 --quote EUR

# Noche: 8 h, 4 instancias, ventana de 2 h (puertos 8790+)
# EUR tiene ~418 mercados en Bitvavo y los exploradores permisivos entran con más facilidad.
python3 scripts/learning.py --hours 8 --instances 4 --generation-hours 2 --quote EUR

# En segundo plano
mkdir -p learning && nohup python3 scripts/learning.py --hours 8 --instances 4 --generation-hours 2 > learning/noche.log 2>&1 &

# Reanudar una ejecución detenida o caída
python3 scripts/learning.py --resume --run-dir learning/run-AAAA...
```

Requiere el binario compilado (`cargo build --release`; el script busca
`target/release/trading-crypto-bot`, o `--bot-bin`). El orquestador usa los perfiles
reales del binario con `--print-preset-config default|low|high`, normaliza las
mutaciones a límites seguros y escribe `state/paper/config.json` en cada candidato.
Cada proceso hijo recibe `TRADING_MODE=paper`, `STATE_DIR`, `LOG_DIR`,
`DASHBOARD_HOST=127.0.0.1`, `DASHBOARD_PORT` propio, `QUOTE_ASSET`,
`PAPER_STARTING_QUOTE=1000` y `BITVAVO_BASE_URL` (el proxy local si la caché está
activa). Se borran las claves `BITVAVO_*` sensibles del entorno.

El script incluye el control `default` en cada generación, arranca la primera
población con `default`, exploradores permisivos, `high` y `low`, y en las
siguientes añade un explorador permisivo nuevo además de mutaciones y cruces de
las élites. Las mutaciones se centran en un bloque por generación (filtro, riesgo
o salidas) para reducir el espacio de búsqueda. Los exploradores relajan score,
RSI, volumen, ATR, spread y deslizamiento y permiten tendencia neutral
(`require_uptrend=false`); la tendencia bajista sigue bloqueada por el filtro. La
selección de mercados de cada candidato se siembra desde `QUOTE_ASSET` (por
ejemplo `EUR`) en su propio `STATE_DIR`.

Cada ventana se para con `SIGINT` al llegar a `--target-trades` cierres o al
agotar el tiempo, espera el apagado ordenado y usa `SIGKILL` solo si un hijo no
termina en 30 s. Lee `analytics.json`, `reports/session-latest.json` y `risk.json`;
calcula el fitness, exige `--min-trades` cierres sin errores de API para considerar
válido un candidato y elige élites solo entre los válidos. Si ningún candidato
llega al mínimo, la ejecución termina como `insufficient_sample` y no se guarda
`best-config.json`. Al final ejecuta una validación contra `default` en una ventana
nueva; el mejor solo queda como promocionable si gana con muestra suficiente.

El proxy local de mercado (`--cache-ttl`) comparte las respuestas públicas de
Bitvavo entre candidatos para reducir llamadas y alinear la misma foto de mercado.
El orquestador vigila las cabeceras de límite de API y aborta la generación si
quedan pocas llamadas. `--resume` continúa una ejecución detenida o caída usando
`run.lock` para no pisar un proceso vivo. El panel **Aprendizaje** muestra el estado
de cada generación, la muestra mínima y el resultado de la validación.

## Qué pide el modo aprendizaje

Abrir varias instancias con configuraciones distintas, dejarlas operar un tiempo,
medirlas, eliminar las peores, conservar las mejores y generar nuevas variantes a
partir de lo aprendido. El objetivo es encontrar combinaciones de estrategia,
análisis, filtro y riesgo que funcionen mejor que los perfiles fijos, siempre en
papel y sin claves.

## Lo que ya sirve de base

El bot actual ya tiene casi todas las piezas necesarias:

- **Aislamiento por variables de entorno**: `STATE_DIR`, `LOG_DIR` y
  `DASHBOARD_PORT` permiten ejecutar varias copias sin compartir wallet,
  posiciones, analytics, logs ni panel.
- **Configuración en caliente**: los 32 campos editables se guardan en
  `state/paper/config.json` (en una instancia en modo papel) y se aplican al
  arrancar. Un orquestador puede escribir ese archivo antes de lanzar cada
  instancia, sin tocar el código del bot; cada `STATE_DIR` nuevo no tiene
  `execution.json` y usa papel por defecto.
- **Perfiles validados**: `default`, `low_risk` y `high_risk` están definidos en
  Rust (`src/config.rs`) y pasan la misma validación que la edición manual.
- **Resultados comparables**: cada instancia genera `analytics.json`,
  `reports/session-latest.json`, `reports/api_metrics.json` y el JSONL de eventos.
  De ahí salen PnL neto, drawdown, profit factor, número de operaciones,
  comisiones, exposición y errores de API.
- **Ejecución realista en papel**: las compras y ventas recorren el libro real de
  Bitvavo y cobran comisión y deslizamiento. No se aprende sobre precios
  inventados.

## Arquitectura propuesta

No conviene meter el bucle evolutivo dentro del binario que opera. Se propone un
**orquestador separado** que lanza procesos hijos del bot actual:

```text
trading-crypto-lab (orquestador)
  ├── genera población inicial
  ├── lanza N instancias aisladas
  │     ├── learning/run-.../gen-000/cand-00/state/paper/config.json
  │     ├── learning/run-.../gen-000/cand-00/logs/
  │     └── puerto 8800 + índice
  ├── espera la ventana de evaluación
  ├── detiene con SIGINT (apagado ordenado)
  ├── lee analytics.json y session-latest.json
  ├── puntúa, elimina peores y genera la siguiente generación
  └── guarda lineage.jsonl, history.jsonl y best.json
```

Cada candidato es una instancia normal del bot, no una versión especial. Así el
modo aprendizaje no añade riesgo al código de trading y se puede parar sin dejar
procesos huérfanos.

### Estructura de datos

```text
learning/
  run-20261215-180000/
    run.json                 # parámetros del experimento y estado
    lineage.jsonl            # una línea por candidato y generación
    history.jsonl            # métricas de cada evaluación
    best.json                # mejor configuración validada
    gen-000/
      cand-00/
        config.json          # RuntimeConfig enviado al bot
        state/paper/...      # salidas aisladas
        logs/...
      cand-01/...
```

`learning/` debe estar en `.gitignore`; los resultados son datos locales, no
código.

## Ciclo de una generación

1. **Población inicial** (N = 4–8 por defecto):
   - el perfil `default` como control obligatorio;
   - `low_risk` y `high_risk` como puntos de partida;
   - el resto, variantes aleatorias dentro de límites seguros.
2. **Lanzamiento**: escribir `config.json` en el directorio de cada candidato y
   arrancar el binario con `STATE_DIR`, `LOG_DIR`, `DASHBOARD_PORT` y
   `PAPER_STARTING_QUOTE` propios. Misma moneda, misma comisión y misma ventana de
   mercado para todos; así la comparación es justa.
3. **Ventana de evaluación** (`T`, configurable): por ejemplo 6–24 h. Debe incluir
   suficientes operaciones; si un candidato termina con menos de `MIN_TRADES`
   (por ejemplo 5–10 cierres), se marca como no válido y no se promociona.
4. **Parada ordenada**: `SIGINT` a cada proceso, esperar el volcado de
   `analytics.json` y `session-latest.json`, y comprobar que no quedan procesos.
5. **Métricas**: PnL neto, retorno %, drawdown máximo, profit factor, número de
   operaciones, comisiones, exposición media, errores de API y tiempo operativo.
6. **Puntuación**: una función robusta, no solo PnL. Propuesta inicial:
   `fitness = retorno_neto_pct − 0.5 × drawdown_max_pct + 0.25 × min(profit_factor, 3)`,
   con penalización si `trades < MIN_TRADES` o si hay errores de API. El control
   `default` se puntúa igual y sirve de referencia.
7. **Selección**: ordenar por fitness, descartar los peores y conservar los `K`
   mejores (por ejemplo 2 de 6). Nunca eliminar el control sin haberlo medido en
   la misma ventana.
8. **Nueva generación**:
   - copiar los élites con pequeñas mutaciones (±5–20 % del rango del parámetro);
   - cruzar dos élites para mezclar bloques coherentes (por ejemplo ritmo y
     filtro de uno, riesgo de otro);
   - añadir 1–2 candidatos aleatorios para mantener diversidad;
   - respetar límites duros: riesgo por operación ≤ 2 %, posiciones ≤ 6,
     tamaño máximo ≤ 50 %, score 50–85, RSI y ATR con mínimo ≤ máximo, etc.
9. **Repetir** durante `G` generaciones o hasta que el mejor no mejore en varias
   generaciones.
10. **Validación final**: ejecutar los mejores contra el `default` en una ventana
    nueva y ciega. Solo se promociona si gana después de comisiones y con una
    muestra mínima. La promoción es manual: copiar `config.json` a
    `state/paper/config.json` o aplicar el perfil con `POST /api/config`.

## Métricas y evaluación

- **Retorno neto**: `(capital final − capital inicial) / capital inicial`, con
  comisiones y deslizamiento ya incluidos.
- **Drawdown máximo**: caída desde el pico anterior de la curva de capital.
- **Profit factor**: ganancias netas / pérdidas netas; `∞` si no hay pérdidas.
- **Número de operaciones**: sin muestra suficiente no hay conclusión.
- **Estabilidad**: comparar la primera y la segunda mitad de la ventana; un
  candidato que gana solo por una operación afortunada no debe promocionarse.
- **Coste**: comisiones pagadas y deslizamiento medio; un resultado bruto positivo
  puede ser neto negativo.
- **Riesgo**: exposición media, peor operación y drawdown. El modo aprendizaje no
  debe premiar configuraciones que simplemente arriesgan más.

## Criterios de diseño

### 1. Límite de la API de Bitvavo

Cada instancia consulta la API por su cuenta. Con N instancias y escaneos
frecuentes, las llamadas se multiplican. Medidas implementadas:

- empezar con 4–6 instancias y ventanas largas;
- escalonar el arranque para no lanzar todos los escaneos a la vez;
- leer las cabeceras `bitvavo-ratelimit-*` y abortar la generación si se agota el
  límite;
- proxy/caché de datos de mercado compartido entre candidatos, para que todos
  vean la misma foto con una sola llamada.

### 2. Sobreajuste y ruido

El mercado de una ventana concreta no representa el futuro. Para reducirlo:

- ventanas de varias horas o días, no minutos;
- mínimo de operaciones por candidato;
- validación en una ventana nueva y ciega;
- comparación contra el perfil `default` en la misma ventana;
- límites de parámetros y penalización del drawdown;
- guardar la línea temporal y no reutilizar la misma ventana para seleccionar y
  validar.

### 3. Mismo mercado para todos

Los candidatos deben operar exactamente el mismo periodo. Si una instancia arranca
más tarde o se queda sin datos, su resultado no es comparable. El orquestador debe
registrar hora de inicio/fin, errores y estado de cada proceso.

### 4. Apagado y recuperación

El orquestador usa `SIGINT`, espera el cierre ordenado y tiene un timeout con
`SIGKILL` solo como último recurso. Si se cae, `--resume` lee `run.json` y
`lineage.jsonl`, y continúa en la generación siguiente sin duplicar candidatos;
`run.lock` evita pisar una ejecución viva.

### 5. Qué se puede mutar

Solo los campos editables. No se mutan comisión, saldo inicial, moneda, rutas,
puerto ni conexión. Se mantienen fijos ritmo, velas, exclusiones y candidatos para
que la comparación sea justa; se mutan estrategia, filtro, riesgo y los nuevos
límites (enfriamiento, pérdida diaria y drawdown). Los perfiles actuales son el
punto de partida y el control.

## Plan de implementación por fases

### Fase 1 — MVP del orquestador — implementada

- Orquestador en Python sin dependencias: `scripts/learning.py`, que reutiliza
  los perfiles validados del binario y normaliza cada mutación.
- Población inicial, ventana configurable, parada ordenada, lectura de resultados,
  ranking y escritura de `history.jsonl`/`best.json`.
- Sin interfaz nueva: se ejecuta desde la terminal y deja los resultados en
  `learning/`.
- El control `default` se mide en cada generación.

### Fase 2 — Evolución completa — implementada

- Varias generaciones, élites, cruce, mutación por bloques, diversidad,
  `lineage.jsonl`, informes por generación y limpieza garantizada de hijos.
- Muestra mínima de operaciones cerradas, objetivo de cierres por candidato y
  exclusión de candidatos inválidos de élites y mejor.
- Validación final en una ventana nueva contra `default`; solo genera
  `best-config.json` si gana con muestra suficiente.
- Reanudación con `--resume` y `run.lock`, y abortado por límite de API.

### Fase 3 — Panel y caché de mercado — implementada

- Vista «Aprendizaje» en el dashboard: generación, candidatos, ranking,
  métricas, estado de la muestra, validación y mejor configuración.
- Caché/proxy compartido de tickers, velas, precios y libros para reducir llamadas.
- Pendiente de mejora: comparación de curvas de capital de los candidatos en la
  misma ventana.

## Decisiones por defecto

1. Instancias simultáneas: 4 (máximo 8).
2. Ventana por generación: 2 h por defecto (mínimo recomendado en uso real: 6 h;
   mejor 24 h). La ventana se acorta si llega a `--target-trades`.
3. Presupuesto total: `--hours` (8 h por defecto); validación final aparte con
   `--validation-hours` (1 h por defecto).
4. Fitness: retorno neto menos 0,5 × drawdown máximo más 0,25 × profit factor
   (tope 3), con penalización por pocas operaciones y errores.
5. Mínimo de operaciones: 10 (`--min-trades`).
6. Promoción: manual; `best-config.json` solo se genera si la validación supera
   al control `default` con muestra suficiente.
7. Campos mutables: estrategia, filtro, riesgo y salidas; no se cambia el ritmo
   de escaneo/ventas.

## Recomendación

Empezar por la fase 1 con 4 instancias, ventana de 6–24 h, `default` como control
y promoción manual. Es la forma de aprender algo útil sin multiplicar el consumo
de API ni convertir el proyecto en un sistema difícil de auditar. El modo
aprendizaje debe seguir siendo **solo papel**: no añade claves, órdenes reales ni
riesgo de dinero.
