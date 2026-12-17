use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch, RwLock};
use tokio::task::JoinHandle;

use crate::agents::reconcile::{ReconciliationHandle, ReconciliationSnapshot};
use crate::agents::sell_monitor::{ManualCloseHandle, ManualCloseResult};
use crate::config::{
    execution_path as saved_execution_path, factory_default_markets, paper_settings_path,
    save_exchange_markets, save_live_credentials, save_paper_settings, save_runtime_config,
    save_saved_execution, Config, ConfigUpdateRequest, ExchangeMarketsConfig, LiveCredentials,
    PaperSettings, QuoteGroupSelection, SharedConfig,
};
use crate::control::BotControl;
use crate::domain::{ExitReason, Position, TradingMode, Trend};
use crate::events::{Agent, Event, EventBus, EventLevel, TradingEvent};
use crate::exchange::catalog;
use crate::exchange::paper::PaperHandle;
use crate::exchange::{quote_cash_value, Broker, ExchangeInfo, MarketData};
use crate::metrics::{ApiMetrics, ApiMetricsSnapshot};
use crate::risk::RiskHandle;
use crate::store::PositionStore;

const MAX_EVENTS: usize = 500;
const MAX_EQUITY_POINTS: usize = 5000;
const DASHBOARD_DISCOVERY_FILE: &str = "dashboard.json";
const DASHBOARD_PORT_ATTEMPTS: u16 = 20;
const INDEX_HTML: &str = include_str!("assets/index.html");
const STYLES_CSS: &str = include_str!("assets/styles.css");
const APP_JS: &str = include_str!("assets/app.js");
const FAVICON_SVG: &str = include_str!("assets/favicon.svg");

type SharedState = Arc<RwLock<DashboardState>>;

#[derive(Clone)]
struct ConfigControl {
    handle: SharedConfig,
    path: PathBuf,
    bus: EventBus,
    bot: BotControl,
    execution: Arc<RwLock<SavedExecution>>,
    execution_path: PathBuf,
    state_dir: PathBuf,
    learning_dir: PathBuf,
    manual_close: ManualCloseHandle,
    risk: RiskHandle,
    rules: Arc<ExchangeInfo>,
    markets_path: PathBuf,
    market: Arc<dyn MarketData>,
    store: Arc<PositionStore>,
    paper: Option<PaperHandle>,
    paper_settings_file: PathBuf,
    learning_job: Arc<tokio::sync::Mutex<Option<LearningJob>>>,
}

/// Selección de modo, exchange y credenciales live guardadas para el próximo arranque.
#[derive(Debug, Clone)]
struct SavedExecution {
    trading_mode: TradingMode,
    credentials: Option<LiveCredentials>,
    exchange: String,
}

/// Archivo de descubrimiento del dashboard local (`state/dashboard.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardDiscovery {
    pub app: String,
    pub url: String,
    pub host: String,
    pub port: u16,
    pub pid: u32,
    pub mode: String,
    pub started_at: DateTime<Utc>,
}

pub fn dashboard_discovery_path(state_dir: &Path) -> PathBuf {
    state_dir.join(DASHBOARD_DISCOVERY_FILE)
}

fn dashboard_display_host(host: &str) -> &str {
    match host {
        "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "::1",
        other => other,
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

async fn probe_pulso_health(host: &str, port: u16) -> bool {
    let probe_host = dashboard_display_host(host);
    let url = format!("http://{}/api/health", format_host_port(probe_host, port));
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(700))
        .no_proxy()
        .build()
    else {
        return false;
    };
    let Ok(response) = client.get(&url).send().await else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    let Ok(value) = response.json::<Value>().await else {
        return false;
    };
    value.get("status").and_then(Value::as_str) == Some("ok")
        && value.get("mode").and_then(Value::as_str).is_some()
        && value.get("running").and_then(Value::as_bool).is_some()
}

async fn live_discovery_url(path: &Path) -> Option<String> {
    let raw = tokio::fs::read_to_string(path).await.ok()?;
    let discovery: DashboardDiscovery = serde_json::from_str(&raw).ok()?;
    if discovery.app != "pulso" || !is_loopback_host(&discovery.host) {
        return None;
    }
    if probe_pulso_health(&discovery.host, discovery.port).await {
        Some(discovery.url)
    } else {
        None
    }
}

/// Abre el dashboard en el puerto configurado o en el siguiente libre.
/// Si el puerto lo ocupa otra instancia de Pulso, no arranca una segunda.
async fn bind_dashboard(host: &str, configured_port: u16) -> Result<(TcpListener, u16)> {
    if configured_port == 0 {
        let bind_addr = format_host_port(host, 0);
        let listener = TcpListener::bind(&bind_addr)
            .await
            .with_context(|| format!("no se pudo abrir el dashboard en http://{bind_addr}"))?;
        let port = listener
            .local_addr()
            .context("dirección local del dashboard")?
            .port();
        return Ok((listener, port));
    }
    let mut last_error = String::new();
    for offset in 0..DASHBOARD_PORT_ATTEMPTS {
        let Some(port) = configured_port.checked_add(offset) else {
            break;
        };
        let bind_addr = format_host_port(host, port);
        match TcpListener::bind(&bind_addr).await {
            Ok(listener) => {
                if offset > 0 {
                    tracing::warn!(
                        "dashboard: el puerto {configured_port} está ocupado; se usa el {port}"
                    );
                }
                return Ok((listener, port));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                if probe_pulso_health(host, port).await {
                    bail!(
                        "ya hay una instancia de Pulso en marcha en http://{}; no se inicia otra para no duplicar operaciones",
                        format_host_port(dashboard_display_host(host), port)
                    );
                }
                last_error = error.to_string();
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("no se pudo abrir el dashboard en http://{bind_addr}")
                });
            }
        }
    }
    bail!(
        "no se pudo abrir el dashboard en http://{} ni en los {DASHBOARD_PORT_ATTEMPTS} puertos siguientes ({last_error}); cambia DASHBOARD_PORT o libera el puerto",
        format_host_port(dashboard_display_host(host), configured_port)
    );
}

/// Servidor y tareas del dashboard integrado en el bot.
pub struct DashboardHandle {
    shutdown_tx: watch::Sender<bool>,
    state_task: JoinHandle<()>,
    server_task: JoinHandle<()>,
    discovery_path: PathBuf,
    pub url: String,
}

impl DashboardHandle {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        shared_cfg: SharedConfig,
        bus: EventBus,
        metrics: ApiMetrics,
        broker: Arc<dyn Broker>,
        rules: Arc<ExchangeInfo>,
        initial_positions: Vec<Position>,
        initial_balances: BTreeMap<String, f64>,
        bot_control: BotControl,
        live_credentials: Option<LiveCredentials>,
        starting_balance: f64,
        manual_close: ManualCloseHandle,
        reconciliation: ReconciliationHandle,
        risk: RiskHandle,
        market: Arc<dyn MarketData>,
        fx_rates: HashMap<String, f64>,
        store: Arc<PositionStore>,
        paper: Option<PaperHandle>,
    ) -> Result<Self> {
        let snapshot = shared_cfg.read().await.clone();
        let cfg = &snapshot;
        let discovery_path = dashboard_discovery_path(&cfg.state_dir);
        if cfg.dashboard_port == 0 {
            if let Some(url) = live_discovery_url(&discovery_path).await {
                bail!(
                    "ya hay una instancia de Pulso en marcha en {url}; no se inicia otra para no duplicar operaciones"
                );
            }
        }
        let (listener, _) = bind_dashboard(&cfg.dashboard_host, cfg.dashboard_port).await?;
        let local_addr = listener
            .local_addr()
            .context("dirección local del dashboard")?;
        let display_host = dashboard_display_host(&cfg.dashboard_host);
        let url = format!(
            "http://{}",
            format_host_port(display_host, local_addr.port())
        );
        let loopback_port = is_loopback_host(&cfg.dashboard_host).then_some(local_addr.port());
        let discovery = DashboardDiscovery {
            app: "pulso".to_string(),
            url: url.clone(),
            host: display_host.to_string(),
            port: local_addr.port(),
            pid: std::process::id(),
            mode: cfg.trading_mode.as_str().to_string(),
            started_at: Utc::now(),
        };

        // La carpeta de aprendizaje cuelga de la raíz del proyecto (junto a state/).
        let learning_dir = match cfg.state_dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join("learning"),
            _ => PathBuf::from("learning"),
        };
        // Cada modo usa su propia carpeta: nunca se mezclan wallet, posiciones ni histórico.
        let mode_dir = cfg.state_dir.join(cfg.trading_mode.as_str());
        let reports_dir = mode_dir.join("reports");
        let config_path = mode_dir.join("config.json");
        let execution_file = saved_execution_path(&cfg.state_dir);
        tokio::fs::create_dir_all(&reports_dir)
            .await
            .with_context(|| format!("no se pudo crear {}", reports_dir.display()))?;
        let analytics_path = mode_dir.join("analytics.json");
        let analytics = load_analytics(&analytics_path).await;

        let session_id = format!("sess-{}", Utc::now().format("%Y%m%d-%H%M%S"));
        let rules_view = build_rules_view(&rules);
        let markets_path = cfg.exchange_markets_path();
        let execution_state = SavedExecution {
            trading_mode: cfg.trading_mode,
            credentials: live_credentials,
            exchange: cfg.exchange.clone(),
        };
        let paper_settings_file = paper_settings_path(&cfg.state_dir);
        let config_view = build_config_view(cfg, &execution_state);
        let mut positions = HashMap::new();
        let mut marks = HashMap::new();
        let now = Utc::now();
        for position in initial_positions {
            marks.insert(
                position.symbol.clone(),
                Mark {
                    price: position.entry_price,
                    updated_at: now,
                },
            );
            positions.insert(position.symbol.clone(), position);
        }

        let persisted_auto_pause = risk.snapshot().auto_pause;
        if persisted_auto_pause.is_some() {
            bot_control.set_paused(true);
        }
        let bot = BotState {
            running: false,
            started_at: None,
            stopped_at: None,
            stop_reason: None,
            paused: bot_control.is_paused(),
            paused_at: persisted_auto_pause.as_ref().map(|pause| pause.at),
            exchange: catalog::display_name(&cfg.exchange),
            quote_asset: cfg.quote_asset.clone(),
            quote_assets: cfg.quote_assets.clone(),
            base_url: catalog::base_url(&cfg.exchange)
                .unwrap_or(&cfg.bitvavo_base_url)
                .to_string(),
            fee_pct: cfg.effective_fee_pct(),
            starting_balance,
            tracked_symbols: count_tracked_symbols(&rules_view, cfg),
            max_open_positions: cfg.max_open_positions,
            last_heartbeat_at: None,
            last_scan_at: None,
        };

        let mut state = DashboardState {
            session_id: session_id.clone(),
            started_at: now,
            dashboard_url: url.clone(),
            config: config_view,
            rules: rules_view,
            bot,
            wallet: initial_balances,
            wallet_updated_at: now,
            positions,
            marks,
            trades: analytics.trades,
            equity_curve: analytics.equity_curve,
            markets: HashMap::new(),
            last_scan_symbols: HashSet::new(),
            scan: ScanState::default(),
            events: VecDeque::new(),
            last_error: None,
            state_dir: cfg.state_dir.clone(),
            log_dir: cfg.log_dir.clone(),
            report_dir: reports_dir.clone(),
            analytics_path: analytics_path.clone(),
            reconciliation,
            risk: risk.clone(),
            fx_rates,
        };
        maybe_record_equity(&mut state, true);
        let shared: SharedState = Arc::new(RwLock::new(state));

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let bus_rx = bus.subscribe();
        let state_for_task = shared.clone();
        let broker_for_task = broker.clone();
        let metrics_for_task = metrics.clone();
        let reports_for_task = reports_dir.clone();
        let shutdown_for_state = shutdown_rx.clone();
        let risk_for_task = shared.read().await.risk.clone();
        let market_for_task = market.clone();
        let rules_for_task = rules.clone();
        let state_task = tokio::spawn(async move {
            run_state_loop(
                state_for_task,
                bus_rx,
                broker_for_task,
                metrics_for_task,
                reports_for_task,
                shutdown_for_state,
                risk_for_task,
                market_for_task,
                rules_for_task,
            )
            .await;
        });

        let state_for_server = shared;
        let metrics_for_server = metrics;
        let shutdown_for_server = shutdown_rx;
        let config_for_server = ConfigControl {
            handle: shared_cfg,
            path: config_path,
            bus: bus.clone(),
            bot: bot_control,
            execution: Arc::new(RwLock::new(execution_state)),
            execution_path: execution_file,
            state_dir: cfg.state_dir.clone(),
            learning_dir,
            manual_close,
            risk,
            rules: rules.clone(),
            markets_path,
            market: market.clone(),
            store,
            paper,
            paper_settings_file,
            learning_job: Arc::new(tokio::sync::Mutex::new(None)),
        };
        let server_task = tokio::spawn(async move {
            run_server(
                listener,
                state_for_server,
                metrics_for_server,
                config_for_server,
                shutdown_for_server,
                loopback_port,
            )
            .await;
        });

        if let Err(error) = write_json_atomic(&discovery_path, &discovery).await {
            tracing::warn!(
                "no se pudo guardar el archivo de descubrimiento del dashboard: {error:#}"
            );
        }

        Ok(Self {
            shutdown_tx,
            state_task,
            server_task,
            discovery_path,
            url,
        })
    }

    /// Apaga el dashboard, guarda analytics, métricas y el informe de la sesión.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.state_task.await;
        let _ = self.server_task.await;
        if let Ok(raw) = tokio::fs::read_to_string(&self.discovery_path).await {
            if let Ok(existing) = serde_json::from_str::<DashboardDiscovery>(&raw) {
                if existing.pid == std::process::id() && existing.url == self.url {
                    let _ = tokio::fs::remove_file(&self.discovery_path).await;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AnalyticsFile {
    #[serde(default)]
    trades: Vec<ClosedTrade>,
    #[serde(default)]
    equity_curve: Vec<EquityPoint>,
}

async fn load_analytics(path: &Path) -> AnalyticsFile {
    if !path.exists() {
        return AnalyticsFile::default();
    }
    match tokio::fs::read_to_string(path).await {
        Ok(data) if !data.trim().is_empty() => match serde_json::from_str::<AnalyticsFile>(&data) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(
                    "analytics.json inválido ({}); se empieza sin histórico de operaciones: {error}",
                    path.display()
                );
                AnalyticsFile::default()
            }
        },
        Ok(_) => AnalyticsFile::default(),
        Err(error) => {
            tracing::warn!("no se pudo leer {}: {error}", path.display());
            AnalyticsFile::default()
        }
    }
}

fn build_rules_view(rules: &ExchangeInfo) -> Vec<RuleView> {
    let mut list: Vec<RuleView> = rules
        .rules
        .values()
        .filter(|rule| rule.is_trading())
        .map(|rule| RuleView {
            symbol: rule.symbol.clone(),
            base_asset: rule.base_asset.clone(),
            quote_asset: rule.quote_asset.clone(),
            status: rule.status.clone(),
            tick_size: rule.tick_size.clone(),
            step_size: rule.step_size.clone(),
            min_qty: rule.min_qty,
            max_qty: rule.max_qty,
            min_notional: rule.min_notional,
            max_notional: rule.max_notional,
        })
        .collect();
    list.sort_by(|a, b| {
        a.quote_asset
            .cmp(&b.quote_asset)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    list
}

fn build_config_view(cfg: &Config, execution: &SavedExecution) -> ConfigView {
    ConfigView {
        mode: cfg.trading_mode.as_str().to_string(),
        saved_mode: execution.trading_mode.as_str().to_string(),
        live_configured: execution.credentials.is_some(),
        live_api_key_masked: execution
            .credentials
            .as_ref()
            .and_then(LiveCredentials::masked_api_key),
        live_operator_id: execution.credentials.as_ref().map(|c| c.operator_id),
        live_fee_pct: cfg.live_fee_pct,
        exchange: cfg.exchange.clone(),
        exchange_name: catalog::display_name(&cfg.exchange).to_string(),
        saved_exchange: execution.exchange.clone(),
        quote_asset: cfg.quote_asset.clone(),
        quote_assets: cfg.quote_assets.clone(),
        base_url: if cfg.exchange == "bitvavo" {
            cfg.bitvavo_base_url.clone()
        } else {
            catalog::base_url(&cfg.exchange).unwrap_or("").to_string()
        },
        fee_pct: cfg.effective_fee_pct(),
        starting_quote: cfg.paper_starting_quote,
        paper_fee_pct: cfg.paper_fee_pct,
        scan_interval_secs: cfg.scan_interval_secs,
        sell_check_interval_secs: cfg.sell_check_interval_secs,
        heartbeat_interval_secs: cfg.heartbeat_interval_secs,
        reconcile_interval_secs: cfg.reconcile_interval_secs,
        min_quote_volume: cfg.min_quote_volume,
        max_candidates: cfg.max_candidates,
        analysis_interval: cfg.analysis_interval.clone(),
        analysis_candles: cfg.analysis_candles,
        min_score: cfg.min_score,
        min_rsi: cfg.min_rsi,
        max_rsi: cfg.max_rsi,
        min_volume_ratio: cfg.min_volume_ratio,
        min_atr_pct: cfg.min_atr_pct,
        max_atr_pct: cfg.max_atr_pct,
        max_spread_pct: cfg.max_spread_pct,
        max_slippage_pct: cfg.max_slippage_pct,
        require_uptrend: cfg.require_uptrend,
        max_open_positions: cfg.max_open_positions,
        max_new_positions_per_scan: cfg.max_new_positions_per_scan,
        risk_per_trade_pct: cfg.risk_per_trade_pct,
        max_position_pct: cfg.max_position_pct,
        min_order_quote: cfg.min_order_quote,
        buy_buffer_pct: cfg.buy_buffer_pct,
        stop_atr_multiplier: cfg.stop_atr_multiplier,
        min_stop_pct: cfg.min_stop_pct,
        max_stop_pct: cfg.max_stop_pct,
        risk_reward_ratio: cfg.risk_reward_ratio,
        trailing_stop_pct: cfg.trailing_stop_pct,
        breakeven_at_r: cfg.breakeven_at_r,
        cooldown_after_stop_minutes: cfg.cooldown_after_stop_minutes,
        max_daily_loss_pct: cfg.max_daily_loss_pct,
        max_drawdown_pct: cfg.max_drawdown_pct,
        max_portfolio_exposure_pct: cfg.max_portfolio_exposure_pct,
        max_base_concentration_pct: cfg.max_base_concentration_pct,
        max_quote_concentration_pct: cfg.max_quote_concentration_pct,
        max_correlation: cfg.max_correlation,
    }
}

fn count_tracked_symbols(rules: &[RuleView], cfg: &Config) -> usize {
    rules
        .iter()
        .filter(|r| {
            r.status.eq_ignore_ascii_case("TRADING")
                && cfg
                    .exchange_markets
                    .is_selected(&r.quote_asset, &r.base_asset)
        })
        .count()
}

enum ConfigApplyError {
    Invalid(String),
    Internal(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlRequest {
    paused: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosePositionRequest {
    symbol: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionUpdateRequest {
    #[serde(default)]
    mode: Option<TradingMode>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    api_secret: Option<String>,
    #[serde(default)]
    operator_id: Option<i64>,
    #[serde(default)]
    live_fee_pct: Option<f64>,
}

fn clean_secret_input(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn handle_bot_control(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: ControlRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/control: {error}"),
            )
        }
    };
    let changed = if request.paused {
        control.bot.set_paused(true)
    } else {
        // Primero se quita la pausa automática y después se reanuda, para que el bucle
        // de riesgo no vuelva a pausar el bot entre ambas operaciones.
        control.risk.clear_auto_pause();
        control.bot.set_paused(false)
    };
    let now = Utc::now();
    let open_positions = {
        let mut s = state.write().await;
        s.bot.paused = request.paused;
        if request.paused {
            if s.bot.paused_at.is_none() {
                s.bot.paused_at = Some(now);
            }
        } else {
            s.bot.paused_at = None;
        }
        s.positions.len()
    };
    if changed {
        let event = if request.paused {
            Event::BotPaused { open_positions }
        } else {
            Event::BotResumed { open_positions }
        };
        control.bus.emit(Agent::System, EventLevel::Info, event);
    }
    HttpResponse::json(&serde_json::json!({
        "paused": request.paused,
        "changed": changed,
        "open_positions": open_positions,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmergencyRequest {
    #[serde(default)]
    action: Option<String>,
}

/// Botón de emergencia: pausa persistente (no se deshace sola) y, si se pide, cierra
/// todas las posiciones abiertas con el mismo flujo de venta que el cierre manual.
async fn handle_emergency(control: &ConfigControl, body: &[u8]) -> HttpResponse {
    let request: EmergencyRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/emergency: {error}"),
            )
        }
    };
    let action = request
        .action
        .unwrap_or_else(|| "close_all".to_string())
        .trim()
        .to_ascii_lowercase();
    if action != "close_all" && action != "pause" {
        return HttpResponse::error(400, "Bad Request", "action debe ser 'close_all' o 'pause'.");
    }
    let reason = if action == "close_all" {
        "Botón de emergencia: compras bloqueadas y cierre de todas las posiciones"
    } else {
        "Botón de emergencia: compras bloqueadas"
    };
    let pause = control.risk.engage_emergency(reason);
    control.bot.set_paused(true);
    control.bus.emit(
        Agent::Risk,
        EventLevel::Warn,
        Event::RiskAutoPaused {
            kind: pause.kind.clone(),
            reason: pause.reason.clone(),
            drawdown_pct: control.risk.snapshot().max_drawdown_pct,
            daily_loss_pct: 0.0,
        },
    );
    let mut closed = Vec::new();
    let mut failed = Vec::new();
    if action == "close_all" {
        let symbols: Vec<String> = control
            .store
            .snapshot()
            .await
            .into_iter()
            .map(|position| position.symbol)
            .collect();
        for symbol in symbols {
            match control.manual_close.close(&symbol).await {
                ManualCloseResult::Closed(report) => closed.push(report),
                ManualCloseResult::NotFound => {}
                ManualCloseResult::Failed(error) => failed.push(serde_json::json!({
                    "symbol": symbol,
                    "error": error,
                })),
            }
        }
    }
    HttpResponse::json(&serde_json::json!({
        "paused": true,
        "emergency": true,
        "action": action,
        "reason": pause.reason,
        "closed": closed,
        "failed": failed,
    }))
}

async fn handle_position_close(control: &ConfigControl, body: &[u8]) -> HttpResponse {
    let request: ClosePositionRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/positions/close: {error}"),
            )
        }
    };
    let symbol = request.symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return HttpResponse::error(400, "Bad Request", "Falta el símbolo de la posición.");
    }
    match control.manual_close.close(&symbol).await {
        ManualCloseResult::Closed(report) => HttpResponse::json(&report),
        ManualCloseResult::NotFound => HttpResponse::error(
            404,
            "Not Found",
            &format!("No hay una posición abierta en {symbol}."),
        ),
        ManualCloseResult::Failed(message) => HttpResponse::error(409, "Conflict", &message),
    }
}

async fn handle_position_history(
    state: &SharedState,
    control: &ConfigControl,
    query: &str,
) -> HttpResponse {
    let symbol = query
        .split('&')
        .find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "symbol").then(|| value.trim().to_uppercase())
        })
        .filter(|symbol| {
            !symbol.is_empty()
                && symbol
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
        });
    let Some(symbol) = symbol else {
        return HttpResponse::error(400, "Bad Request", "Falta el parámetro symbol.");
    };
    let (opened_at, entry_price, mark_price) = {
        let s = state.read().await;
        let Some(position) = s.positions.get(&symbol) else {
            return HttpResponse::error(404, "Not Found", "La posición ya no está abierta.");
        };
        (
            position.opened_at,
            position.entry_price,
            s.mark_price(&symbol, position.entry_price),
        )
    };
    let now = Utc::now();
    let elapsed_secs = (now - opened_at).num_seconds().max(0);
    // El límite y el intervalo se eligen para cubrir desde la compra hasta ahora
    // sin superar las 600 velas (límite habitual de los exchanges).
    let (interval, limit) = if elapsed_secs <= 5 * 3600 {
        ("1m", 360)
    } else if elapsed_secs <= 40 * 3600 {
        ("5m", 500)
    } else if elapsed_secs <= 12 * 24 * 3600 {
        ("1h", 360)
    } else if elapsed_secs <= 60 * 24 * 3600 {
        ("4h", 400)
    } else {
        ("1d", 600)
    };
    let opened_ms = opened_at.timestamp_millis().max(0) as u64;
    let now_ms = now.timestamp_millis().max(0) as u64;
    let mut points: Vec<Value> = Vec::new();
    let mut degraded = false;
    let mut error_message: Option<String> = None;
    match control.market.klines(&symbol, interval, limit).await {
        Ok(candles) => {
            for candle in candles {
                if candle.close_time < opened_ms || candle.close_time > now_ms + 60_000 {
                    continue;
                }
                if !candle.close.is_finite() || candle.close <= 0.0 {
                    continue;
                }
                points.push(serde_json::json!({
                    "t": candle.close_time,
                    "p": candle.close,
                }));
            }
        }
        Err(error) => {
            degraded = true;
            error_message = Some(format!("no se pudo consultar el histórico: {error}"));
        }
    }
    HttpResponse::json(&serde_json::json!({
        "symbol": symbol,
        "opened_at": opened_at,
        "entry_price": entry_price,
        "mark_price": mark_price,
        "interval": interval,
        "degraded": degraded,
        "error": error_message,
        "points": points,
    }))
}

async fn handle_execution_update(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: ExecutionUpdateRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/execution: {error}"),
            )
        }
    };
    match apply_execution_update(state, control, request).await {
        Ok(view) => HttpResponse::json(&view),
        Err(ConfigApplyError::Invalid(message)) => {
            HttpResponse::error(400, "Bad Request", &message)
        }
        Err(ConfigApplyError::Internal(message)) => {
            HttpResponse::error(500, "Internal Server Error", &message)
        }
    }
}

async fn apply_execution_update(
    state: &SharedState,
    control: &ConfigControl,
    request: ExecutionUpdateRequest,
) -> std::result::Result<ConfigView, ConfigApplyError> {
    let mut execution_guard = control.execution.write().await;
    let current_execution = execution_guard.clone();
    let next_mode = request.mode.unwrap_or(current_execution.trading_mode);

    let new_key = clean_secret_input(request.api_key);
    let new_secret = clean_secret_input(request.api_secret);
    if new_key.is_some() != new_secret.is_some() {
        return Err(ConfigApplyError::Invalid(
            "Introduce la API key y el API secret juntos, o deja ambos vacíos para conservar los actuales."
                .to_string(),
        ));
    }

    let mut credentials = current_execution.credentials.clone();
    if let (Some(api_key), Some(api_secret)) = (new_key, new_secret) {
        let operator_id = credentials
            .as_ref()
            .map(|creds| creds.operator_id)
            .or(request.operator_id)
            .unwrap_or(0);
        credentials = Some(LiveCredentials {
            api_key,
            api_secret,
            operator_id,
        });
    }
    if let Some(operator_id) = request.operator_id {
        if operator_id <= 0 {
            return Err(ConfigApplyError::Invalid(
                "El operator ID debe ser un entero mayor que 0.".to_string(),
            ));
        }
        match credentials.as_mut() {
            Some(creds) => creds.operator_id = operator_id,
            None => {
                return Err(ConfigApplyError::Invalid(
                    "Para configurar el uso real necesitas API key, API secret y operator ID."
                        .to_string(),
                ))
            }
        }
    }
    if let Some(creds) = &credentials {
        creds
            .validate()
            .map_err(|error| ConfigApplyError::Invalid(error.to_string()))?;
    }
    if next_mode == TradingMode::Live && credentials.is_none() {
        return Err(ConfigApplyError::Invalid(
            "Para activar el modo live necesitas API key, API secret y operator ID.".to_string(),
        ));
    }

    let current_fee = control.handle.read().await.live_fee_pct;
    let next_fee = request.live_fee_pct.unwrap_or(current_fee);
    if !next_fee.is_finite() || !(0.0..=5.0).contains(&next_fee) {
        return Err(ConfigApplyError::Invalid(
            "LIVE_FEE_PCT debe estar entre 0 y 5.".to_string(),
        ));
    }

    if let Some(creds) = &credentials {
        save_live_credentials(&control.state_dir, creds)
            .await
            .map_err(|error| {
                ConfigApplyError::Internal(format!(
                    "no se pudieron guardar las credenciales live: {error:#}"
                ))
            })?;
    }
    save_saved_execution(
        &control.execution_path,
        next_mode,
        next_fee,
        Some(&current_execution.exchange),
    )
    .await
    .map_err(|error| {
        ConfigApplyError::Internal(format!(
            "no se pudo guardar la selección de modo: {error:#}"
        ))
    })?;

    let credentials_changed = credentials != current_execution.credentials;
    *execution_guard = SavedExecution {
        trading_mode: next_mode,
        credentials,
        exchange: current_execution.exchange.clone(),
    };
    let execution_snapshot = execution_guard.clone();
    drop(execution_guard);

    let view = {
        let mut cfg_guard = control.handle.write().await;
        cfg_guard.live_fee_pct = next_fee;
        build_config_view(&cfg_guard, &execution_snapshot)
    };
    {
        let mut s = state.write().await;
        s.config = view.clone();
        s.bot.fee_pct = view.fee_pct;
    }

    let mut details: Vec<String> = Vec::new();
    if next_mode != current_execution.trading_mode {
        details.push(format!(
            "modo guardado {} (se aplicará al reiniciar)",
            next_mode
        ));
    }
    if credentials_changed {
        details.push("credenciales live actualizadas (se aplican al reiniciar)".to_string());
    }
    if (next_fee - current_fee).abs() > f64::EPSILON {
        details.push("comisión estimada live actualizada".to_string());
    }
    if details.is_empty() {
        details.push("uso real sin cambios".to_string());
    }
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: details.join("; "),
        },
    );
    Ok(view)
}

async fn handle_config_update(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: ConfigUpdateRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/config: {error}"),
            )
        }
    };
    match apply_config_update(state, control, request).await {
        Ok(view) => HttpResponse::json(&view),
        Err(ConfigApplyError::Invalid(message)) => {
            HttpResponse::error(400, "Bad Request", &message)
        }
        Err(ConfigApplyError::Internal(message)) => {
            HttpResponse::error(500, "Internal Server Error", &message)
        }
    }
}

async fn apply_config_update(
    state: &SharedState,
    control: &ConfigControl,
    request: ConfigUpdateRequest,
) -> std::result::Result<ConfigView, ConfigApplyError> {
    let mut config_guard = control.handle.write().await;
    let (runtime, next, detail) = request
        .resolve(&config_guard)
        .map_err(|error| ConfigApplyError::Invalid(error.to_string()))?;
    save_runtime_config(&control.path, &runtime)
        .await
        .map_err(|error| {
            ConfigApplyError::Internal(format!("no se pudo guardar la configuración: {error:#}"))
        })?;
    *config_guard = next.clone();
    drop(config_guard);

    let execution = control.execution.read().await.clone();
    let view = build_config_view(&next, &execution);
    {
        let mut s = state.write().await;
        s.config = view.clone();
        s.bot.max_open_positions = next.max_open_positions;
        s.bot.tracked_symbols = count_tracked_symbols(&s.rules, &next);
    }
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated { detail },
    );
    Ok(view)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarketsUpdateRequest {
    quotes: BTreeMap<String, QuoteGroupSelection>,
}

fn build_markets_view(cfg: &Config, rules: &ExchangeInfo) -> Value {
    let defaults = factory_default_markets(rules);
    let mut available: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rule in rules.rules.values() {
        if rule.is_trading() {
            available
                .entry(rule.quote_asset.to_uppercase())
                .or_default()
                .push(rule.base_asset.to_uppercase());
        }
    }
    let mut quotes = Vec::new();
    for (quote, mut bases) in available {
        bases.sort();
        bases.dedup();
        let group = cfg.exchange_markets.quotes.get(&quote);
        let all = group.map(|group| group.all).unwrap_or(false);
        let selected_bases: Vec<String> = if all {
            bases.clone()
        } else {
            group
                .map(|group| {
                    group
                        .bases
                        .iter()
                        .map(|base| base.to_uppercase())
                        .filter(|base| bases.contains(base))
                        .collect()
                })
                .unwrap_or_default()
        };
        quotes.push(serde_json::json!({
            "quote": quote,
            "all": all,
            "bases": selected_bases,
            "available": bases,
            "enabled": all || !selected_bases.is_empty(),
        }));
    }
    serde_json::json!({
        "exchange": cfg.exchange,
        "valuation_quote": cfg.quote_asset,
        "quote_assets": cfg.quote_assets,
        "quotes": quotes,
        "defaults": defaults,
    })
}

async fn handle_markets_get(control: &ConfigControl) -> HttpResponse {
    let cfg = control.handle.read().await.clone();
    HttpResponse::json(&build_markets_view(&cfg, &control.rules))
}

async fn handle_markets_update(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: MarketsUpdateRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/markets: {error}"),
            )
        }
    };
    let selection = match (ExchangeMarketsConfig {
        quotes: request.quotes,
    })
    .validate_against(&control.rules)
    {
        Ok(selection) => selection,
        Err(error) => return HttpResponse::error(400, "Bad Request", &error.to_string()),
    };
    if let Err(error) = save_exchange_markets(&control.markets_path, &selection).await {
        return HttpResponse::error(
            500,
            "Internal Server Error",
            &format!("no se pudo guardar la selección de mercados: {error:#}"),
        );
    }
    let execution = control.execution.read().await.clone();
    let old_valuation;
    let (config_view, markets_view, cfg_snapshot, tracked) = {
        let mut cfg = control.handle.write().await;
        old_valuation = cfg.quote_asset.clone();
        if let Err(error) = cfg.apply_market_selection(selection, &control.rules) {
            return HttpResponse::error(400, "Bad Request", &error.to_string());
        }
        let tracked = control
            .rules
            .rules
            .values()
            .filter(|rule| cfg.is_market_enabled(rule))
            .count();
        (
            build_config_view(&cfg, &execution),
            build_markets_view(&cfg, &control.rules),
            cfg.clone(),
            tracked,
        )
    };
    let new_valuation = cfg_snapshot.quote_asset.clone();
    let valuation_changed = !old_valuation.eq_ignore_ascii_case(&new_valuation);
    let previous_fx_rates = state.read().await.fx_rates.clone();
    {
        let mut s = state.write().await;
        s.config = config_view.clone();
        s.bot.quote_asset = new_valuation.clone();
        s.bot.quote_assets = cfg_snapshot.quote_assets.clone();
        s.bot.tracked_symbols = tracked;
    }
    // Refresca los tipos con la nueva moneda de valoración antes de recalcular capital,
    // riesgo y curva; si no, se usarían tasas denominadas en la valoración anterior.
    refresh_fx_rates(state, &control.market, &control.rules, &old_valuation).await;
    let old_to_new_rate = if valuation_changed {
        let fresh = state.read().await.fx_rates.clone();
        // El mapa recién refrescado guarda cuántas unidades de la nueva valoración vale
        // una de cada cotización: la tasa antigua->nueva es la de la cotización antigua.
        fresh
            .get(&old_valuation.to_uppercase())
            .copied()
            .filter(|rate| rate.is_finite() && *rate > 0.0)
            .or_else(|| {
                previous_fx_rates
                    .get(&new_valuation.to_uppercase())
                    .copied()
                    .filter(|rate| rate.is_finite() && *rate > 0.0)
                    .map(|rate| 1.0 / rate)
            })
            .unwrap_or(1.0)
    } else {
        1.0
    };
    if valuation_changed {
        {
            let mut s = state.write().await;
            for point in &mut s.equity_curve {
                point.equity *= old_to_new_rate;
                point.cash *= old_to_new_rate;
                point.positions_value *= old_to_new_rate;
                point.realized_pnl_net *= old_to_new_rate;
            }
        }
        control
            .risk
            .rebase_valuation_from(&old_valuation, &new_valuation, old_to_new_rate);
        if let Some(paper) = &control.paper {
            let _ = paper
                .rebase_valuation(&new_valuation, old_to_new_rate)
                .await;
        }
    }
    if let Some(paper) = &control.paper {
        let fx_rates = state.read().await.fx_rates.clone();
        match paper
            .ensure_funded(
                &cfg_snapshot.quote_assets,
                &cfg_snapshot.paper_starting_quotes,
                cfg_snapshot.paper_starting_quote,
                &new_valuation,
                &fx_rates,
            )
            .await
        {
            Ok(Some(funded_value)) => {
                control
                    .risk
                    .reconcile_initial_capital(funded_value, &new_valuation);
                let balances = paper.balances().await;
                let mut s = state.write().await;
                s.wallet = balances;
                s.wallet_updated_at = Utc::now();
                s.bot.starting_balance = funded_value;
                maybe_record_equity(&mut s, false);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!("no se pudo financiar la cotización nueva en papel: {error}");
            }
        }
    }
    {
        let mut s = state.write().await;
        if let Some(initial) = control.risk.snapshot().initial_capital {
            s.bot.starting_balance = initial;
        }
    }
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!(
                "mercados actualizados ({}): {} mercados activos",
                cfg_snapshot.quote_assets.join(", "),
                tracked
            ),
        },
    );
    HttpResponse::json(&markets_view)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaperSettingsRequest {
    starting_quote: f64,
    fee_pct: f64,
    #[serde(default)]
    starting_quotes: Option<BTreeMap<String, f64>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaperResetRequest {
    #[serde(default)]
    amount: Option<f64>,
    #[serde(default)]
    amounts: Option<BTreeMap<String, f64>>,
}

async fn build_paper_view(state: &SharedState, control: &ConfigControl) -> Value {
    let cfg = control.handle.read().await.clone();
    let (open_positions, total_trades) = {
        let s = state.read().await;
        (s.positions.len(), s.trades.len())
    };
    let (funded_value, current_fee, balances) = match &control.paper {
        Some(paper) => (
            Some(paper.funded_value().await),
            paper.fee_pct().await,
            paper.balances().await,
        ),
        None => (None, cfg.paper_fee_pct, state.read().await.wallet.clone()),
    };
    serde_json::json!({
        "available": control.paper.is_some(),
        "mode": cfg.trading_mode.as_str(),
        "valuation_quote": cfg.quote_asset,
        "quote_assets": cfg.quote_assets,
        "starting_quote": cfg.paper_starting_quote,
        "starting_quotes": cfg.paper_starting_quotes,
        "fee_pct": current_fee,
        "funded_value": funded_value,
        "balances": balances,
        "open_positions": open_positions,
        "total_trades": total_trades,
    })
}

async fn handle_paper_get(state: &SharedState, control: &ConfigControl) -> HttpResponse {
    HttpResponse::json(&build_paper_view(state, control).await)
}

async fn handle_paper_settings(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: PaperSettingsRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/paper/settings: {error}"),
            )
        }
    };
    let Some(paper) = control.paper.clone() else {
        return HttpResponse::error(
            400,
            "Bad Request",
            "La configuración de papel solo se puede cambiar en modo papel.",
        );
    };
    let cfg_before = control.handle.read().await.clone();
    let mut starting_quotes = request.starting_quotes.unwrap_or_default();
    if starting_quotes.is_empty() {
        // Compatibilidad con peticiones antiguas: un solo saldo en la moneda de valoración.
        starting_quotes.insert(cfg_before.quote_asset.clone(), request.starting_quote);
    }
    let mut settings = PaperSettings {
        starting_quote: request.starting_quote,
        fee_pct: request.fee_pct,
        starting_quotes,
    }
    .normalized();
    // Conserva los importes configurados de cotizaciones desactivadas: el formulario
    // solo envía las activas y no debe borrar su configuración para futuros reinicios.
    for (quote, amount) in &cfg_before.paper_starting_quotes {
        let quote = quote.trim().to_uppercase();
        if quote.is_empty() {
            continue;
        }
        let active = cfg_before
            .quote_assets
            .iter()
            .any(|item| item.eq_ignore_ascii_case(&quote))
            || quote.eq_ignore_ascii_case(&cfg_before.quote_asset);
        if !active {
            settings.starting_quotes.entry(quote).or_insert(*amount);
        }
    }
    if let Err(error) = settings.validate() {
        return HttpResponse::error(400, "Bad Request", &error.to_string());
    }
    if let Err(error) = save_paper_settings(&control.paper_settings_file, &settings).await {
        return HttpResponse::error(
            500,
            "Internal Server Error",
            &format!("no se pudo guardar la configuración de papel: {error:#}"),
        );
    }
    let cfg_snapshot = {
        let mut cfg = control.handle.write().await;
        settings.apply_to(&mut cfg);
        cfg.clone()
    };
    paper.set_fee_pct(settings.fee_pct).await;
    let execution = control.execution.read().await.clone();
    let view = build_config_view(&cfg_snapshot, &execution);
    {
        let mut s = state.write().await;
        s.config = view;
        s.bot.fee_pct = cfg_snapshot.effective_fee_pct();
    }
    let detail_balances = settings
        .starting_quotes
        .iter()
        .map(|(quote, amount)| format!("{amount:.2} {quote}"))
        .collect::<Vec<_>>()
        .join(", ");
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!(
                "modo papel actualizado (cartera: {}; comisión {:.3} %/lado)",
                detail_balances, settings.fee_pct
            ),
        },
    );
    HttpResponse::json(&build_paper_view(state, control).await)
}

async fn handle_paper_reset(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: PaperResetRequest = if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        PaperResetRequest {
            amount: None,
            amounts: None,
        }
    } else {
        match serde_json::from_slice(body) {
            Ok(request) => request,
            Err(error) => {
                return HttpResponse::error(
                    400,
                    "Bad Request",
                    &format!("JSON inválido para POST /api/paper/reset: {error}"),
                )
            }
        }
    };
    let Some(paper) = control.paper.clone() else {
        return HttpResponse::error(
            400,
            "Bad Request",
            "Reiniciar la cartera solo está disponible en modo papel.",
        );
    };
    let cfg_snapshot = control.handle.read().await.clone();
    let valuation = cfg_snapshot.quote_asset.clone();
    let persistence_requested = request.amounts.is_some() || request.amount.is_some();
    let amounts: BTreeMap<String, f64> = if let Some(raw_amounts) = request.amounts {
        let mut map = BTreeMap::new();
        for (raw_quote, amount) in raw_amounts {
            let quote = raw_quote.trim().to_uppercase();
            if quote.is_empty()
                || (!cfg_snapshot
                    .quote_assets
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(&quote))
                    && quote != valuation)
            {
                return HttpResponse::error(
                    400,
                    "Bad Request",
                    &format!(
                        "La cotización {quote} no está activa; actívala en Configuración → Mercados."
                    ),
                );
            }
            if !amount.is_finite() || !(0.0..=1_000_000_000_000.0).contains(&amount) {
                return HttpResponse::error(
                    400,
                    "Bad Request",
                    &format!("El saldo de {quote} debe ser un número entre 0 y 1 billón."),
                );
            }
            map.insert(quote, amount);
        }
        map
    } else if let Some(amount) = request.amount {
        if !(amount.is_finite() && 0.0 < amount && amount <= 1_000_000_000_000.0) {
            return HttpResponse::error(
                400,
                "Bad Request",
                "El dinero en cartera debe ser un número mayor que 0.",
            );
        }
        BTreeMap::from([(valuation.clone(), amount)])
    } else {
        cfg_snapshot
            .quote_assets
            .iter()
            .map(|quote| {
                let amount = cfg_snapshot
                    .paper_starting_quotes
                    .get(quote)
                    .copied()
                    .unwrap_or(cfg_snapshot.paper_starting_quote);
                (quote.to_uppercase(), amount)
            })
            .collect()
    };
    let amounts = fill_missing_reset_quotes(amounts, &cfg_snapshot.quote_assets);
    if amounts.is_empty() || !amounts.values().any(|amount| *amount > 0.0) {
        return HttpResponse::error(
            400,
            "Bad Request",
            "Al menos una cotización debe tener un saldo mayor que 0.",
        );
    }
    let starting_quote = amounts
        .get(&valuation)
        .copied()
        .filter(|amount| *amount > 0.0)
        .or_else(|| amounts.values().copied().find(|amount| *amount > 0.0))
        .unwrap_or(cfg_snapshot.paper_starting_quote);
    if persistence_requested {
        let settings = PaperSettings {
            starting_quote,
            fee_pct: cfg_snapshot.paper_fee_pct,
            starting_quotes: amounts.clone(),
        }
        .normalized();
        if let Err(error) = save_paper_settings(&control.paper_settings_file, &settings).await {
            return HttpResponse::error(
                500,
                "Internal Server Error",
                &format!("no se pudo guardar la configuración de papel: {error:#}"),
            );
        }
        let mut cfg = control.handle.write().await;
        settings.apply_to(&mut cfg);
    }
    let fx_rates = state.read().await.fx_rates.clone();
    let (balances, funded_value) = match paper.reset_balances(&amounts, &valuation, &fx_rates).await
    {
        Ok(result) => result,
        Err(error) => {
            return HttpResponse::error(
                500,
                "Internal Server Error",
                &format!("no se pudo reiniciar la cartera papel: {error}"),
            )
        }
    };
    if let Err(error) = control.store.clear().await {
        return HttpResponse::error(
            500,
            "Internal Server Error",
            &format!("no se pudieron borrar las posiciones: {error:#}"),
        );
    }
    control.risk.reset_account(funded_value, &valuation);
    control.bot.set_paused(false);
    let execution = control.execution.read().await.clone();
    let view_cfg = control.handle.read().await.clone();
    let config_view = build_config_view(&view_cfg, &execution);
    let now = Utc::now();
    let analytics_path = {
        let mut s = state.write().await;
        s.positions.clear();
        s.marks.clear();
        s.trades.clear();
        s.equity_curve.clear();
        s.wallet = balances;
        s.wallet_updated_at = now;
        s.bot.starting_balance = funded_value;
        s.bot.paused = false;
        s.bot.paused_at = None;
        s.config = config_view;
        s.bot.fee_pct = view_cfg.effective_fee_pct();
        maybe_record_equity(&mut s, true);
        s.analytics_path.clone()
    };
    let (trades, curve) = {
        let s = state.read().await;
        (s.trades.clone(), s.equity_curve.clone())
    };
    persist_analytics(&analytics_path, &trades, &curve).await;
    let amounts_text = amounts
        .iter()
        .map(|(quote, amount)| format!("{amount:.2} {quote}"))
        .collect::<Vec<_>>()
        .join(", ");
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!(
                "cartera papel reiniciada con {amounts_text}; posiciones abiertas, operaciones y curva borradas"
            ),
        },
    );
    HttpResponse::json(&build_paper_view(state, control).await)
}

/// Rellena con 0 las cotizaciones activas omitidas en un reinicio de papel.
/// Así quedan registradas como financiadas y no se vuelven a dotar al arrancar.
fn fill_missing_reset_quotes(
    mut amounts: BTreeMap<String, f64>,
    quote_assets: &[String],
) -> BTreeMap<String, f64> {
    for quote in quote_assets {
        let quote = quote.trim().to_uppercase();
        if !quote.is_empty() {
            amounts.entry(quote).or_insert(0.0);
        }
    }
    amounts
}

async fn handle_paper_clear(state: &SharedState, control: &ConfigControl) -> HttpResponse {
    let Some(paper) = control.paper.clone() else {
        return HttpResponse::error(
            400,
            "Bad Request",
            "Limpiar posiciones e historial solo está disponible en modo papel.",
        );
    };
    let cfg_snapshot = control.handle.read().await.clone();
    let valuation = cfg_snapshot.quote_asset.clone();
    let (amounts, fx_rates) = {
        let s = state.read().await;
        let quote_assets = s.all_quote_assets();
        let mut amounts = BTreeMap::new();
        for (asset, amount) in &s.wallet {
            if !amount.is_finite() || *amount < 0.0 {
                continue;
            }
            let is_quote = asset.eq_ignore_ascii_case(&valuation)
                || quote_assets
                    .iter()
                    .any(|quote| quote.eq_ignore_ascii_case(asset));
            if is_quote {
                amounts.insert(asset.to_uppercase(), *amount);
            }
        }
        (amounts, s.fx_rates.clone())
    };
    if amounts.is_empty() || !amounts.values().any(|amount| *amount > 0.0) {
        return HttpResponse::error(
            400,
            "Bad Request",
            "La cartera no tiene saldo en cotizaciones; usa Reiniciar cartera con un importe.",
        );
    }
    // Los saldos en monedas base de posiciones abiertas se descartan: la cartera conserva
    // el efectivo actual en cotizaciones (EUR, USDC...) y empieza de cero en riesgo e historial.
    let (balances, funded_value) = match paper.reset_balances(&amounts, &valuation, &fx_rates).await
    {
        Ok(result) => result,
        Err(error) => {
            return HttpResponse::error(
                500,
                "Internal Server Error",
                &format!("no se pudo guardar la cartera papel: {error}"),
            )
        }
    };
    if let Err(error) = control.store.clear().await {
        return HttpResponse::error(
            500,
            "Internal Server Error",
            &format!("no se pudieron borrar las posiciones: {error:#}"),
        );
    }
    control.risk.reset_account(funded_value, &valuation);
    control.bot.set_paused(false);
    let now = Utc::now();
    let analytics_path = {
        let mut s = state.write().await;
        s.positions.clear();
        s.marks.clear();
        s.trades.clear();
        s.equity_curve.clear();
        s.wallet = balances;
        s.wallet_updated_at = now;
        s.bot.starting_balance = funded_value;
        s.bot.paused = false;
        s.bot.paused_at = None;
        maybe_record_equity(&mut s, true);
        s.analytics_path.clone()
    };
    let (trades, curve) = {
        let s = state.read().await;
        (s.trades.clone(), s.equity_curve.clone())
    };
    persist_analytics(&analytics_path, &trades, &curve).await;
    let amounts_text = amounts
        .iter()
        .map(|(quote, amount)| format!("{amount:.2} {quote}"))
        .collect::<Vec<_>>()
        .join(", ");
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!(
                "posiciones abiertas, operaciones cerradas e historial borrados (saldo conservado: {amounts_text}; riesgo reiniciado)"
            ),
        },
    );
    HttpResponse::json(&build_paper_view(state, control).await)
}

async fn exchanges_view(state: &SharedState, control: &ConfigControl) -> Value {
    let cfg = control.handle.read().await.clone();
    let execution = control.execution.read().await.clone();
    let open_positions = state.read().await.positions.len();
    let profiles = serde_json::to_value(catalog::PROFILES).unwrap_or(Value::Null);
    serde_json::json!({
        "current": cfg.exchange,
        "saved": execution.exchange,
        "active_name": catalog::display_name(&cfg.exchange),
        "saved_name": catalog::display_name(&execution.exchange),
        "restart_required": cfg.exchange != execution.exchange,
        "live_supported": catalog::supports_live(&cfg.exchange),
        "open_positions": open_positions,
        "profiles": profiles,
        "note": "Los datos de las fichas son de referencia (diciembre 2026): confirma comisiones y límites en la web oficial. El cambio de exchange se aplica al reiniciar y en modo papel usa datos públicos reales del exchange elegido.",
    })
}

async fn handle_exchanges_get(state: &SharedState, control: &ConfigControl) -> HttpResponse {
    HttpResponse::json(&exchanges_view(state, control).await)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeUpdateRequest {
    exchange: String,
}

async fn handle_exchanges_update(
    state: &SharedState,
    control: &ConfigControl,
    body: &[u8],
) -> HttpResponse {
    let request: ExchangeUpdateRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/exchanges: {error}"),
            )
        }
    };
    let id = request.exchange.trim().to_lowercase();
    let Some(profile) = catalog::find(&id) else {
        return HttpResponse::error(404, "Not Found", "Exchange desconocido.");
    };
    if !profile.paper_supported {
        return HttpResponse::error(
            400,
            "Bad Request",
            &format!(
                "{} está en el catálogo, pero su conexión de datos todavía no está implementada.",
                profile.name
            ),
        );
    }
    let execution = control.execution.read().await.clone();
    let cfg = control.handle.read().await.clone();
    if (cfg.trading_mode == TradingMode::Live || execution.trading_mode == TradingMode::Live)
        && !profile.live_supported
    {
        return HttpResponse::error(
            400,
            "Bad Request",
            "El modo live solo está disponible en Bitvavo. Cambia a modo papel para probar este exchange.",
        );
    }
    if id != cfg.exchange && !state.read().await.positions.is_empty() {
        return HttpResponse::error(
            409,
            "Conflict",
            "Hay posiciones abiertas. Vacíalas antes de cambiar de exchange (Configuración → Paper → Limpiar posiciones e historial).",
        );
    }
    if let Err(error) = save_saved_execution(
        &control.execution_path,
        execution.trading_mode,
        cfg.live_fee_pct,
        Some(&id),
    )
    .await
    {
        return HttpResponse::error(
            500,
            "Internal Server Error",
            &format!("no se pudo guardar el exchange: {error:#}"),
        );
    }
    let mut next_execution = execution;
    next_execution.exchange = id.clone();
    *control.execution.write().await = next_execution.clone();
    let view = build_config_view(&cfg, &next_execution);
    {
        let mut s = state.write().await;
        s.config = view;
    }
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!(
                "exchange {} guardado (se aplicará al reiniciar)",
                profile.name
            ),
        },
    );
    HttpResponse::json(&exchanges_view(state, control).await)
}

#[derive(Debug)]
struct LearningJob {
    pid: u32,
    run_id: String,
    run_dir: PathBuf,
    log_path: PathBuf,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    status: String,
    exit_code: Option<i32>,
    error: Option<String>,
    params: Value,
    child: tokio::process::Child,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LearningStartRequest {
    #[serde(default)]
    hours: Option<f64>,
    #[serde(default)]
    generation_hours: Option<f64>,
    #[serde(default)]
    instances: Option<u32>,
    #[serde(default)]
    quote: Option<String>,
    #[serde(default)]
    min_trades: Option<u32>,
    #[serde(default)]
    target_trades: Option<u32>,
    #[serde(default)]
    validation_hours: Option<f64>,
    #[serde(default)]
    base_port: Option<u16>,
    #[serde(default)]
    min_rate_limit: Option<u32>,
    #[serde(default)]
    cache_ttl: Option<f64>,
}

fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Devuelve el id de una ejecución de aprendizaje con lock activo, si la hay.
fn active_learning_lock(learning_dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(learning_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let lock = path.join("run.lock");
        if !lock.is_file() {
            continue;
        }
        let raw = std::fs::read_to_string(&lock).unwrap_or_default();
        let pid = raw.trim().parse::<u32>().ok();
        let alive = match pid {
            Some(pid) => pid_alive(pid),
            None => true,
        };
        if alive {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("ejecución")
                .to_string();
            return Some(match pid {
                Some(pid) => format!("{name} (PID {pid})"),
                None => name,
            });
        }
    }
    None
}

fn project_root(control: &ConfigControl) -> PathBuf {
    match control.learning_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn learning_script(control: &ConfigControl) -> PathBuf {
    project_root(control).join("scripts").join("learning.py")
}

fn learning_bot_bin(control: &ConfigControl) -> Option<PathBuf> {
    let root = project_root(control);
    [
        "target/release/trading-crypto-bot",
        "target/debug/trading-crypto-bot",
    ]
    .into_iter()
    .map(|candidate| root.join(candidate))
    .find(|path| path.is_file())
}

fn read_log_tail(path: &Path, max_lines: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_TAIL_BYTES: u64 = 256 * 1024;
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = len.saturating_sub(MAX_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    if file.take(MAX_TAIL_BYTES).read_to_end(&mut buffer).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buffer);
    let text: &str = if start > 0 {
        match text.find('\n') {
            Some(pos) => &text[pos + 1..],
            None => "",
        }
    } else {
        &text
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

async fn learning_job_view(control: &ConfigControl) -> Value {
    let mut guard = control.learning_job.lock().await;
    let Some(job) = guard.as_mut() else {
        return Value::Null;
    };
    if job.status == "running" {
        match job.child.try_wait() {
            Ok(Some(status)) => {
                job.finished_at = Some(Utc::now());
                job.exit_code = status.code();
                if status.success() {
                    job.status = "exited".to_string();
                } else {
                    job.status = "failed".to_string();
                    job.error = Some(format!(
                        "El proceso terminó con código {}",
                        status
                            .code()
                            .map(|code| code.to_string())
                            .unwrap_or_else(|| "desconocido".to_string())
                    ));
                }
            }
            Ok(None) => {}
            Err(error) => {
                job.error = Some(format!("No se pudo consultar el proceso: {error}"));
            }
        }
    }
    serde_json::json!({
        "status": job.status,
        "pid": job.pid,
        "run_id": job.run_id,
        "run_dir": job.run_dir.display().to_string(),
        "log_path": job.log_path.display().to_string(),
        "started_at": job.started_at,
        "finished_at": job.finished_at,
        "exit_code": job.exit_code,
        "error": job.error,
        "params": job.params,
        "log_tail": read_log_tail(&job.log_path, 40),
    })
}

async fn handle_learning_start(control: &ConfigControl, body: &[u8]) -> HttpResponse {
    let request: LearningStartRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/learning/start: {error}"),
            )
        }
    };
    let hours = request.hours.unwrap_or(8.0);
    let generation_hours = request.generation_hours.unwrap_or(2.0);
    let instances = request.instances.unwrap_or(4);
    let quote = request
        .quote
        .unwrap_or_else(|| "USDC".to_string())
        .trim()
        .to_uppercase();
    let min_trades = request.min_trades.unwrap_or(10);
    let target_trades = request.target_trades.unwrap_or(10);
    let validation_hours = request.validation_hours.unwrap_or(1.0);
    let base_port = request.base_port.unwrap_or(8790);
    let min_rate_limit = request.min_rate_limit.unwrap_or(20);
    let cache_ttl = request.cache_ttl.unwrap_or(5.0);

    let validation_error = if !hours.is_finite() || !(0.02..=168.0).contains(&hours) {
        Some("La duración total debe estar entre 0,02 y 168 horas.")
    } else if !generation_hours.is_finite() || generation_hours <= 0.0 || generation_hours > hours {
        Some("Las horas por generación deben ser mayores que 0 y no superar la duración total.")
    } else if !(1..=8).contains(&instances) {
        Some("Las instancias deben estar entre 1 y 8.")
    } else if quote.len() < 2
        || quote.len() > 6
        || !quote.chars().all(|c| c.is_ascii_alphanumeric())
    {
        Some("La cotización debe ser un código de 2 a 6 letras (EUR, USDC…).")
    } else if min_trades > 10_000 || target_trades > 10_000 {
        Some("Los mínimos y objetivos de operaciones no pueden superar 10.000.")
    } else if !validation_hours.is_finite() || !(0.0..=24.0).contains(&validation_hours) {
        Some("Las horas de validación deben estar entre 0 y 24.")
    } else if base_port < 1024 {
        Some("El puerto base debe ser 1024 o mayor.")
    } else if min_rate_limit > 100_000 {
        Some("El mínimo de límite de API es demasiado grande.")
    } else if !cache_ttl.is_finite() || !(0.0..=120.0).contains(&cache_ttl) {
        Some("La caché debe estar entre 0 y 120 segundos.")
    } else {
        None
    };
    if let Some(message) = validation_error {
        return HttpResponse::error(400, "Bad Request", message);
    }

    let script = learning_script(control);
    if !script.is_file() {
        return HttpResponse::error(
            400,
            "Bad Request",
            &format!(
                "No se encontró el script de aprendizaje en {}.",
                script.display()
            ),
        );
    }
    if learning_bot_bin(control).is_none() {
        return HttpResponse::error(
            400,
            "Bad Request",
            "No se encontró el binario del bot. Compila con `cargo build --release` antes de lanzar aprendizaje.",
        );
    }

    {
        let mut guard = control.learning_job.lock().await;
        if let Some(job) = guard.as_mut() {
            if job.status == "running" {
                if let Ok(Some(status)) = job.child.try_wait() {
                    job.finished_at = Some(Utc::now());
                    job.exit_code = status.code();
                    job.status = if status.success() {
                        "exited".to_string()
                    } else {
                        "failed".to_string()
                    };
                }
            }
            if job.status == "running" {
                return HttpResponse::error(
                    409,
                    "Conflict",
                    "Ya hay una ejecución lanzada desde el panel en curso. Detenla o espera a que termine.",
                );
            }
        }
    }
    if let Some(active) = active_learning_lock(&control.learning_dir) {
        return HttpResponse::error(
            409,
            "Conflict",
            &format!(
                "Ya hay una ejecución de aprendizaje activa: {active}. Espera a que termine o detenla antes de lanzar otra."
            ),
        );
    }

    if let Err(error) = tokio::fs::create_dir_all(&control.learning_dir).await {
        return HttpResponse::error(
            500,
            "Internal Server Error",
            &format!("no se pudo crear la carpeta learning: {error}"),
        );
    }
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let mut run_id = format!("run-{stamp}");
    let mut suffix = 2;
    while control.learning_dir.join(&run_id).exists() {
        run_id = format!("run-{stamp}-{suffix}");
        suffix += 1;
    }
    let run_dir = control.learning_dir.join(&run_id);
    let log_path = control.learning_dir.join(format!("{run_id}.log"));
    let log_stdout = match std::fs::File::create(&log_path) {
        Ok(file) => file,
        Err(error) => {
            return HttpResponse::error(
                500,
                "Internal Server Error",
                &format!("no se pudo crear el log del aprendizaje: {error}"),
            )
        }
    };
    let log_stderr = match log_stdout.try_clone() {
        Ok(file) => file,
        Err(error) => {
            return HttpResponse::error(
                500,
                "Internal Server Error",
                &format!("no se pudo preparar el log del aprendizaje: {error}"),
            )
        }
    };
    let root = project_root(control);
    let args: Vec<String> = vec![
        script.display().to_string(),
        "--hours".to_string(),
        format!("{hours}"),
        "--instances".to_string(),
        instances.to_string(),
        "--generation-hours".to_string(),
        format!("{generation_hours}"),
        "--quote".to_string(),
        quote.clone(),
        "--min-trades".to_string(),
        min_trades.to_string(),
        "--target-trades".to_string(),
        target_trades.to_string(),
        "--validation-hours".to_string(),
        format!("{validation_hours}"),
        "--base-port".to_string(),
        base_port.to_string(),
        "--min-rate-limit".to_string(),
        min_rate_limit.to_string(),
        "--cache-ttl".to_string(),
        format!("{cache_ttl}"),
        "--run-dir".to_string(),
        run_dir.display().to_string(),
    ];
    let spawned = tokio::process::Command::new("python3")
        .args(&args)
        .current_dir(&root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log_stdout))
        .stderr(std::process::Stdio::from(log_stderr))
        .kill_on_drop(false)
        .spawn();
    let child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return HttpResponse::error(
                500,
                "Internal Server Error",
                &format!("no se pudo lanzar python3 scripts/learning.py: {error}"),
            )
        }
    };
    let pid = child.id().unwrap_or(0);
    let params = serde_json::json!({
        "hours": hours,
        "generation_hours": generation_hours,
        "instances": instances,
        "quote": quote,
        "min_trades": min_trades,
        "target_trades": target_trades,
        "validation_hours": validation_hours,
        "base_port": base_port,
        "min_rate_limit": min_rate_limit,
        "cache_ttl": cache_ttl,
    });
    let job = LearningJob {
        pid,
        run_id: run_id.clone(),
        run_dir,
        log_path,
        started_at: Utc::now(),
        finished_at: None,
        status: "running".to_string(),
        exit_code: None,
        error: None,
        params,
        child,
    };
    *control.learning_job.lock().await = Some(job);
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!("aprendizaje lanzado: {run_id} (PID {pid})"),
        },
    );
    HttpResponse::json(&serde_json::json!({
        "job": learning_job_view(control).await,
    }))
}

async fn handle_learning_stop(control: &ConfigControl) -> HttpResponse {
    let mut guard = control.learning_job.lock().await;
    let Some(job) = guard.as_mut() else {
        return HttpResponse::error(
            409,
            "Conflict",
            "No hay ninguna ejecución de aprendizaje lanzada desde el panel.",
        );
    };
    if job.status != "running" {
        return HttpResponse::error(
            409,
            "Conflict",
            "La ejecución de aprendizaje ya ha terminado.",
        );
    }
    let pid = job.pid;
    let _ = std::process::Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stopped = false;
    while Instant::now() < deadline {
        match job.child.try_wait() {
            Ok(Some(status)) => {
                job.exit_code = status.code();
                job.finished_at = Some(Utc::now());
                job.status = "stopped".to_string();
                stopped = true;
                break;
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(250)).await,
            Err(error) => {
                job.error = Some(format!("No se pudo esperar al proceso: {error}"));
                break;
            }
        }
    }
    if !stopped {
        let _ = job.child.kill().await;
        let _ = job.child.wait().await;
        job.finished_at = Some(Utc::now());
        job.status = "stopped".to_string();
    }
    drop(guard);
    control.bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::ConfigUpdated {
            detail: format!("aprendizaje detenido desde el panel (PID {pid})"),
        },
    );
    HttpResponse::json(&serde_json::json!({
        "job": learning_job_view(control).await,
    }))
}

fn learning_run_locked(run_dir: &Path) -> bool {
    let lock = run_dir.join("run.lock");
    if !lock.is_file() {
        return false;
    }
    let raw = std::fs::read_to_string(&lock).unwrap_or_default();
    match raw.trim().parse::<u32>() {
        Ok(pid) => pid_alive(pid),
        Err(_) => true,
    }
}

fn list_learning_run_ids(learning_dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(learning_dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| {
                    let path = entry.path();
                    if path.is_dir() && path.join("run.json").is_file() {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .map(str::to_string)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    ids.sort_by(|a, b| b.cmp(a));
    ids
}

async fn active_panel_learning_run(control: &ConfigControl) -> Option<String> {
    let _ = learning_job_view(control).await;
    let guard = control.learning_job.lock().await;
    guard
        .as_ref()
        .filter(|job| job.status == "running")
        .map(|job| job.run_id.clone())
}

fn http_status_text(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Internal Server Error",
    }
}

async fn delete_learning_run(
    learning_dir: &Path,
    run_id: &str,
    active_job: Option<&str>,
) -> Result<(), (u16, String)> {
    if run_id.is_empty()
        || run_id == "."
        || run_id == ".."
        || run_id.contains('/')
        || run_id.contains('\\')
    {
        return Err((400, "Identificador de ejecución no válido.".to_string()));
    }
    let run_dir = learning_dir.join(run_id);
    if !run_dir.is_dir() {
        return Err((404, format!("No existe la ejecución {run_id}.")));
    }
    if active_job == Some(run_id) || learning_run_locked(&run_dir) {
        return Err((
            409,
            format!("La ejecución {run_id} está en curso y no se puede borrar."),
        ));
    }
    tokio::fs::remove_dir_all(&run_dir)
        .await
        .map_err(|error| (500, format!("no se pudo borrar {run_id}: {error}")))?;
    let log_path = learning_dir.join(format!("{run_id}.log"));
    if log_path.is_file() {
        let _ = tokio::fs::remove_file(&log_path).await;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LearningDeleteRequest {
    run_id: String,
}

async fn handle_learning_delete(control: &ConfigControl, body: &[u8]) -> HttpResponse {
    let request: LearningDeleteRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::error(
                400,
                "Bad Request",
                &format!("JSON inválido para POST /api/learning/delete: {error}"),
            )
        }
    };
    let run_id = request.run_id.trim().to_string();
    let active_job = active_panel_learning_run(control).await;
    match delete_learning_run(&control.learning_dir, &run_id, active_job.as_deref()).await {
        Ok(()) => {
            control.bus.emit(
                Agent::System,
                EventLevel::Info,
                Event::ConfigUpdated {
                    detail: format!("ejecución de aprendizaje borrada: {run_id}"),
                },
            );
            HttpResponse::json(&serde_json::json!({ "deleted": [run_id] }))
        }
        Err((status, message)) => HttpResponse::error(status, http_status_text(status), &message),
    }
}

async fn handle_learning_delete_previous(control: &ConfigControl) -> HttpResponse {
    let active_job = active_panel_learning_run(control).await;
    let mut run_ids = list_learning_run_ids(&control.learning_dir);
    if run_ids.is_empty() {
        return HttpResponse::json(&serde_json::json!({
            "deleted": [],
            "kept": null,
            "skipped": [],
        }));
    }
    let keep = run_ids.remove(0);
    let mut deleted = Vec::new();
    let mut skipped = Vec::new();
    for run_id in run_ids {
        match delete_learning_run(&control.learning_dir, &run_id, active_job.as_deref()).await {
            Ok(()) => deleted.push(run_id),
            Err((409, _)) => skipped.push(run_id),
            Err((status, message)) => {
                return HttpResponse::error(status, http_status_text(status), &message)
            }
        }
    }
    if !deleted.is_empty() {
        control.bus.emit(
            Agent::System,
            EventLevel::Info,
            Event::ConfigUpdated {
                detail: format!(
                    "ejecuciones anteriores de aprendizaje borradas: {} (se conserva {keep})",
                    deleted.len()
                ),
            },
        );
    }
    HttpResponse::json(&serde_json::json!({
        "deleted": deleted,
        "kept": keep,
        "skipped": skipped,
    }))
}

struct DashboardState {
    session_id: String,
    started_at: DateTime<Utc>,
    dashboard_url: String,
    config: ConfigView,
    rules: Vec<RuleView>,
    bot: BotState,
    wallet: BTreeMap<String, f64>,
    wallet_updated_at: DateTime<Utc>,
    positions: HashMap<String, Position>,
    marks: HashMap<String, Mark>,
    trades: Vec<ClosedTrade>,
    equity_curve: Vec<EquityPoint>,
    markets: HashMap<String, MarketRow>,
    last_scan_symbols: HashSet<String>,
    scan: ScanState,
    events: VecDeque<EventView>,
    last_error: Option<ErrorInfo>,
    state_dir: PathBuf,
    log_dir: PathBuf,
    report_dir: PathBuf,
    analytics_path: PathBuf,
    reconciliation: ReconciliationHandle,
    risk: RiskHandle,
    /// Tasa de cada cotización habilitada hacia la moneda de valoración (quote_asset).
    fx_rates: HashMap<String, f64>,
}

impl DashboardState {
    fn convert_to_valuation(&self, amount: f64, quote: &str) -> f64 {
        if quote.is_empty() || quote.eq_ignore_ascii_case(&self.bot.quote_asset) {
            return amount;
        }
        let rate = self
            .fx_rates
            .get(&quote.to_uppercase())
            .copied()
            .filter(|rate| rate.is_finite() && *rate > 0.0)
            .unwrap_or(1.0);
        amount * rate
    }

    /// Cotizaciones habilitadas para operar (las que usa el scanner).
    fn quote_assets(&self) -> Vec<String> {
        if self.config.quote_assets.is_empty() {
            vec![self.bot.quote_asset.clone()]
        } else {
            self.config.quote_assets.clone()
        }
    }

    /// Todas las cotizaciones del exchange más las habilitadas y la de valoración.
    /// El efectivo de una cotización desactivada sigue formando parte del capital total.
    fn all_quote_assets(&self) -> Vec<String> {
        let mut quotes: Vec<String> = self
            .rules
            .iter()
            .map(|rule| rule.quote_asset.to_uppercase())
            .collect();
        quotes.extend(
            self.quote_assets()
                .into_iter()
                .map(|quote| quote.to_uppercase()),
        );
        quotes.push(self.bot.quote_asset.to_uppercase());
        quotes.sort();
        quotes.dedup();
        quotes
    }

    fn cash_value(&self) -> f64 {
        quote_cash_value(
            &self.wallet,
            &self.all_quote_assets(),
            &self.fx_rates,
            &self.bot.quote_asset,
        )
    }

    fn mark_price(&self, symbol: &str, fallback: f64) -> f64 {
        self.marks
            .get(symbol)
            .map(|m| m.price)
            .filter(|p| p.is_finite() && *p > 0.0)
            .unwrap_or(fallback)
    }

    fn positions_value(&self) -> f64 {
        self.positions
            .values()
            .map(|p| {
                let value = self.mark_price(&p.symbol, p.entry_price) * p.quantity;
                self.convert_to_valuation(value, p.quote_asset())
            })
            .sum()
    }

    fn realized_pnl_net(&self) -> f64 {
        self.trades
            .iter()
            .map(|t| self.convert_to_valuation(t.net_pnl_quote, t.resolved_quote_asset()))
            .sum()
    }

    fn open_entry_fees(&self) -> f64 {
        self.positions
            .values()
            .map(|p| {
                self.convert_to_valuation(
                    p.resolved_entry_fee(self.config.fee_pct),
                    p.quote_asset(),
                )
            })
            .sum()
    }
}

#[derive(Debug, Clone)]
struct Mark {
    price: f64,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct BotState {
    running: bool,
    started_at: Option<DateTime<Utc>>,
    stopped_at: Option<DateTime<Utc>>,
    stop_reason: Option<String>,
    paused: bool,
    paused_at: Option<DateTime<Utc>>,
    exchange: String,
    quote_asset: String,
    quote_assets: Vec<String>,
    base_url: String,
    fee_pct: f64,
    starting_balance: f64,
    tracked_symbols: usize,
    max_open_positions: usize,
    last_heartbeat_at: Option<DateTime<Utc>>,
    last_scan_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
struct ScanState {
    last_scan_at: Option<DateTime<Utc>>,
    scan_count: u64,
    tickers_received: usize,
    eligible: usize,
    candidates: usize,
    symbols: Vec<String>,
}

impl Serialize for ScanState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct View<'a> {
            last_scan_at: Option<DateTime<Utc>>,
            scan_count: u64,
            tickers_received: usize,
            eligible: usize,
            candidates: usize,
            symbols: &'a Vec<String>,
        }
        View {
            last_scan_at: self.last_scan_at,
            scan_count: self.scan_count,
            tickers_received: self.tickers_received,
            eligible: self.eligible,
            candidates: self.candidates,
            symbols: &self.symbols,
        }
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, Default)]
struct MarketRow {
    symbol: String,
    base_asset: String,
    price: f64,
    change_24h_pct: f64,
    quote_volume_24h: f64,
    base_volume_24h: f64,
    high_24h: f64,
    low_24h: f64,
    bid: f64,
    ask: f64,
    spread_pct: f64,
    rank_score: f64,
    candidate_at: Option<DateTime<Utc>>,
    analysis: Option<AnalysisRow>,
    analysis_rejected: Option<RejectionInfo>,
    filter: Option<FilterRow>,
    last_update_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
struct AnalysisRow {
    ts: DateTime<Utc>,
    price: f64,
    score: f64,
    trend: Trend,
    ema_fast: f64,
    ema_slow: f64,
    ema_trend: f64,
    rsi: f64,
    atr: f64,
    atr_pct: f64,
    volume_ratio: f64,
    momentum_pct: f64,
    change_24h_pct: f64,
    spread_pct: f64,
    candles_used: usize,
    reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RejectionInfo {
    ts: DateTime<Utc>,
    reason: String,
}

#[derive(Debug, Clone, Serialize)]
struct FilterRow {
    ts: DateTime<Utc>,
    status: String,
    reasons: Vec<String>,
    entry_price: Option<f64>,
    stop_loss: Option<f64>,
    take_profit: Option<f64>,
    quantity: Option<f64>,
    notional_quote: Option<f64>,
    risk_quote: Option<f64>,
    stop_loss_pct: Option<f64>,
    take_profit_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EquityPoint {
    ts: DateTime<Utc>,
    equity: f64,
    cash: f64,
    positions_value: f64,
    realized_pnl_net: f64,
    open_positions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClosedTrade {
    id: String,
    symbol: String,
    base_asset: String,
    exit_reason: ExitReason,
    quantity: f64,
    entry_price: f64,
    exit_price: f64,
    quote_invested: f64,
    quote_received: f64,
    entry_fee_quote: f64,
    exit_fee_quote: f64,
    fees_quote: f64,
    gross_pnl_quote: f64,
    gross_pnl_pct: f64,
    net_pnl_quote: f64,
    net_pnl_pct: f64,
    opened_at: DateTime<Utc>,
    closed_at: DateTime<Utc>,
    duration_secs: i64,
    score: f64,
    entry_slippage_pct: f64,
    exit_slippage_pct: f64,
    #[serde(default)]
    entry_spread_pct: f64,
    #[serde(default)]
    exit_spread_pct: f64,
    entry_order_id: String,
    exit_order_id: String,
    /// Cotización del par (EUR, USDC...). Los históricos antiguos lo deducen del símbolo.
    #[serde(default)]
    quote_asset: String,
}

impl ClosedTrade {
    fn resolved_quote_asset(&self) -> &str {
        if self.quote_asset.is_empty() {
            self.symbol
                .rsplit_once('-')
                .map(|(_, quote)| quote)
                .unwrap_or("")
        } else {
            &self.quote_asset
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct EventView {
    ts: DateTime<Utc>,
    agent: String,
    level: String,
    kind: String,
    summary: String,
    data: Value,
}

#[derive(Debug, Clone, Serialize)]
struct ErrorInfo {
    ts: DateTime<Utc>,
    agent: String,
    summary: String,
}

#[derive(Debug, Clone, Serialize)]
struct ConfigView {
    mode: String,
    saved_mode: String,
    live_configured: bool,
    live_api_key_masked: Option<String>,
    live_operator_id: Option<i64>,
    live_fee_pct: f64,
    exchange: String,
    exchange_name: String,
    saved_exchange: String,
    quote_asset: String,
    quote_assets: Vec<String>,
    base_url: String,
    fee_pct: f64,
    starting_quote: f64,
    paper_fee_pct: f64,
    scan_interval_secs: u64,
    sell_check_interval_secs: u64,
    heartbeat_interval_secs: u64,
    reconcile_interval_secs: u64,
    min_quote_volume: f64,
    max_candidates: usize,
    analysis_interval: String,
    analysis_candles: usize,
    min_score: f64,
    min_rsi: f64,
    max_rsi: f64,
    min_volume_ratio: f64,
    min_atr_pct: f64,
    max_atr_pct: f64,
    max_spread_pct: f64,
    max_slippage_pct: f64,
    require_uptrend: bool,
    max_open_positions: usize,
    max_new_positions_per_scan: usize,
    risk_per_trade_pct: f64,
    max_position_pct: f64,
    min_order_quote: f64,
    buy_buffer_pct: f64,
    stop_atr_multiplier: f64,
    min_stop_pct: f64,
    max_stop_pct: f64,
    risk_reward_ratio: f64,
    trailing_stop_pct: f64,
    breakeven_at_r: f64,
    cooldown_after_stop_minutes: u32,
    max_daily_loss_pct: f64,
    max_drawdown_pct: f64,
    max_portfolio_exposure_pct: f64,
    max_base_concentration_pct: f64,
    max_quote_concentration_pct: f64,
    max_correlation: f64,
}

#[derive(Debug, Clone, Serialize)]
struct RuleView {
    symbol: String,
    base_asset: String,
    quote_asset: String,
    status: String,
    tick_size: String,
    step_size: String,
    min_qty: f64,
    max_qty: f64,
    min_notional: f64,
    max_notional: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
struct SessionView {
    id: String,
    started_at: DateTime<Utc>,
    dashboard_url: String,
    state_dir: String,
    log_dir: String,
    report_dir: String,
}

#[derive(Debug, Clone, Serialize)]
struct BotView {
    running: bool,
    started_at: Option<DateTime<Utc>>,
    stopped_at: Option<DateTime<Utc>>,
    stop_reason: Option<String>,
    paused: bool,
    paused_at: Option<DateTime<Utc>>,
    next_scan_at: Option<DateTime<Utc>>,
    exchange: String,
    quote_asset: String,
    quote_assets: Vec<String>,
    base_url: String,
    fee_pct: f64,
    starting_balance: f64,
    tracked_symbols: usize,
    max_open_positions: usize,
    last_heartbeat_at: Option<DateTime<Utc>>,
    last_scan_at: Option<DateTime<Utc>>,
    last_error: Option<ErrorInfo>,
}

#[derive(Debug, Clone, Serialize)]
struct BalanceView {
    asset: String,
    free: f64,
}

#[derive(Debug, Clone, Serialize)]
struct WalletView {
    quote_asset: String,
    quote_assets: Vec<String>,
    quote_free: f64,
    balances: Vec<BalanceView>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
struct PositionView {
    id: String,
    symbol: String,
    base_asset: String,
    quote_asset: String,
    quantity: f64,
    entry_price: f64,
    mark_price: f64,
    mark_updated_at: DateTime<Utc>,
    market_value: f64,
    quote_invested: f64,
    entry_fee_quote: f64,
    entry_slippage_pct: f64,
    entry_spread_pct: f64,
    entry_reference_price: f64,
    stop_loss: f64,
    initial_stop_loss: f64,
    take_profit: f64,
    highest_price: f64,
    stop_loss_pct: f64,
    take_profit_pct: f64,
    trailing_stop_pct: f64,
    breakeven_at_r: f64,
    unrealized_pnl_gross: f64,
    unrealized_pnl_net: f64,
    unrealized_pnl_pct: f64,
    estimated_exit_fee_quote: f64,
    unrealized_if_closed_net: f64,
    unrealized_if_closed_pct: f64,
    distance_to_stop_pct: f64,
    distance_to_take_profit_pct: f64,
    range_position_pct: f64,
    initial_risk_quote: f64,
    opened_at: DateTime<Utc>,
    duration_secs: i64,
    score: f64,
    reasons: Vec<String>,
    entry_order_id: String,
    entry_client_order_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct MarketView {
    symbol: String,
    base_asset: String,
    quote_asset: String,
    price: f64,
    change_24h_pct: f64,
    quote_volume_24h: f64,
    base_volume_24h: f64,
    high_24h: f64,
    low_24h: f64,
    bid: f64,
    ask: f64,
    spread_pct: f64,
    rank_score: f64,
    candidate_at: Option<DateTime<Utc>>,
    in_last_scan: bool,
    analysis: Option<AnalysisRow>,
    analysis_rejected: Option<RejectionInfo>,
    filter: Option<FilterRow>,
    last_update_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
struct PerformanceView {
    starting_balance: f64,
    cash: f64,
    positions_value: f64,
    equity: f64,
    realized_pnl_net: f64,
    unrealized_pnl_net: f64,
    unrealized_pnl_gross: f64,
    unrealized_if_closed_net: f64,
    total_pnl_net: f64,
    total_return_pct: f64,
    total_trades: usize,
    wins: usize,
    losses: usize,
    win_rate_pct: f64,
    avg_win_quote: f64,
    avg_loss_quote: f64,
    gross_profit_quote: f64,
    gross_loss_quote: f64,
    profit_factor: Option<f64>,
    expectancy_quote: f64,
    best_trade_quote: Option<f64>,
    worst_trade_quote: Option<f64>,
    total_fees_quote: f64,
    today_pnl_net: f64,
    max_drawdown_pct: f64,
    current_drawdown_pct: f64,
    exposure_pct: f64,
    open_positions: usize,
    last_trade_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
struct DashboardSnapshot {
    generated_at: DateTime<Utc>,
    session: SessionView,
    config: ConfigView,
    rules: Vec<RuleView>,
    bot: BotView,
    wallet: WalletView,
    performance: PerformanceView,
    positions: Vec<PositionView>,
    markets: Vec<MarketView>,
    scan: ScanState,
    trades: Vec<ClosedTrade>,
    equity_curve: Vec<EquityPoint>,
    events: Vec<EventView>,
    api: ApiMetricsSnapshot,
    reconciliation: ReconciliationSnapshot,
    risk: RiskView,
}

#[derive(Debug, Clone, Serialize, Default)]
struct RiskView {
    auto_pause_reason: Option<String>,
    auto_pause_kind: Option<String>,
    active_cooldowns: BTreeMap<String, DateTime<Utc>>,
}

fn level_name(level: EventLevel) -> &'static str {
    match level {
        EventLevel::Info => "info",
        EventLevel::Warn => "warn",
        EventLevel::Error => "error",
    }
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

fn maybe_record_equity(state: &mut DashboardState, force: bool) {
    let now = Utc::now();
    let cash = normalize_zero(state.cash_value());
    let positions_value = normalize_zero(state.positions_value());
    let equity = normalize_zero(cash + positions_value);
    let realized = normalize_zero(state.realized_pnl_net());
    let open_positions = state.positions.len();

    let should_append = match state.equity_curve.last() {
        None => true,
        Some(last) => {
            let elapsed = (now - last.ts).num_seconds();
            let changed = (last.equity - equity).abs();
            force
                || elapsed >= 60
                || (elapsed >= 10 && (changed > 0.05 || changed > last.equity.abs() * 0.0005))
        }
    };
    if !should_append {
        return;
    }
    state.equity_curve.push(EquityPoint {
        ts: now,
        equity,
        cash,
        positions_value,
        realized_pnl_net: realized,
        open_positions,
    });
    if state.equity_curve.len() > MAX_EQUITY_POINTS {
        let remove = state.equity_curve.len() - MAX_EQUITY_POINTS;
        state.equity_curve.drain(0..remove);
    }
}

fn handle_event(state: &mut DashboardState, event: TradingEvent) {
    let ts = event.ts;
    let agent = event.agent.as_str().to_string();
    let level = level_name(event.level).to_string();
    let summary = event.summary();
    let data = serde_json::to_value(&event.event).unwrap_or(Value::Null);
    let kind = data
        .get("event")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    if event.level == EventLevel::Error {
        state.last_error = Some(ErrorInfo {
            ts,
            agent: agent.clone(),
            summary: summary.clone(),
        });
    }

    match event.event {
        Event::BotStarted {
            exchange,
            quote_asset,
            base_url,
            fee_pct,
            starting_balance,
            max_open_positions,
            scan_interval_secs: _,
            sell_check_interval_secs: _,
            tracked_symbols,
            dashboard_url,
            ..
        } => {
            state.bot.running = true;
            state.bot.started_at = Some(ts);
            state.bot.stopped_at = None;
            state.bot.stop_reason = None;
            // No se toca `paused`: al arrancar puede haber una pausa persistente de riesgo.
            state.bot.exchange = exchange;
            state.bot.quote_asset = quote_asset;
            state.bot.base_url = base_url;
            state.bot.fee_pct = fee_pct;
            state.bot.starting_balance = starting_balance;
            state.bot.max_open_positions = max_open_positions;
            state.bot.tracked_symbols = tracked_symbols;
            state.dashboard_url = dashboard_url;
        }
        Event::BotStopped { reason, .. } => {
            state.bot.running = false;
            state.bot.stopped_at = Some(ts);
            state.bot.stop_reason = Some(reason);
        }
        Event::BotPaused { .. } => {
            state.bot.paused = true;
            state.bot.paused_at = Some(ts);
        }
        Event::BotResumed { .. } => {
            state.bot.paused = false;
            state.bot.paused_at = None;
        }
        Event::ReconciliationChecked { .. } => {}
        Event::RiskAutoPaused { .. } => {
            state.bot.paused = true;
            if state.bot.paused_at.is_none() {
                state.bot.paused_at = Some(ts);
            }
        }
        Event::ScanCompleted {
            tickers_received,
            eligible,
            candidates,
            symbols,
        } => {
            state.scan = ScanState {
                last_scan_at: Some(ts),
                scan_count: state.scan.scan_count + 1,
                tickers_received,
                eligible,
                candidates,
                symbols: symbols.clone(),
            };
            state.last_scan_symbols = symbols.into_iter().collect();
            state.bot.last_scan_at = Some(ts);
        }
        Event::CandidateSelected {
            symbol,
            base_asset,
            price,
            change_24h_pct,
            quote_volume_24h,
            base_volume_24h,
            high_24h,
            low_24h,
            bid,
            ask,
            spread_pct,
            rank_score,
        } => {
            let row = state.markets.entry(symbol.clone()).or_default();
            row.symbol = symbol;
            row.base_asset = base_asset;
            row.price = price;
            row.change_24h_pct = change_24h_pct;
            row.quote_volume_24h = quote_volume_24h;
            row.base_volume_24h = base_volume_24h;
            row.high_24h = high_24h;
            row.low_24h = low_24h;
            row.bid = bid;
            row.ask = ask;
            row.spread_pct = spread_pct;
            row.rank_score = rank_score;
            row.candidate_at = Some(ts);
            row.analysis = None;
            row.analysis_rejected = None;
            row.filter = None;
            row.last_update_at = Some(ts);
        }
        Event::AnalysisCompleted {
            symbol,
            price,
            score,
            trend,
            ema_fast,
            ema_slow,
            ema_trend,
            rsi,
            atr,
            atr_pct,
            volume_ratio,
            momentum_pct,
            change_24h_pct,
            spread_pct,
            candles_used,
            reasons,
        } => {
            let row = state.markets.entry(symbol.clone()).or_default();
            row.symbol = symbol.clone();
            if row.base_asset.is_empty() {
                row.base_asset = symbol
                    .split_once('-')
                    .map(|(b, _)| b.to_string())
                    .unwrap_or_default();
            }
            row.price = price;
            row.change_24h_pct = change_24h_pct;
            row.spread_pct = spread_pct;
            row.analysis_rejected = None;
            row.filter = None;
            row.analysis = Some(AnalysisRow {
                ts,
                price,
                score,
                trend,
                ema_fast,
                ema_slow,
                ema_trend,
                rsi,
                atr,
                atr_pct,
                volume_ratio,
                momentum_pct,
                change_24h_pct,
                spread_pct,
                candles_used,
                reasons,
            });
            row.last_update_at = Some(ts);
        }
        Event::AnalysisRejected { symbol, reason } => {
            let row = state.markets.entry(symbol.clone()).or_default();
            row.symbol = symbol.clone();
            if row.base_asset.is_empty() {
                row.base_asset = symbol
                    .split_once('-')
                    .map(|(b, _)| b.to_string())
                    .unwrap_or_default();
            }
            row.analysis = None;
            row.analysis_rejected = Some(RejectionInfo { ts, reason });
            row.filter = None;
            row.last_update_at = Some(ts);
        }
        Event::FilterRejected {
            symbol,
            reasons,
            score: _,
        } => {
            let row = state.markets.entry(symbol.clone()).or_default();
            row.symbol = symbol;
            row.filter = Some(FilterRow {
                ts,
                status: "rejected".to_string(),
                reasons,
                entry_price: None,
                stop_loss: None,
                take_profit: None,
                quantity: None,
                notional_quote: None,
                risk_quote: None,
                stop_loss_pct: None,
                take_profit_pct: None,
            });
            row.last_update_at = Some(ts);
        }
        Event::FilterAccepted {
            symbol,
            entry_price,
            stop_loss,
            take_profit,
            quantity,
            notional_quote,
            risk_quote,
            stop_loss_pct,
            take_profit_pct,
            ..
        } => {
            let row = state.markets.entry(symbol.clone()).or_default();
            row.symbol = symbol;
            row.filter = Some(FilterRow {
                ts,
                status: "accepted".to_string(),
                reasons: Vec::new(),
                entry_price: Some(entry_price),
                stop_loss: Some(stop_loss),
                take_profit: Some(take_profit),
                quantity: Some(quantity),
                notional_quote: Some(notional_quote),
                risk_quote: Some(risk_quote),
                stop_loss_pct: Some(stop_loss_pct),
                take_profit_pct: Some(take_profit_pct),
            });
            row.last_update_at = Some(ts);
        }
        Event::BuyRejected { symbol, reason } => {
            let row = state.markets.entry(symbol.clone()).or_default();
            row.symbol = symbol;
            match row.filter.as_mut() {
                Some(filter) => {
                    filter.status = "buy_rejected".to_string();
                    filter.ts = ts;
                    filter.reasons.push(reason);
                }
                None => {
                    row.filter = Some(FilterRow {
                        ts,
                        status: "buy_rejected".to_string(),
                        reasons: vec![reason],
                        entry_price: None,
                        stop_loss: None,
                        take_profit: None,
                        quantity: None,
                        notional_quote: None,
                        risk_quote: None,
                        stop_loss_pct: None,
                        take_profit_pct: None,
                    });
                }
            }
            row.last_update_at = Some(ts);
        }
        Event::PositionOpened { position } => {
            let symbol = position.symbol.clone();
            state.marks.insert(
                symbol.clone(),
                Mark {
                    price: position.entry_price,
                    updated_at: ts,
                },
            );
            if let Some(row) = state.markets.get_mut(&symbol) {
                if let Some(filter) = row.filter.as_mut() {
                    filter.status = "executed".to_string();
                }
                row.last_update_at = Some(ts);
            }
            state.positions.insert(symbol, position);
        }
        Event::PositionUpdated {
            symbol,
            new_stop_loss,
            highest_price,
            ..
        } => {
            if let Some(position) = state.positions.get_mut(&symbol) {
                position.stop_loss = new_stop_loss;
                position.highest_price = highest_price;
            }
        }
        Event::PositionReduced {
            symbol,
            remaining_quantity,
            exit_price,
            ..
        } => {
            if let Some(position) = state.positions.get_mut(&symbol) {
                let old_quantity = position.quantity;
                if old_quantity > 0.0 {
                    let remain_ratio = (remaining_quantity / old_quantity).clamp(0.0, 1.0);
                    position.quote_invested *= remain_ratio;
                    position.entry_fee_quote *= remain_ratio;
                }
                position.quantity = remaining_quantity;
            }
            state.marks.insert(
                symbol,
                Mark {
                    price: exit_price,
                    updated_at: ts,
                },
            );
        }
        Event::PositionMarked { symbol, price, .. } => {
            state.marks.insert(
                symbol,
                Mark {
                    price,
                    updated_at: ts,
                },
            );
        }
        Event::PositionClosed {
            symbol,
            base_asset,
            score,
            exit_reason,
            quantity_sold,
            original_quantity: _,
            entry_price,
            exit_price,
            entry_slippage_pct,
            exit_slippage_pct,
            exit_spread_pct,
            gross_pnl_quote,
            gross_pnl_pct,
            entry_fee_quote,
            exit_fee_quote,
            fees_quote,
            net_pnl_quote,
            net_pnl_pct,
            quote_invested,
            quote_received,
            opened_at,
            closed_at,
            entry_order_id,
            exit_order_id,
        } => {
            let entry_spread_pct = state
                .positions
                .get(&symbol)
                .map(|p| p.entry_spread_pct)
                .unwrap_or(0.0);
            let quote_asset = symbol
                .rsplit_once('-')
                .map(|(_, quote)| quote.to_string())
                .unwrap_or_default();
            state.positions.remove(&symbol);
            state.marks.remove(&symbol);
            state.trades.push(ClosedTrade {
                id: entry_order_id.clone(),
                symbol,
                base_asset,
                exit_reason,
                quantity: quantity_sold,
                entry_price,
                exit_price,
                quote_invested,
                quote_received,
                entry_fee_quote,
                exit_fee_quote,
                fees_quote,
                gross_pnl_quote,
                gross_pnl_pct,
                net_pnl_quote,
                net_pnl_pct,
                opened_at,
                closed_at,
                duration_secs: (closed_at - opened_at).num_seconds().max(0),
                score,
                entry_slippage_pct,
                exit_slippage_pct,
                entry_spread_pct,
                exit_spread_pct,
                entry_order_id,
                exit_order_id,
                quote_asset,
            });
        }
        Event::Heartbeat { quote_balances, .. } => {
            state.bot.last_heartbeat_at = Some(ts);
            if !quote_balances.is_empty() {
                for (asset, balance) in quote_balances {
                    state.wallet.insert(asset.clone(), balance);
                }
                state.wallet_updated_at = ts;
            }
        }
        other => {
            let _ = other;
        }
    }

    if kind != "position_marked" {
        state.events.push_back(EventView {
            ts,
            agent,
            level,
            kind,
            summary,
            data,
        });
        while state.events.len() > MAX_EVENTS {
            state.events.pop_front();
        }
    }
}

fn build_position_views(state: &DashboardState) -> Vec<PositionView> {
    let now = Utc::now();
    let fee_pct = state.config.fee_pct;
    let mut views: Vec<PositionView> = state
        .positions
        .values()
        .map(|p| {
            let mark = state.mark_price(&p.symbol, p.entry_price);
            let mark_updated_at = state
                .marks
                .get(&p.symbol)
                .map(|m| m.updated_at)
                .unwrap_or(p.opened_at);
            let entry_fee = p.resolved_entry_fee(fee_pct);
            let quote_invested = p.resolved_quote_invested(fee_pct);
            let market_value = mark * p.quantity;
            let gross = (mark - p.entry_price) * p.quantity;
            let exit_fee_est = market_value * fee_pct / 100.0;
            // PnL abierto neto de la comisión de entrada ya pagada (coherente con el capital).
            let net = gross - entry_fee;
            let net_pct = if quote_invested > 0.0 {
                net / quote_invested * 100.0
            } else {
                0.0
            };
            let net_if_closed = gross - entry_fee - exit_fee_est;
            let net_if_closed_pct = if quote_invested > 0.0 {
                net_if_closed / quote_invested * 100.0
            } else {
                0.0
            };
            let range = p.take_profit - p.stop_loss;
            let range_position_pct = if range > 0.0 {
                ((mark - p.stop_loss) / range * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            PositionView {
                id: p.id.clone(),
                symbol: p.symbol.clone(),
                base_asset: p.base_asset.clone(),
                quote_asset: p.quote_asset().to_string(),
                quantity: p.quantity,
                entry_price: p.entry_price,
                mark_price: mark,
                mark_updated_at,
                market_value,
                quote_invested,
                entry_fee_quote: entry_fee,
                entry_slippage_pct: p.entry_slippage_pct,
                entry_spread_pct: p.entry_spread_pct,
                entry_reference_price: p.entry_reference_price,
                stop_loss: p.stop_loss,
                initial_stop_loss: p.initial_stop_loss,
                take_profit: p.take_profit,
                highest_price: p.highest_price,
                stop_loss_pct: p.stop_loss_pct,
                take_profit_pct: p.take_profit_pct,
                trailing_stop_pct: p.trailing_stop_pct,
                breakeven_at_r: p.breakeven_at_r,
                unrealized_pnl_gross: gross,
                unrealized_pnl_net: net,
                unrealized_pnl_pct: net_pct,
                estimated_exit_fee_quote: exit_fee_est,
                unrealized_if_closed_net: net_if_closed,
                unrealized_if_closed_pct: net_if_closed_pct,
                distance_to_stop_pct: if mark > 0.0 {
                    (mark - p.stop_loss) / mark * 100.0
                } else {
                    0.0
                },
                distance_to_take_profit_pct: if mark > 0.0 {
                    (p.take_profit - mark) / mark * 100.0
                } else {
                    0.0
                },
                range_position_pct,
                initial_risk_quote: p.risk_per_unit() * p.quantity,
                opened_at: p.opened_at,
                duration_secs: (now - p.opened_at).num_seconds().max(0),
                score: p.score,
                reasons: p.reasons.clone(),
                entry_order_id: p.entry_order_id.clone(),
                entry_client_order_id: p.entry_client_order_id.clone(),
            }
        })
        .collect();
    views.sort_by_key(|a| std::cmp::Reverse(a.opened_at));
    views
}

fn compute_performance(state: &DashboardState, positions: &[PositionView]) -> PerformanceView {
    let starting_balance = state.bot.starting_balance;
    let cash = normalize_zero(state.cash_value());
    let positions_value: f64 = normalize_zero(
        positions
            .iter()
            .map(|p| state.convert_to_valuation(p.market_value, &p.quote_asset))
            .sum(),
    );
    let equity = cash + positions_value;
    let realized: f64 = normalize_zero(
        state
            .trades
            .iter()
            .map(|t| state.convert_to_valuation(t.net_pnl_quote, t.resolved_quote_asset()))
            .sum(),
    );
    let unrealized_net: f64 = normalize_zero(
        positions
            .iter()
            .map(|p| state.convert_to_valuation(p.unrealized_pnl_net, &p.quote_asset))
            .sum(),
    );
    let unrealized_gross: f64 = normalize_zero(
        positions
            .iter()
            .map(|p| state.convert_to_valuation(p.unrealized_pnl_gross, &p.quote_asset))
            .sum(),
    );
    let unrealized_if_closed: f64 = normalize_zero(
        positions
            .iter()
            .map(|p| state.convert_to_valuation(p.unrealized_if_closed_net, &p.quote_asset))
            .sum(),
    );
    // PnL operativo: realizado + abierto neto. No depende de depósitos ni retiradas.
    let total_pnl = normalize_zero(realized + unrealized_net);
    let trading_equity = normalize_zero(starting_balance + total_pnl);
    let risk = state.risk.snapshot();

    let total_trades = state.trades.len();
    let wins = state
        .trades
        .iter()
        .filter(|t| t.net_pnl_quote > 0.0)
        .count();
    let losses = state
        .trades
        .iter()
        .filter(|t| t.net_pnl_quote < 0.0)
        .count();
    let gross_profit: f64 = normalize_zero(
        state
            .trades
            .iter()
            .filter(|t| t.net_pnl_quote > 0.0)
            .map(|t| state.convert_to_valuation(t.net_pnl_quote, t.resolved_quote_asset()))
            .sum(),
    );
    let gross_loss: f64 = normalize_zero(
        state
            .trades
            .iter()
            .filter(|t| t.net_pnl_quote < 0.0)
            .map(|t| state.convert_to_valuation(-t.net_pnl_quote, t.resolved_quote_asset()))
            .sum(),
    );
    let profit_factor = if gross_loss > 0.0 {
        Some(gross_profit / gross_loss)
    } else if gross_profit > 0.0 {
        None
    } else {
        Some(0.0)
    };
    let today = Utc::now().date_naive();
    let today_text = today.format("%Y-%m-%d").to_string();
    // PnL de hoy = variación del capital operativo desde el inicio del día:
    // incluye operaciones cerradas y la variación de las posiciones abiertas.
    let today_pnl: f64 = match (risk.day.as_deref(), risk.day_start_trading_equity) {
        (Some(day), Some(day_start)) if day == today_text => {
            normalize_zero(trading_equity - day_start)
        }
        _ => normalize_zero(
            state
                .trades
                .iter()
                .filter(|t| t.closed_at.date_naive() == today)
                .map(|t| state.convert_to_valuation(t.net_pnl_quote, t.resolved_quote_asset()))
                .sum(),
        ),
    };
    let best = state
        .trades
        .iter()
        .map(|t| state.convert_to_valuation(t.net_pnl_quote, t.resolved_quote_asset()))
        .fold(None, |acc: Option<f64>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        });
    let worst = state
        .trades
        .iter()
        .map(|t| state.convert_to_valuation(t.net_pnl_quote, t.resolved_quote_asset()))
        .fold(None, |acc: Option<f64>, v| {
            Some(acc.map_or(v, |a| a.min(v)))
        });
    let last_trade_at = state.trades.iter().map(|t| t.closed_at).max();
    let total_fees = normalize_zero(
        state
            .trades
            .iter()
            .map(|t| state.convert_to_valuation(t.fees_quote, t.resolved_quote_asset()))
            .sum::<f64>()
            + state.open_entry_fees(),
    );

    // Drawdown sobre el capital operativo persistido: sobrevive a reinicios y no cuenta depósitos.
    let peak = risk
        .peak_trading_equity
        .filter(|v| v.is_finite())
        .unwrap_or(starting_balance)
        .max(starting_balance)
        .max(trading_equity)
        .max(0.0);
    let current_drawdown = if peak > 0.0 {
        ((peak - trading_equity) / peak * 100.0).max(0.0)
    } else {
        0.0
    };
    let max_drawdown = risk.max_drawdown_pct.max(current_drawdown);

    PerformanceView {
        starting_balance,
        cash,
        positions_value,
        equity,
        realized_pnl_net: realized,
        unrealized_pnl_net: unrealized_net,
        unrealized_pnl_gross: unrealized_gross,
        unrealized_if_closed_net: unrealized_if_closed,
        total_pnl_net: total_pnl,
        total_return_pct: if starting_balance > 0.0 {
            total_pnl / starting_balance * 100.0
        } else {
            0.0
        },
        total_trades,
        wins,
        losses,
        win_rate_pct: if total_trades > 0 {
            wins as f64 / total_trades as f64 * 100.0
        } else {
            0.0
        },
        avg_win_quote: if wins > 0 {
            gross_profit / wins as f64
        } else {
            0.0
        },
        avg_loss_quote: if losses > 0 {
            -gross_loss / losses as f64
        } else {
            0.0
        },
        gross_profit_quote: gross_profit,
        gross_loss_quote: gross_loss,
        profit_factor,
        expectancy_quote: if total_trades > 0 {
            realized / total_trades as f64
        } else {
            0.0
        },
        best_trade_quote: best,
        worst_trade_quote: worst,
        total_fees_quote: total_fees,
        today_pnl_net: today_pnl,
        max_drawdown_pct: max_drawdown,
        current_drawdown_pct: current_drawdown,
        exposure_pct: if equity > 0.0 {
            positions_value / equity * 100.0
        } else {
            0.0
        },
        open_positions: state.positions.len(),
        last_trade_at,
    }
}

fn build_snapshot(state: &DashboardState, api: ApiMetricsSnapshot) -> DashboardSnapshot {
    let positions = build_position_views(state);
    let performance = compute_performance(state, &positions);

    let mut markets: Vec<MarketView> = state
        .markets
        .values()
        .map(|row| MarketView {
            symbol: row.symbol.clone(),
            base_asset: row.base_asset.clone(),
            quote_asset: row
                .symbol
                .rsplit_once('-')
                .map(|(_, quote)| quote.to_uppercase())
                .unwrap_or_default(),
            price: row.price,
            change_24h_pct: row.change_24h_pct,
            quote_volume_24h: row.quote_volume_24h,
            base_volume_24h: row.base_volume_24h,
            high_24h: row.high_24h,
            low_24h: row.low_24h,
            bid: row.bid,
            ask: row.ask,
            spread_pct: row.spread_pct,
            rank_score: row.rank_score,
            candidate_at: row.candidate_at,
            in_last_scan: state.last_scan_symbols.contains(&row.symbol),
            analysis: row.analysis.clone(),
            analysis_rejected: row.analysis_rejected.clone(),
            filter: row.filter.clone(),
            last_update_at: row.last_update_at,
        })
        .collect();
    markets.sort_by(|a, b| {
        let sa = a.analysis.as_ref().map(|x| x.score).unwrap_or(-1.0);
        let sb = b.analysis.as_ref().map(|x| x.score).unwrap_or(-1.0);
        sb.partial_cmp(&sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.quote_volume_24h
                    .partial_cmp(&a.quote_volume_24h)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let quote_assets = state.quote_assets();
    let all_quote_assets = state.all_quote_assets();
    let balances: Vec<BalanceView> = state
        .wallet
        .iter()
        .filter(|(asset, free)| all_quote_assets.contains(asset) || **free > 1e-12)
        .map(|(asset, free)| BalanceView {
            asset: asset.clone(),
            free: *free,
        })
        .collect();

    let next_scan_at = if state.bot.paused {
        None
    } else {
        state.bot.last_scan_at.and_then(|last| {
            i64::try_from(state.config.scan_interval_secs)
                .ok()
                .and_then(chrono::TimeDelta::try_seconds)
                .map(|interval| last + interval)
        })
    };

    DashboardSnapshot {
        generated_at: Utc::now(),
        session: SessionView {
            id: state.session_id.clone(),
            started_at: state.started_at,
            dashboard_url: state.dashboard_url.clone(),
            state_dir: state.state_dir.display().to_string(),
            log_dir: state.log_dir.display().to_string(),
            report_dir: state.report_dir.display().to_string(),
        },
        config: state.config.clone(),
        rules: state.rules.clone(),
        bot: BotView {
            running: state.bot.running,
            started_at: state.bot.started_at,
            stopped_at: state.bot.stopped_at,
            stop_reason: state.bot.stop_reason.clone(),
            paused: state.bot.paused,
            paused_at: state.bot.paused_at,
            next_scan_at,
            exchange: state.bot.exchange.clone(),
            quote_asset: state.bot.quote_asset.clone(),
            quote_assets: quote_assets.clone(),
            base_url: state.bot.base_url.clone(),
            fee_pct: state.bot.fee_pct,
            starting_balance: state.bot.starting_balance,
            tracked_symbols: state.bot.tracked_symbols,
            max_open_positions: state.bot.max_open_positions,
            last_heartbeat_at: state.bot.last_heartbeat_at,
            last_scan_at: state.bot.last_scan_at,
            last_error: state.last_error.clone(),
        },
        wallet: WalletView {
            quote_asset: state.bot.quote_asset.clone(),
            quote_assets: all_quote_assets,
            quote_free: state.cash_value(),
            balances,
            updated_at: state.wallet_updated_at,
        },
        performance,
        positions,
        markets,
        scan: state.scan.clone(),
        trades: state.trades.iter().rev().cloned().collect(),
        equity_curve: state.equity_curve.clone(),
        events: state.events.iter().rev().cloned().collect(),
        api,
        reconciliation: state.reconciliation.snapshot(),
        risk: {
            let snapshot = state.risk.snapshot();
            RiskView {
                auto_pause_reason: snapshot.auto_pause.as_ref().map(|p| p.reason.clone()),
                auto_pause_kind: snapshot.auto_pause.as_ref().map(|p| p.kind.clone()),
                active_cooldowns: state.risk.active_cooldowns(),
            }
        },
    }
}

fn read_json_value(path: &Path) -> Option<Value> {
    let data = std::fs::read_to_string(path).ok()?;
    if data.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&data).ok()
}

fn read_jsonl_values(path: &Path) -> Vec<Value> {
    let Ok(data) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    data.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

/// Lee las ejecuciones de `scripts/learning.py` y las agrupa por generación.
fn load_learning_view(learning_dir: &Path) -> Value {
    let mut run_dirs: Vec<PathBuf> = std::fs::read_dir(learning_dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.is_dir() && path.join("run.json").is_file())
                .collect()
        })
        .unwrap_or_default();
    run_dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    let mut runs = Vec::new();
    for dir in run_dirs.into_iter().take(20) {
        let id = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let run = read_json_value(&dir.join("run.json")).unwrap_or(Value::Null);
        let best = read_json_value(&dir.join("best.json")).unwrap_or(Value::Null);
        let best_config = read_json_value(&dir.join("best-config.json")).unwrap_or(Value::Null);
        let history = read_jsonl_values(&dir.join("history.jsonl"));
        let lineage = read_jsonl_values(&dir.join("lineage.jsonl"));

        let history_by_generation: HashMap<i64, Value> = history
            .iter()
            .filter_map(|entry| {
                entry
                    .get("generation")
                    .and_then(Value::as_i64)
                    .map(|generation| (generation, entry.clone()))
            })
            .collect();

        let mut grouped: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
        for record in lineage {
            let generation = record
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            grouped.entry(generation).or_default().push(record);
        }

        let mut generations = Vec::new();
        for (generation, mut candidates) in grouped {
            candidates.sort_by(|a, b| {
                let fa = a
                    .get("fitness")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::NEG_INFINITY);
                let fb = b
                    .get("fitness")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::NEG_INFINITY);
                fb.partial_cmp(&fa).unwrap_or(std::cmp::Ordering::Equal)
            });
            let hist = history_by_generation.get(&generation);
            generations.push(serde_json::json!({
                "generation": generation,
                "window_seconds": hist.and_then(|h| h.get("window_seconds")).cloned().unwrap_or(Value::Null),
                "best_id": hist.and_then(|h| h.get("best_id")).cloned().unwrap_or(Value::Null),
                "ts": hist.and_then(|h| h.get("ts")).cloned().unwrap_or(Value::Null),
                "candidates": candidates,
            }));
        }
        generations.reverse();

        runs.push(serde_json::json!({
            "id": id,
            "run": run,
            "best": best,
            "best_config": best_config,
            "generations": generations,
        }));
    }

    serde_json::json!({
        "learning_dir": learning_dir.display().to_string(),
        "runs": runs,
    })
}

async fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    let data = serde_json::to_string_pretty(value)?;
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, data)
        .await
        .with_context(|| format!("no se pudo escribir {}", tmp.display()))?;
    tokio::fs::rename(&tmp, path)
        .await
        .with_context(|| format!("no se pudo guardar {}", path.display()))?;
    Ok(())
}

async fn persist_analytics(path: &Path, trades: &[ClosedTrade], equity_curve: &[EquityPoint]) {
    let file = AnalyticsFile {
        trades: trades.to_vec(),
        equity_curve: equity_curve.to_vec(),
    };
    if let Err(error) = write_json_atomic(path, &file).await {
        tracing::warn!("no se pudo guardar analytics.json: {error:#}");
    }
}

async fn flush_outputs(
    state: &SharedState,
    metrics: &ApiMetrics,
    report_dir: &Path,
    write_report: bool,
) {
    let (analytics_path, trades, equity_curve) = {
        let s = state.read().await;
        (
            s.analytics_path.clone(),
            s.trades.clone(),
            s.equity_curve.clone(),
        )
    };
    persist_analytics(&analytics_path, &trades, &equity_curve).await;
    let _ = metrics.persist(&report_dir.join("api_metrics.json")).await;

    if write_report {
        let snapshot = {
            let s = state.read().await;
            build_snapshot(&s, metrics.snapshot())
        };
        let session_id = snapshot.session.id.clone();
        let path = report_dir.join(format!("session-{session_id}.json"));
        if let Err(error) = write_json_atomic(&path, &snapshot).await {
            tracing::warn!("no se pudo guardar el informe de sesión: {error:#}");
        }
        let latest = report_dir.join("session-latest.json");
        if let Err(error) = write_json_atomic(&latest, &snapshot).await {
            tracing::warn!("no se pudo guardar session-latest.json: {error:#}");
        }
    }
}

async fn process_event(state: &SharedState, broker: &Arc<dyn Broker>, event: TradingEvent) -> bool {
    let closed = matches!(event.event, Event::PositionClosed { .. });
    let affects_wallet = matches!(
        event.event,
        Event::PositionOpened { .. } | Event::PositionClosed { .. } | Event::PositionReduced { .. }
    );
    // El saldo se lee antes de aplicar el evento para que la posición y la caja cambien
    // a la vez: así la curva de capital nunca registra un valor intermedio inflado.
    let fresh_balances = if affects_wallet {
        match broker.balances().await {
            Ok(balances) => Some(balances),
            Err(error) => {
                tracing::warn!(
                    "dashboard: no se pudo refrescar el saldo tras la operación: {error:#}"
                );
                None
            }
        }
    } else {
        None
    };
    let mut s = state.write().await;
    if let Some(balances) = fresh_balances {
        s.wallet = balances;
        s.wallet_updated_at = Utc::now();
    }
    handle_event(&mut s, event);
    if affects_wallet {
        maybe_record_equity(&mut s, true);
    }
    drop(s);
    closed
}

#[allow(clippy::too_many_arguments)]
fn merge_fx_rates(
    quote_assets: &[String],
    valuation: &str,
    fetched: &HashMap<String, f64>,
    previous: &HashMap<String, f64>,
    same_valuation: bool,
) -> HashMap<String, f64> {
    let valuation = valuation.to_uppercase();
    let mut rates = HashMap::new();
    rates.insert(valuation.clone(), 1.0);
    let valid = |rate: f64| rate.is_finite() && rate > 0.0;
    for quote in quote_assets {
        let quote = quote.trim().to_uppercase();
        if quote.is_empty() || quote == valuation {
            continue;
        }
        let fresh = fetched.get(&quote).copied().filter(|rate| valid(*rate));
        let stale = if same_valuation {
            previous.get(&quote).copied().filter(|rate| valid(*rate))
        } else {
            let quote_rate = previous.get(&quote).copied().filter(|rate| valid(*rate));
            let valuation_rate = previous
                .get(&valuation)
                .copied()
                .filter(|rate| valid(*rate));
            quote_rate
                .zip(valuation_rate)
                .map(|(quote, val)| quote / val)
        };
        if let Some(rate) = fresh.or(stale) {
            rates.insert(quote, rate);
        }
    }
    rates
}

async fn refresh_fx_rates(
    state: &SharedState,
    market: &Arc<dyn MarketData>,
    rules: &ExchangeInfo,
    previous_valuation: &str,
) {
    let (quote_assets, valuation, previous_rates) = {
        let s = state.read().await;
        (
            s.all_quote_assets(),
            s.bot.quote_asset.clone(),
            s.fx_rates.clone(),
        )
    };
    let mut requests: Vec<(String, String, bool)> = Vec::new();
    for quote in &quote_assets {
        if quote.eq_ignore_ascii_case(&valuation) {
            continue;
        }
        if let Some((symbol, invert)) = rules.conversion_symbol(quote, &valuation) {
            requests.push((quote.clone(), symbol, invert));
        }
    }
    let mut fetched = HashMap::new();
    if !requests.is_empty() {
        let symbols: Vec<String> = requests
            .iter()
            .map(|(_, symbol, _)| symbol.clone())
            .collect();
        match market.prices(&symbols).await {
            Ok(prices) => {
                for (quote, symbol, invert) in requests {
                    if let Some(price) = prices
                        .get(&symbol)
                        .copied()
                        .filter(|price| price.is_finite() && *price > 0.0)
                    {
                        let rate = if invert { 1.0 / price } else { price };
                        fetched.insert(quote.to_uppercase(), rate);
                    }
                }
            }
            Err(error) => {
                tracing::warn!("no se pudieron refrescar los tipos de cambio: {error}");
            }
        }
    }
    // Si falla la API o falta un par, se conservan las últimas tasas válidas de la misma
    // valoración; al cambiar de valoración no se arrastra ninguna tasa antigua.
    let rates = merge_fx_rates(
        &quote_assets,
        &valuation,
        &fetched,
        &previous_rates,
        previous_valuation.eq_ignore_ascii_case(&valuation),
    );
    let missing: Vec<String> = quote_assets
        .iter()
        .filter(|quote| !rates.contains_key(&quote.to_uppercase()))
        .cloned()
        .collect();
    if !missing.is_empty() {
        tracing::warn!(
            "faltan tasas FX hacia {valuation} para {}; esas cotizaciones no se valorarán correctamente",
            missing.join(", ")
        );
    }
    state.write().await.fx_rates = rates;
}

#[allow(clippy::too_many_arguments)]
async fn run_state_loop(
    state: SharedState,
    mut rx: broadcast::Receiver<TradingEvent>,
    broker: Arc<dyn Broker>,
    metrics: ApiMetrics,
    report_dir: PathBuf,
    mut shutdown: watch::Receiver<bool>,
    risk: RiskHandle,
    market: Arc<dyn MarketData>,
    rules: Arc<ExchangeInfo>,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_flush = Instant::now();
    let mut last_fx_refresh = Instant::now();
    let mut lagged: u64 = 0;
    // En live cada lectura de saldo es una llamada privada a Bitvavo; se espacia más.
    let balance_interval = if state.read().await.config.mode == "live" {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(5)
    };
    let mut last_balance_refresh = Instant::now()
        .checked_sub(balance_interval)
        .unwrap_or_else(Instant::now);

    loop {
        tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            received = rx.recv() => {
                match received {
                    Ok(event) => {
                        let closed = process_event(&state, &broker, event).await;
                        if closed {
                            let (path, trades, curve) = {
                                let s = state.read().await;
                                (s.analytics_path.clone(), s.trades.clone(), s.equity_curve.clone())
                            };
                            persist_analytics(&path, &trades, &curve).await;
                            last_flush = Instant::now();
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        lagged = lagged.saturating_add(skipped);
                        tracing::warn!("dashboard perdió {skipped} eventos del bus (total {lagged})");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                if last_balance_refresh.elapsed() >= balance_interval {
                    if let Ok(balances) = broker.balances().await {
                        let mut s = state.write().await;
                        s.wallet = balances;
                        s.wallet_updated_at = Utc::now();
                        maybe_record_equity(&mut s, false);
                    }
                    last_balance_refresh = Instant::now();
                }
                if last_fx_refresh.elapsed() >= Duration::from_secs(60) {
                    let previous_valuation = state.read().await.bot.quote_asset.clone();
                    refresh_fx_rates(&state, &market, &rules, &previous_valuation).await;
                    last_fx_refresh = Instant::now();
                }
                if last_flush.elapsed() >= Duration::from_secs(15) {
                    risk.checkpoint();
                    flush_outputs(&state, &metrics, &report_dir, false).await;
                    last_flush = Instant::now();
                }
            }
        }
    }

    // Drena los eventos pendientes (por ejemplo BotStopped) antes del volcado final.
    while let Ok(event) = rx.try_recv() {
        let closed = process_event(&state, &broker, event).await;
        if closed {
            let (path, trades, curve) = {
                let s = state.read().await;
                (
                    s.analytics_path.clone(),
                    s.trades.clone(),
                    s.equity_curve.clone(),
                )
            };
            persist_analytics(&path, &trades, &curve).await;
        }
    }
    if let Ok(balances) = broker.balances().await {
        let mut s = state.write().await;
        s.wallet = balances;
        s.wallet_updated_at = Utc::now();
        maybe_record_equity(&mut s, true);
    }
    risk.checkpoint();
    flush_outputs(&state, &metrics, &report_dir, true).await;
}

async fn run_server(
    listener: TcpListener,
    state: SharedState,
    metrics: ApiMetrics,
    config: ConfigControl,
    mut shutdown: watch::Receiver<bool>,
    loopback_port: Option<u16>,
) {
    loop {
        tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let state = state.clone();
                        let metrics = metrics.clone();
                        let config = config.clone();
                        tokio::spawn(async move {
                            if let Err(error) =
                                serve_connection(stream, state, metrics, config, loopback_port).await
                            {
                                tracing::debug!("dashboard conexión: {error}");
                            }
                        });
                    }
                    Err(error) => {
                        tracing::warn!("dashboard: error aceptando conexión: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }
}

struct HttpResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl HttpResponse {
    fn ok(content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type,
            body: body.into(),
        }
    }

    fn error(status: u16, reason: &'static str, message: &str) -> Self {
        Self {
            status,
            reason,
            content_type: "text/plain; charset=utf-8",
            body: message.as_bytes().to_vec(),
        }
    }

    fn json(value: &impl Serialize) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self::ok("application/json; charset=utf-8", body),
            Err(error) => Self::error(
                500,
                "Internal Server Error",
                &format!("no se pudo serializar la respuesta: {error}"),
            ),
        }
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use crate::domain::{Candle, Ticker24h};
    use crate::exchange::paper::PaperBroker;
    use crate::exchange::{ExchangeError, MarketQuote, OrderBook, SymbolRules};
    use async_trait::async_trait;

    struct FakeFxMarket {
        usdc_eur: f64,
    }

    #[async_trait]
    impl MarketData for FakeFxMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
            Ok(ExchangeInfo::default())
        }

        async fn tickers_24h(&self) -> Result<Vec<Ticker24h>, ExchangeError> {
            Ok(Vec::new())
        }

        async fn klines(
            &self,
            _symbol: &str,
            _interval: &str,
            _limit: usize,
        ) -> Result<Vec<Candle>, ExchangeError> {
            Ok(Vec::new())
        }

        async fn prices(&self, symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
            let mut prices = HashMap::new();
            for symbol in symbols {
                if symbol == "USDC-EUR" {
                    prices.insert(symbol.clone(), self.usdc_eur);
                }
            }
            Ok(prices)
        }

        async fn quotes(
            &self,
            _symbols: &[String],
        ) -> Result<HashMap<String, MarketQuote>, ExchangeError> {
            Ok(HashMap::new())
        }

        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<OrderBook, ExchangeError> {
            Ok(OrderBook {
                bids: Vec::new(),
                asks: Vec::new(),
            })
        }
    }

    fn test_rule(symbol: &str, base: &str, quote: &str) -> SymbolRules {
        SymbolRules {
            symbol: symbol.to_string(),
            base_asset: base.to_string(),
            quote_asset: quote.to_string(),
            status: "TRADING".to_string(),
            tick_size: "0.0001".to_string(),
            step_size: "0.0001".to_string(),
            min_qty: 0.0001,
            max_qty: 1_000_000.0,
            min_notional: 1.0,
            max_notional: None,
        }
    }

    #[test]
    fn loopback_host_header_validation_rejects_foreign_hosts() {
        assert!(allowed_loopback_host("127.0.0.1:8787", 8787));
        assert!(allowed_loopback_host("LOCALHOST:8787", 8787));
        assert!(allowed_loopback_host("[::1]:8787", 8787));
        assert!(allowed_loopback_host("127.0.0.1", 80));
        assert!(allowed_loopback_host("127.0.0.1:80", 80));
        assert!(!allowed_loopback_host("evil.example:8787", 8787));
        assert!(!allowed_loopback_host("127.0.0.1:9999", 8787));
        assert!(!allowed_loopback_host("127.0.0.1", 8787));
    }

    #[test]
    fn read_log_tail_keeps_complete_last_lines() {
        let dir =
            std::env::temp_dir().join(format!("pulso-log-tail-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("directorio temporal");
        let path = dir.join("test.log");
        let mut content = String::new();
        for i in 0..30_000 {
            content.push_str(&format!("line-{i:05}\n"));
        }
        std::fs::write(&path, content).expect("log temporal");
        let tail = read_log_tail(&path, 2);
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines, vec!["line-29998", "line-29999"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_path_lives_in_state_dir() {
        assert_eq!(
            dashboard_discovery_path(Path::new("state")),
            PathBuf::from("state/dashboard.json")
        );
        assert_eq!(
            dashboard_discovery_path(Path::new("/tmp/x/state")),
            PathBuf::from("/tmp/x/state/dashboard.json")
        );
    }

    #[tokio::test]
    async fn bind_dashboard_skips_busy_port_and_rejects_duplicate_pulso() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = occupied.local_addr().unwrap().port();
        let (listener, chosen) = bind_dashboard("127.0.0.1", port).await.unwrap();
        assert_ne!(chosen, port);
        assert!(chosen > port);
        drop(listener);
        drop(occupied);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"status":"ok","mode":"paper","running":true}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        let error = bind_dashboard("127.0.0.1", port)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("instancia de Pulso"),
            "error inesperado: {error}"
        );
        server.await.unwrap();
    }

    #[test]
    fn reset_fills_missing_active_quotes_with_zero() {
        let amounts = BTreeMap::from([("EUR".to_string(), 100.0)]);
        let filled = fill_missing_reset_quotes(amounts, &["EUR".to_string(), "USDC".to_string()]);
        assert_eq!(filled.get("EUR").copied(), Some(100.0));
        assert_eq!(filled.get("USDC").copied(), Some(0.0));
    }

    #[test]
    fn fx_refresh_keeps_previous_rates_and_derives_cross_rate_when_valuation_changes() {
        let quotes = vec!["EUR".to_string(), "USDC".to_string()];
        let previous = HashMap::from([("USDC".to_string(), 0.92)]);

        let kept = merge_fx_rates(&quotes, "EUR", &HashMap::new(), &previous, true);
        assert_eq!(kept.get("USDC").copied(), Some(0.92));
        assert_eq!(kept.get("EUR").copied(), Some(1.0));

        let fresh_fetch = HashMap::from([("USDC".to_string(), 0.88)]);
        let refreshed = merge_fx_rates(&quotes, "EUR", &fresh_fetch, &previous, true);
        assert_eq!(refreshed.get("USDC").copied(), Some(0.88));

        let switched = merge_fx_rates(
            &quotes,
            "EUR",
            &HashMap::new(),
            &HashMap::from([("EUR".to_string(), 1.1), ("USDC".to_string(), 0.92)]),
            false,
        );
        let expected_usdc = 0.92 / 1.1;
        assert!((switched.get("USDC").copied().unwrap_or(0.0) - expected_usdc).abs() < 1e-12);
        assert_eq!(switched.get("EUR").copied(), Some(1.0));
    }

    #[tokio::test]
    async fn hot_switch_from_usdc_only_to_eur_only_refreshes_fx_before_rebase() {
        let dir = std::env::temp_dir().join(format!(
            "pulso-dashboard-valuation-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let state_dir = dir.join("state");
        tokio::fs::create_dir_all(&state_dir)
            .await
            .expect("directorio temporal");

        let mut rules = ExchangeInfo::default();
        for (symbol, base, quote) in [
            ("BTC-EUR", "BTC", "EUR"),
            ("BTC-USDC", "BTC", "USDC"),
            ("USDC-EUR", "USDC", "EUR"),
        ] {
            rules
                .rules
                .insert(symbol.to_string(), test_rule(symbol, base, quote));
        }
        let rules = Arc::new(rules);
        let legacy_fx = HashMap::from([
            ("USDC".to_string(), 1.0),
            // Tasa antigua deliberadamente desactualizada para detectar el orden.
            ("EUR".to_string(), 1.10),
        ]);
        let market: Arc<dyn MarketData> = Arc::new(FakeFxMarket { usdc_eur: 0.92 });

        let cfg = Config {
            state_dir: state_dir.clone(),
            trading_mode: TradingMode::Paper,
            exchange: "bitvavo".to_string(),
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string()],
            exchange_markets: ExchangeMarketsConfig {
                quotes: BTreeMap::from([(
                    "USDC".to_string(),
                    QuoteGroupSelection {
                        all: false,
                        bases: vec!["BTC".to_string()],
                    },
                )]),
            },
            paper_starting_quote: 1000.0,
            paper_fee_pct: 0.0,
            ..Config::default()
        };
        cfg.validate().expect("config inicial válida");

        let paper_broker = PaperBroker::load(market.clone(), rules.clone(), &cfg, &legacy_fx)
            .await
            .expect("cartera papel inicial en USDC");
        let paper_handle = paper_broker.handle();
        assert!((paper_handle.funded_value().await - 1000.0).abs() < 1e-9);

        let risk = RiskHandle::load(state_dir.join("paper").join("risk.json"));
        risk.reconcile_initial_capital(1000.0, "USDC");
        risk.observe_equity(1000.0, 5.0, 10.0, Utc::now());
        assert_eq!(risk.snapshot().valuation_quote.as_deref(), Some("USDC"));

        let store = Arc::new(
            PositionStore::load(state_dir.join("paper").join("positions.json"))
                .await
                .expect("store temporal"),
        );
        let (bus, _bus_rx) = EventBus::new(32);
        let (manual_close, _manual_close_rx) = ManualCloseHandle::new();
        let execution = SavedExecution {
            trading_mode: TradingMode::Paper,
            credentials: None,
            exchange: cfg.exchange.clone(),
        };
        let cfg_handle: SharedConfig = Arc::new(RwLock::new(cfg.clone()));
        let control = ConfigControl {
            handle: cfg_handle.clone(),
            path: state_dir.join("paper").join("config.json"),
            bus,
            bot: BotControl::new(),
            execution: Arc::new(RwLock::new(execution.clone())),
            execution_path: state_dir.join("execution.json"),
            state_dir: state_dir.clone(),
            learning_dir: dir.join("learning"),
            manual_close,
            risk: risk.clone(),
            rules: rules.clone(),
            markets_path: state_dir.join("exchanges").join("bitvavo.json"),
            market: market.clone(),
            store,
            paper: Some(paper_handle.clone()),
            paper_settings_file: state_dir.join("paper").join("paper_settings.json"),
            learning_job: Arc::new(tokio::sync::Mutex::new(None)),
        };

        let now = Utc::now();
        let bot = BotState {
            running: true,
            started_at: Some(now),
            stopped_at: None,
            stop_reason: None,
            paused: false,
            paused_at: None,
            exchange: catalog::display_name("bitvavo").to_string(),
            quote_asset: cfg.quote_asset.clone(),
            quote_assets: cfg.quote_assets.clone(),
            base_url: String::new(),
            fee_pct: 0.0,
            starting_balance: 1000.0,
            tracked_symbols: 1,
            max_open_positions: cfg.max_open_positions,
            last_heartbeat_at: None,
            last_scan_at: None,
        };
        let state: SharedState = Arc::new(RwLock::new(DashboardState {
            session_id: "test".to_string(),
            started_at: now,
            dashboard_url: "http://127.0.0.1".to_string(),
            config: build_config_view(&cfg, &execution),
            rules: build_rules_view(&rules),
            bot,
            wallet: paper_broker.balances().await.expect("saldos iniciales"),
            wallet_updated_at: now,
            positions: HashMap::new(),
            marks: HashMap::new(),
            trades: Vec::new(),
            equity_curve: vec![EquityPoint {
                ts: now,
                equity: 1000.0,
                cash: 1000.0,
                positions_value: 0.0,
                realized_pnl_net: 0.0,
                open_positions: 0,
            }],
            markets: HashMap::new(),
            last_scan_symbols: HashSet::new(),
            scan: ScanState::default(),
            events: VecDeque::new(),
            last_error: None,
            state_dir: state_dir.clone(),
            log_dir: dir.join("logs"),
            report_dir: dir.join("reports"),
            analytics_path: state_dir.join("paper").join("analytics.json"),
            reconciliation: ReconciliationHandle::new(),
            risk: risk.clone(),
            fx_rates: legacy_fx,
        }));

        // Un solo guardado: USDC deja de estar activo y EUR pasa a ser la única cotización.
        let response = handle_markets_update(
            &state,
            &control,
            br#"{"quotes":{"EUR":{"all":false,"bases":["BTC"]}}}"#,
        )
        .await;
        assert_eq!(
            response.status,
            200,
            "respuesta: {}",
            String::from_utf8_lossy(&response.body)
        );

        let cfg_after = cfg_handle.read().await.clone();
        assert_eq!(cfg_after.quote_asset, "EUR");
        assert_eq!(cfg_after.quote_assets, vec!["EUR".to_string()]);

        // 1000 USDC al tipo fresco 0.92 EUR/USDC + 1000 EUR de saldo inicial de la cotización nueva.
        let expected_funded = 1000.0 * 0.92 + 1000.0;
        {
            let s = state.read().await;
            assert_eq!(s.bot.quote_asset, "EUR");
            assert_eq!(s.bot.quote_assets, vec!["EUR".to_string()]);
            let fresh = s.fx_rates.get("USDC").copied().expect("tasa USDC/EUR");
            assert!(
                (fresh - 0.92).abs() < 1e-12,
                "se usó la tasa vieja en vez de refrescar: {fresh}"
            );
            assert_eq!(s.fx_rates.get("EUR").copied(), Some(1.0));
            assert!(
                (s.equity_curve[0].equity - 920.0).abs() < 1e-6,
                "curva sin convertir: {}",
                s.equity_curve[0].equity
            );
            assert!((s.bot.starting_balance - expected_funded).abs() < 1e-6);
        }
        let risk_snapshot = risk.snapshot();
        assert_eq!(risk_snapshot.valuation_quote.as_deref(), Some("EUR"));
        assert!((risk_snapshot.initial_capital.unwrap_or(0.0) - expected_funded).abs() < 1e-6);
        assert!((risk_snapshot.peak_trading_equity.unwrap_or(0.0) - expected_funded).abs() < 1e-6);
        assert!(
            (risk_snapshot.day_start_trading_equity.unwrap_or(0.0) - expected_funded).abs() < 1e-6
        );
        assert!((paper_handle.funded_value().await - expected_funded).abs() < 1e-6);
        let balances = paper_handle.balances().await;
        assert_eq!(balances.get("USDC").copied(), Some(1000.0));
        assert_eq!(balances.get("EUR").copied(), Some(1000.0));
        let wallet_raw =
            tokio::fs::read_to_string(state_dir.join("paper").join("paper_wallet.json"))
                .await
                .expect("wallet escrita");
        let wallet: Value = serde_json::from_str(&wallet_raw).expect("wallet JSON");
        assert_eq!(wallet["valuation_quote"], "EUR");
        assert!((wallet["funded_value"].as_f64().unwrap_or(0.0) - expected_funded).abs() < 1e-6);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    struct EmergencyMarket;

    #[async_trait]
    impl MarketData for EmergencyMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
            Ok(ExchangeInfo::default())
        }

        async fn tickers_24h(&self) -> Result<Vec<Ticker24h>, ExchangeError> {
            Ok(Vec::new())
        }

        async fn klines(
            &self,
            _symbol: &str,
            _interval: &str,
            _limit: usize,
        ) -> Result<Vec<Candle>, ExchangeError> {
            Ok(Vec::new())
        }

        async fn prices(&self, symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
            Ok(symbols
                .iter()
                .map(|symbol| (symbol.clone(), 100.0))
                .collect())
        }

        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<OrderBook, ExchangeError> {
            Ok(OrderBook {
                bids: Vec::new(),
                asks: Vec::new(),
            })
        }
    }

    struct EmergencyBroker;

    #[async_trait]
    impl Broker for EmergencyBroker {
        async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
            Ok(BTreeMap::new())
        }

        async fn free_balance(&self, _asset: &str) -> Result<f64, ExchangeError> {
            Ok(1.0)
        }

        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State(
                "no se debe comprar en la emergencia".to_string(),
            ))
        }

        async fn sell_market(
            &self,
            symbol: &str,
            quantity: &str,
            client_order_id: &str,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            let qty = quantity.parse::<f64>().unwrap_or(0.0);
            let fee = qty * 100.0 * 0.0005;
            Ok(crate::domain::Fill {
                order_id: format!("sell-{symbol}"),
                client_order_id: client_order_id.to_string(),
                symbol: symbol.to_string(),
                side: crate::domain::OrderSide::Sell,
                executed_qty: qty,
                quote_qty: qty * 100.0,
                avg_price: 100.0,
                status: "FILLED".to_string(),
                fee_quote: fee,
                fee_paid_quote: fee,
                fee_pct: 0.05,
                reference_price: 100.0,
                best_bid: 100.0,
                best_ask: 100.1,
                spread_pct: 0.0,
                slippage_pct: 0.0,
                book_levels_used: 1,
            })
        }
    }

    fn emergency_position(symbol: &str, base: &str) -> Position {
        let now = Utc::now();
        Position {
            id: format!("pos-{symbol}"),
            symbol: symbol.to_string(),
            base_asset: base.to_string(),
            quantity: 1.0,
            entry_price: 100.0,
            initial_stop_loss: 90.0,
            stop_loss: 90.0,
            take_profit: 120.0,
            highest_price: 100.0,
            stop_loss_pct: 10.0,
            take_profit_pct: 20.0,
            trailing_stop_pct: 2.0,
            breakeven_at_r: 1.0,
            opened_at: now,
            score: 70.0,
            entry_order_id: format!("buy-{symbol}"),
            entry_client_order_id: format!("client-buy-{symbol}"),
            quote_invested: 100.05,
            reasons: Vec::new(),
            entry_fee_quote: 0.05,
            entry_slippage_pct: 0.0,
            entry_spread_pct: 0.0,
            entry_reference_price: 100.0,
            protection_order_id: None,
            protection_price: None,
        }
    }

    #[tokio::test]
    async fn emergency_close_all_sells_every_position_and_persists_manual_pause() {
        use crate::agents::sell_monitor::SellMonitorAgent;

        let dir = std::env::temp_dir().join(format!(
            "pulso-dashboard-emergency-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let state_dir = dir.join("state");
        tokio::fs::create_dir_all(state_dir.join("paper"))
            .await
            .expect("directorio temporal");
        let mut rules = ExchangeInfo::default();
        for (symbol, base, quote) in [("AAA-USDC", "AAA", "USDC"), ("BBB-USDC", "BBB", "USDC")] {
            rules
                .rules
                .insert(symbol.to_string(), test_rule(symbol, base, quote));
        }
        let rules = Arc::new(rules);
        let market: Arc<dyn MarketData> = Arc::new(EmergencyMarket);
        let broker: Arc<dyn Broker> = Arc::new(EmergencyBroker);
        let store = Arc::new(
            PositionStore::load(state_dir.join("paper").join("positions.json"))
                .await
                .expect("store temporal"),
        );
        store
            .insert(emergency_position("AAA-USDC", "AAA"))
            .await
            .expect("posición AAA");
        store
            .insert(emergency_position("BBB-USDC", "BBB"))
            .await
            .expect("posición BBB");
        let risk_path = state_dir.join("paper").join("risk.json");
        let risk = RiskHandle::load(risk_path.clone());
        let cfg = Config {
            state_dir: state_dir.clone(),
            log_dir: dir.join("logs"),
            trading_mode: TradingMode::Paper,
            exchange: "bitvavo".to_string(),
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string()],
            paper_fee_pct: 0.05,
            ..Config::default()
        };
        let cfg_handle: SharedConfig = Arc::new(RwLock::new(cfg.clone()));
        let (bus, mut events_rx) = EventBus::new(128);
        let (manual_close, manual_rx) = ManualCloseHandle::new();
        let agent = SellMonitorAgent::new(
            cfg_handle.clone(),
            market.clone(),
            broker,
            store.clone(),
            rules.clone(),
            bus.clone(),
            risk.clone(),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { agent.run(shutdown_rx, manual_rx).await });

        let execution = SavedExecution {
            trading_mode: TradingMode::Paper,
            credentials: None,
            exchange: cfg.exchange.clone(),
        };
        let bot = BotControl::new();
        let control = ConfigControl {
            handle: cfg_handle.clone(),
            path: state_dir.join("paper").join("config.json"),
            bus: bus.clone(),
            bot: bot.clone(),
            execution: Arc::new(RwLock::new(execution)),
            execution_path: state_dir.join("execution.json"),
            state_dir: state_dir.clone(),
            learning_dir: dir.join("learning"),
            manual_close,
            risk: risk.clone(),
            rules,
            markets_path: state_dir.join("exchanges").join("bitvavo.json"),
            market,
            store: store.clone(),
            paper: None,
            paper_settings_file: state_dir.join("paper").join("paper_settings.json"),
            learning_job: Arc::new(tokio::sync::Mutex::new(None)),
        };

        let response = handle_emergency(&control, br#"{"action":"close_all"}"#).await;
        assert_eq!(
            response.status,
            200,
            "respuesta: {}",
            String::from_utf8_lossy(&response.body)
        );
        let body: Value = serde_json::from_slice(&response.body).expect("JSON de respuesta");
        assert_eq!(body["action"], "close_all");
        assert_eq!(body["paused"], true);
        assert_eq!(body["emergency"], true);
        let closed = body["closed"].as_array().expect("lista closed");
        assert_eq!(closed.len(), 2, "debe cerrar las dos posiciones: {body}");
        assert_eq!(body["failed"].as_array().map(Vec::len), Some(0));
        assert!(
            closed.iter().any(|item| item["symbol"] == "AAA-USDC")
                && closed.iter().any(|item| item["symbol"] == "BBB-USDC"),
            "faltan símbolos cerrados: {closed:?}"
        );
        assert!(
            store.snapshot().await.is_empty(),
            "no debe quedar ninguna posición"
        );
        assert!(bot.is_paused(), "el control del bot debe estar en pausa");
        let auto_pause = risk
            .snapshot()
            .auto_pause
            .expect("pausa de emergencia persistida");
        assert_eq!(auto_pause.kind, "emergency");
        assert!(
            auto_pause.reason.contains("emergencia"),
            "{}",
            auto_pause.reason
        );
        let persisted: Value = serde_json::from_str(
            &tokio::fs::read_to_string(&risk_path)
                .await
                .expect("risk.json escrito"),
        )
        .expect("risk.json válido");
        assert_eq!(persisted["auto_pause"]["kind"], "emergency");

        let mut pause_events = 0usize;
        let mut closed_events = 0usize;
        while let Ok(event) = events_rx.try_recv() {
            match event.event {
                Event::RiskAutoPaused { kind, .. } if kind == "emergency" => pause_events += 1,
                Event::PositionClosed { .. } => closed_events += 1,
                _ => {}
            }
        }
        assert_eq!(
            pause_events, 1,
            "debe emitir un único RiskAutoPaused de emergencia"
        );
        assert_eq!(closed_events, 2, "deben emitirse dos PositionClosed");

        // La reanudación manual quita la pausa persistida.
        risk.clear_auto_pause();
        bot.set_paused(false);
        assert!(risk.snapshot().auto_pause.is_none());
        assert!(!bot.is_paused());
        let persisted: Value = serde_json::from_str(
            &tokio::fs::read_to_string(&risk_path)
                .await
                .expect("risk.json tras reanudar"),
        )
        .expect("risk.json válido");
        assert!(
            persisted["auto_pause"].is_null(),
            "auto_pause debe quedar limpio"
        );

        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_REQUEST_TIME: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct RequestHead {
    method: String,
    target: String,
    content_type: String,
    content_length: usize,
    host: Option<String>,
    origin: Option<String>,
}

fn parse_request_head(head: &str) -> Result<RequestHead> {
    let first_line = head.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    if method.is_empty() {
        bail!("línea de petición inválida");
    }
    let mut content_length = 0usize;
    let mut content_type = String::new();
    let mut host = None;
    let mut origin = None;
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().context("Content-Length inválido")?;
            } else if name.eq_ignore_ascii_case("content-type") {
                content_type = value.to_string();
            } else if name.eq_ignore_ascii_case("host") {
                host = Some(value.to_string());
            } else if name.eq_ignore_ascii_case("origin") {
                origin = Some(value.to_string());
            }
        }
    }
    if content_length > MAX_BODY_BYTES {
        bail!("cuerpo de la petición demasiado grande");
    }
    Ok(RequestHead {
        method,
        target,
        content_type,
        content_length,
        host,
        origin,
    })
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<(RequestHead, Vec<u8>)>> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut head_end: Option<usize> = None;
    let mut head_info: Option<RequestHead> = None;
    loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            if buffer.is_empty() {
                return Ok(None);
            }
            bail!("petición incompleta");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if head_end.is_none() {
            if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                let end = pos + 4;
                if end > MAX_HEADER_BYTES {
                    bail!("cabeceras de la petición demasiado grandes");
                }
                let head = String::from_utf8_lossy(&buffer[..end]);
                let parsed = parse_request_head(&head)?;
                head_end = Some(end);
                head_info = Some(parsed);
            } else if buffer.len() > MAX_HEADER_BYTES {
                bail!("cabeceras de la petición demasiado grandes");
            }
        }
        if let Some(end) = head_end {
            if let Some(head) = head_info.as_ref() {
                if buffer.len() >= end + head.content_length {
                    let head = head_info.take().expect("cabecera ya parseada");
                    let body = buffer[end..end + head.content_length].to_vec();
                    return Ok(Some((head, body)));
                }
            }
        }
    }
}

fn allowed_loopback_host(host_header: &str, port: u16) -> bool {
    let value = host_header.trim().to_ascii_lowercase();
    let suffix = format!(":{port}");
    let host = match value.strip_suffix(&suffix) {
        Some(host) => host,
        None if port == 80 => value.as_str(),
        None => return false,
    };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

async fn send_response(stream: &mut TcpStream, response: HttpResponse) -> Result<()> {
    let headers = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nPermissions-Policy: camera=(), microphone=(), geolocation=()\r\nCross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; script-src 'self'; connect-src 'self'\r\n\r\n",
        response.status,
        response.reason,
        response.content_type,
        response.body.len()
    );
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(&response.body).await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn serve_connection(
    mut stream: TcpStream,
    state: SharedState,
    metrics: ApiMetrics,
    config: ConfigControl,
    loopback_port: Option<u16>,
) -> Result<()> {
    let request = match tokio::time::timeout(MAX_REQUEST_TIME, read_http_request(&mut stream)).await
    {
        Ok(Ok(request)) => request,
        Ok(Err(_)) => {
            let response = HttpResponse::error(400, "Bad Request", "Petición inválida");
            let _ = send_response(&mut stream, response).await;
            return Ok(());
        }
        Err(_) => {
            let response = HttpResponse::error(408, "Request Timeout", "Tiempo de espera agotado");
            let _ = send_response(&mut stream, response).await;
            return Ok(());
        }
    };
    let Some((head, body)) = request else {
        return Ok(());
    };
    if let Some(port) = loopback_port {
        let host = head.host.as_deref().map(str::trim).unwrap_or("");
        if !allowed_loopback_host(host, port) {
            let response = HttpResponse::error(
                400,
                "Bad Request",
                "Cabecera Host no permitida para el panel local",
            );
            send_response(&mut stream, response).await?;
            return Ok(());
        }
        if let Some(origin) = head.origin.as_deref().map(str::trim) {
            let expected = format!("http://{host}");
            if !origin.eq_ignore_ascii_case(&expected) {
                let response = HttpResponse::error(
                    403,
                    "Forbidden",
                    "Origen no permitido para el panel local",
                );
                send_response(&mut stream, response).await?;
                return Ok(());
            }
        }
    }
    let method = head.method;
    let target = head.target;
    let content_type = head.content_type;
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target, String::new()),
    };
    let is_json = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("application/json");

    let response = match (method.as_str(), path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            HttpResponse::ok("text/html; charset=utf-8", INDEX_HTML.as_bytes())
        }
        ("GET", "/styles.css") => {
            HttpResponse::ok("text/css; charset=utf-8", STYLES_CSS.as_bytes())
        }
        ("GET", "/app.js") => {
            HttpResponse::ok("application/javascript; charset=utf-8", APP_JS.as_bytes())
        }
        ("GET", "/favicon.svg") | ("GET", "/favicon.ico") => {
            HttpResponse::ok("image/svg+xml", FAVICON_SVG.as_bytes())
        }
        ("GET", "/api/health") => {
            let s = state.read().await;
            let health = serde_json::json!({
                "app": "pulso",
                "status": "ok",
                "mode": s.config.mode,
                "paused": s.bot.paused,
                "running": s.bot.running,
                "pid": std::process::id(),
                "version": env!("CARGO_PKG_VERSION"),
                "dashboard_url": s.dashboard_url.clone(),
                "ts": Utc::now(),
            });
            HttpResponse::json(&health)
        }
        ("GET", "/api/dashboard") => {
            let snapshot = {
                let s = state.read().await;
                build_snapshot(&s, metrics.snapshot())
            };
            HttpResponse::json(&snapshot)
        }
        ("GET", "/api/positions/history") => handle_position_history(&state, &config, &query).await,
        ("GET", "/api/learning") => {
            let mut view = load_learning_view(&config.learning_dir);
            if let Value::Object(map) = &mut view {
                map.insert("job".to_string(), learning_job_view(&config).await);
                let script = learning_script(&config);
                let has_active = active_learning_lock(&config.learning_dir);
                map.insert(
                    "script_available".to_string(),
                    serde_json::json!(script.is_file()),
                );
                map.insert(
                    "bot_bin_available".to_string(),
                    serde_json::json!(learning_bot_bin(&config).is_some()),
                );
                map.insert(
                    "has_active_run".to_string(),
                    serde_json::json!(has_active.is_some()),
                );
                map.insert("active_run_lock".to_string(), serde_json::json!(has_active));
            }
            HttpResponse::json(&view)
        }
        ("POST", "/api/learning/start") if is_json => handle_learning_start(&config, &body).await,
        ("POST", "/api/learning/stop") if is_json => handle_learning_stop(&config).await,
        ("POST", "/api/learning/delete") if is_json => handle_learning_delete(&config, &body).await,
        ("POST", "/api/learning/delete-previous") if is_json => {
            handle_learning_delete_previous(&config).await
        }
        ("GET", "/api/paper") => handle_paper_get(&state, &config).await,
        ("POST", "/api/paper/clear") if is_json => handle_paper_clear(&state, &config).await,
        ("POST", "/api/paper/settings") if is_json => {
            handle_paper_settings(&state, &config, &body).await
        }
        ("POST", "/api/paper/reset") if is_json => handle_paper_reset(&state, &config, &body).await,
        ("GET", "/api/exchanges") => handle_exchanges_get(&state, &config).await,
        ("POST", "/api/exchanges") if is_json => {
            handle_exchanges_update(&state, &config, &body).await
        }
        ("GET", "/api/markets") => handle_markets_get(&config).await,
        ("POST", "/api/markets") if is_json => handle_markets_update(&state, &config, &body).await,
        ("POST", "/api/config") if is_json => handle_config_update(&state, &config, &body).await,
        ("POST", "/api/execution") if is_json => {
            handle_execution_update(&state, &config, &body).await
        }
        ("POST", "/api/control") if is_json => handle_bot_control(&state, &config, &body).await,
        ("POST", "/api/emergency") if is_json => handle_emergency(&config, &body).await,
        ("POST", "/api/positions/close") if is_json => handle_position_close(&config, &body).await,
        (
            "POST",
            "/api/config"
            | "/api/execution"
            | "/api/control"
            | "/api/emergency"
            | "/api/positions/close"
            | "/api/markets"
            | "/api/learning/start"
            | "/api/learning/stop"
            | "/api/learning/delete"
            | "/api/learning/delete-previous"
            | "/api/paper/settings"
            | "/api/paper/reset"
            | "/api/paper/clear"
            | "/api/exchanges",
        ) => HttpResponse::error(
            415,
            "Unsupported Media Type",
            "Usa Content-Type: application/json",
        ),
        (
            _,
            "/api/config"
            | "/api/execution"
            | "/api/control"
            | "/api/emergency"
            | "/api/positions/close"
            | "/api/markets"
            | "/api/learning/start"
            | "/api/learning/stop"
            | "/api/learning/delete"
            | "/api/learning/delete-previous"
            | "/api/paper/settings"
            | "/api/paper/reset"
            | "/api/paper/clear"
            | "/api/exchanges",
        ) if method != "POST" && path != "/api/markets" && path != "/api/exchanges" => {
            HttpResponse::error(405, "Method Not Allowed", "Para estas rutas se admite POST")
        }
        (_, _) if method != "GET" => {
            HttpResponse::error(405, "Method Not Allowed", "Solo se admite GET")
        }
        _ => HttpResponse::error(404, "Not Found", "Ruta no encontrada"),
    };

    send_response(&mut stream, response).await
}
