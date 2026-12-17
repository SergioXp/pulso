mod agents;
mod backtest;
mod config;
mod control;
mod dashboard;
mod domain;
mod events;
mod exchange;
mod indicators;
mod metrics;
mod risk;
mod store;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use tokio::sync::{mpsc, watch, RwLock};
use tokio::task::JoinSet;
use tracing_subscriber::EnvFilter;

use crate::agents::analyzer::AnalyzerAgent;
use crate::agents::buyer::BuyerAgent;
use crate::agents::filter::FilterAgent;
use crate::agents::logger::LoggerAgent;
use crate::agents::reconcile::{ReconciliationAgent, ReconciliationHandle};
use crate::agents::risk_monitor::RiskMonitorAgent;
use crate::agents::scanner::ScannerAgent;
use crate::agents::sell_monitor::{ManualCloseHandle, SellMonitorAgent};
use crate::backtest::{
    print_portfolio_report, print_reports, run_backtest_with_options, run_portfolio_backtest,
};
use crate::config::{
    default_markets_from_rules, execution_path, load_dotenv, load_exchange_markets,
    load_live_credentials, load_paper_settings, load_runtime_config, load_saved_execution,
    paper_settings_path, safe_summary, save_exchange_markets, Config, ConfigPreset, RuntimeConfig,
    SharedConfig,
};
use crate::control::BotControl;
use crate::dashboard::DashboardHandle;
use crate::domain::{CoinAnalysis, TickerCandidate, TradeProposal, TradingMode};
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::bitvavo::BitvavoClient;
use crate::exchange::catalog;
use crate::exchange::live::LiveBroker;
use crate::exchange::paper::{PaperBroker, PaperHandle};
use crate::exchange::public::{PublicExchangeClient, PublicKind};
use crate::exchange::{all_quote_assets, quote_cash_value, Broker, ExchangeInfo, MarketData};
use crate::metrics::ApiMetrics;
use crate::risk::RiskHandle;
use crate::store::PositionStore;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .iter()
        .any(|arg| arg == "--print-default-config" || arg == "--print-preset-config")
    {
        if let Err(error) = print_config_cli(&args) {
            eprintln!("Error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|arg| arg == "--backtest") {
        if let Err(error) = run_backtest_cli(&args).await {
            eprintln!("Error de backtest: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    load_dotenv();
    if let Err(error) = run().await {
        eprintln!("Error fatal: {error:#}");
        std::process::exit(1);
    }
}

fn print_config_cli(args: &[String]) -> Result<()> {
    let preset = if args.iter().any(|arg| arg == "--print-default-config") {
        ConfigPreset::Default
    } else {
        let position = args
            .iter()
            .position(|arg| arg == "--print-preset-config")
            .context("falta --print-preset-config")?;
        let value = args
            .get(position + 1)
            .context("falta el perfil: default, low o high")?;
        match value.trim().to_ascii_lowercase().as_str() {
            "default" | "por_defecto" => ConfigPreset::Default,
            "low" | "low_risk" | "minimo_riesgo" | "min_risk" => ConfigPreset::LowRisk,
            "high" | "high_risk" | "alto_riesgo" => ConfigPreset::HighRisk,
            other => bail!("perfil desconocido '{other}'; usa default, low o high"),
        }
    };
    let mut cfg = Config::default();
    let runtime = RuntimeConfig::preset(preset);
    runtime.apply_to(&mut cfg);
    cfg.validate()?;
    println!("{}", serde_json::to_string_pretty(&runtime)?);
    Ok(())
}

fn cli_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|position| args.get(position + 1))
        .cloned()
}

async fn run_backtest_cli(args: &[String]) -> Result<()> {
    load_dotenv();
    let mut cfg = Config::from_env()?;
    let config_path = cfg.runtime_config_path();
    if let Some(saved) = load_runtime_config(&config_path)
        .await
        .with_context(|| format!("no se pudo cargar {}", config_path.display()))?
    {
        saved.apply_to(&mut cfg);
        cfg.validate()?;
    }
    let interval = cli_value(args, "--interval").unwrap_or_else(|| cfg.analysis_interval.clone());
    if crate::exchange::bitvavo::interval_millis(&interval).is_none() {
        bail!("intervalo no soportado por Bitvavo: {interval}");
    }
    let limit = cli_value(args, "--candles")
        .map(|value| {
            value
                .parse::<usize>()
                .context("valor inválido para --candles")
        })
        .transpose()?
        .unwrap_or(1000)
        .clamp(60, 1000);
    let fee_pct = cli_value(args, "--fee")
        .map(|value| value.parse::<f64>().context("valor inválido para --fee"))
        .transpose()?
        .unwrap_or_else(|| {
            if cfg.trading_mode == TradingMode::Live {
                cfg.live_fee_pct
            } else {
                cfg.paper_fee_pct
            }
        });
    let slippage_pct = cli_value(args, "--slippage")
        .map(|value| {
            value
                .parse::<f64>()
                .context("valor inválido para --slippage")
        })
        .transpose()?
        .unwrap_or(0.10)
        .max(0.0);
    let spread_pct = cli_value(args, "--spread")
        .map(|value| value.parse::<f64>().context("valor inválido para --spread"))
        .transpose()?
        .unwrap_or(0.10)
        .max(0.0);
    let holdout_pct = cli_value(args, "--holdout-pct")
        .map(|value| {
            value
                .parse::<f64>()
                .context("valor inválido para --holdout-pct")
        })
        .transpose()?
        .unwrap_or(30.0)
        .clamp(0.0, 90.0);
    let symbols: Vec<String> = cli_value(args, "--symbols")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_uppercase())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|list| !list.is_empty())
        .unwrap_or_else(|| {
            vec![
                format!("BTC-{}", cfg.quote_asset),
                format!("ETH-{}", cfg.quote_asset),
            ]
        });
    let runtime = RuntimeConfig::from_config(&cfg);
    let starting_balance = cfg.paper_starting_quote;
    let metrics = ApiMetrics::new();
    let client = BitvavoClient::new(cfg.bitvavo_base_url.clone(), metrics)?;
    let market: Arc<dyn MarketData> = Arc::new(client);
    let mut reports = Vec::with_capacity(symbols.len());
    let mut symbol_candles: Vec<(String, Vec<crate::domain::Candle>)> =
        Vec::with_capacity(symbols.len());
    for symbol in &symbols {
        let mut candles = market
            .klines(symbol, &interval, limit)
            .await
            .with_context(|| format!("no se pudieron obtener velas de {symbol}"))?;
        // La última vela puede estar en formación.
        if candles.len() > 1 {
            candles.pop();
        }
        reports.push(run_backtest_with_options(
            symbol,
            &interval,
            &candles,
            &runtime,
            fee_pct,
            slippage_pct,
            spread_pct,
            holdout_pct,
            starting_balance,
        ));
        symbol_candles.push((symbol.clone(), candles));
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let portfolio = run_portfolio_backtest(
        &symbol_candles,
        &interval,
        &runtime,
        fee_pct,
        slippage_pct,
        spread_pct,
        holdout_pct,
        starting_balance,
    );
    if args.iter().any(|arg| arg == "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "symbols": reports,
                "portfolio": portfolio,
            }))?
        );
    } else {
        print_reports(&reports, &interval, fee_pct, slippage_pct);
        print_portfolio_report(&portfolio, &interval);
    }
    Ok(())
}

async fn fetch_fx_rates(
    market: &Arc<dyn MarketData>,
    rules: &ExchangeInfo,
    quote_assets: &[String],
    valuation: &str,
) -> Result<HashMap<String, f64>> {
    let valuation = valuation.to_uppercase();
    let mut rates = HashMap::new();
    rates.insert(valuation.clone(), 1.0);
    let mut requests: Vec<(String, String, bool)> = Vec::new();
    for quote in quote_assets {
        let quote = quote.to_uppercase();
        if quote == valuation {
            continue;
        }
        match rules.conversion_symbol(&quote, &valuation) {
            Some((symbol, invert)) => requests.push((quote, symbol, invert)),
            None => bail!(
                "No hay par de conversión {quote}/{valuation}; no se puede valorar la cartera sin una tasa fiable."
            ),
        }
    }
    if requests.is_empty() {
        return Ok(rates);
    }
    let symbols: Vec<String> = requests
        .iter()
        .map(|(_, symbol, _)| symbol.clone())
        .collect();
    let prices = market
        .prices(&symbols)
        .await
        .context("no se pudieron obtener las tasas FX para valorar la cartera")?;
    for (quote, symbol, invert) in requests {
        let price = prices
            .get(&symbol)
            .copied()
            .filter(|price| price.is_finite() && *price > 0.0)
            .with_context(|| {
                format!(
                    "el exchange no devolvió un precio válido para el par de conversión {symbol}"
                )
            })?;
        let rate = if invert { 1.0 / price } else { price };
        if !rate.is_finite() || rate <= 0.0 {
            bail!("tasa FX inválida para {quote}/{valuation} con el par {symbol}");
        }
        rates.insert(quote, rate);
    }
    Ok(rates)
}

async fn run() -> Result<()> {
    let mut cfg = Config::from_env()?;

    // La selección guardada desde Configuración (modo y comisión estimada live) manda
    // sobre .env para el arranque, igual que la configuración editable en caliente.
    let execution_file = execution_path(&cfg.state_dir);
    if let Some(saved) = load_saved_execution(&execution_file)
        .await
        .with_context(|| {
            format!(
                "no se pudo cargar la selección de modo en {}",
                execution_file.display()
            )
        })?
    {
        if let Some(mode) = saved.trading_mode {
            cfg.trading_mode = mode;
        }
        if let Some(live_fee_pct) = saved.live_fee_pct {
            cfg.live_fee_pct = live_fee_pct;
        }
        if let Some(exchange) = saved.exchange {
            cfg.exchange = exchange.trim().to_lowercase();
        }
        cfg.validate().with_context(|| {
            format!("selección de modo inválida en {}", execution_file.display())
        })?;
    }
    if !catalog::is_known(&cfg.exchange) {
        bail!(
            "Exchange desconocido '{}'. Elige uno de los disponibles en Configuración → Exchange.",
            cfg.exchange
        );
    }
    if !catalog::supports_paper(&cfg.exchange) {
        bail!(
            "El exchange '{}' todavía no tiene conexión de datos en este bot; elige Bitvavo, Kraken, Binance, OKX, KuCoin, Bybit o Bitstamp.",
            cfg.exchange
        );
    }
    if cfg.trading_mode == TradingMode::Live && !catalog::supports_live(&cfg.exchange) {
        bail!(
            "El modo live solo está disponible en Bitvavo. Cambia a modo paper para probar {} o vuelve a Bitvavo para operar en real.",
            catalog::display_name(&cfg.exchange)
        );
    }

    let config_path = cfg.runtime_config_path();
    if let Some(saved) = load_runtime_config(&config_path).await.with_context(|| {
        format!(
            "no se pudo cargar la configuración guardada en {}",
            config_path.display()
        )
    })? {
        saved.apply_to(&mut cfg);
        cfg.validate().with_context(|| {
            format!(
                "configuración guardada inválida en {}",
                config_path.display()
            )
        })?;
    }
    let paper_settings_file = paper_settings_path(&cfg.state_dir);
    if let Some(saved_paper) = load_paper_settings(&paper_settings_file)
        .await
        .with_context(|| {
            format!(
                "no se pudo cargar la configuración de papel en {}",
                paper_settings_file.display()
            )
        })?
    {
        saved_paper.validate().with_context(|| {
            format!(
                "configuración de papel inválida en {}",
                paper_settings_file.display()
            )
        })?;
        saved_paper.apply_to(&mut cfg);
        cfg.validate()?;
    }
    init_tracing();
    tracing::info!("Configuración: {}", safe_summary(&cfg));
    if config_path.exists() {
        tracing::info!(
            "Configuración guardada cargada desde {}",
            config_path.display()
        );
    }

    let live_credentials = match load_live_credentials(&cfg.state_dir).await {
        Ok(credentials) => credentials,
        Err(error) if cfg.trading_mode == TradingMode::Paper => {
            tracing::warn!(
                "No se pudieron cargar las credenciales live ({error:#}); el modo papel sigue disponible."
            );
            None
        }
        Err(error) => {
            return Err(error).context("no se pudieron cargar las credenciales live");
        }
    };
    if cfg.trading_mode == TradingMode::Live && live_credentials.is_none() {
        bail!(
            "Modo live seleccionado, pero faltan las claves de Bitvavo. Configura API key, API secret y operator ID en Configuración → Uso real (modo live), o con BITVAVO_API_KEY, BITVAVO_API_SECRET y BITVAVO_OPERATOR_ID, y vuelve a arrancar."
        );
    }
    if cfg.trading_mode == TradingMode::Live {
        tracing::warn!(
            "MODO LIVE ACTIVO: se enviarán órdenes de mercado reales a Bitvavo con dinero real."
        );
    }

    let cfg_snapshot = cfg.clone();
    let cfg: SharedConfig = Arc::new(RwLock::new(cfg));

    let metrics = ApiMetrics::new();
    // Cliente de datos públicos del exchange elegido. En modo papel no se usan claves.
    let (market, exchange_base_url): (Arc<dyn MarketData>, String) =
        if cfg_snapshot.exchange == "bitvavo" {
            let client = Arc::new(BitvavoClient::new(
                cfg_snapshot.bitvavo_base_url.clone(),
                metrics.clone(),
            )?);
            (client, cfg_snapshot.bitvavo_base_url.clone())
        } else {
            let kind = PublicKind::from_id(&cfg_snapshot.exchange).with_context(|| {
                format!(
                    "el exchange '{}' no tiene cliente de datos públicos",
                    cfg_snapshot.exchange
                )
            })?;
            let client = Arc::new(PublicExchangeClient::new(kind, metrics.clone()).map_err(
                |error| anyhow::anyhow!("no se pudo crear el cliente de {}: {error}", kind.id()),
            )?);
            (
                client,
                catalog::base_url(&cfg_snapshot.exchange)
                    .unwrap_or("")
                    .to_string(),
            )
        };

    let info = market.exchange_info().await.with_context(|| {
        format!(
            "no se pudo cargar la lista de mercados de {} ({})",
            catalog::display_name(&cfg_snapshot.exchange),
            exchange_base_url
        )
    })?;

    // La selección de mercados es por exchange y persiste en state/<modo>/exchanges/<exchange>.json.
    // Si no existe, se siembra desde QUOTE_ASSET/QUOTE_ASSETS y las exclusiones legacy.
    let markets_path = cfg_snapshot.exchange_markets_path();
    let selection = match load_exchange_markets(&markets_path)
        .await
        .with_context(|| {
            format!(
                "no se pudo cargar la selección de mercados en {}",
                markets_path.display()
            )
        })? {
        Some(saved) => saved,
        None => {
            let seeded = default_markets_from_rules(
                &info,
                &cfg_snapshot.quote_assets,
                &cfg_snapshot.excluded_bases,
                &cfg_snapshot.excluded_symbols,
            );
            if seeded.quotes.is_empty() {
                bail!(
                    "no hay mercados en estado trading para las cotizaciones {} en {}",
                    cfg_snapshot.quote_assets.join(", "),
                    catalog::display_name(&cfg_snapshot.exchange)
                );
            }
            save_exchange_markets(&markets_path, &seeded)
                .await
                .with_context(|| {
                    format!(
                        "no se pudo guardar la selección inicial de mercados en {}",
                        markets_path.display()
                    )
                })?;
            seeded
        }
    };
    let previous_valuation = cfg.read().await.quote_asset.clone();
    {
        let mut guard = cfg.write().await;
        guard.apply_market_selection(selection, &info)?;
    }
    let cfg_snapshot = cfg.read().await.clone();
    let tracked_symbols = info
        .rules
        .values()
        .filter(|rule| cfg_snapshot.is_market_enabled(rule))
        .count();
    if tracked_symbols == 0 {
        bail!(
            "la selección de mercados no tiene ningún mercado operativo en {}; edítala en Configuración → Mercados",
            catalog::display_name(&cfg_snapshot.exchange)
        );
    }
    let rules = Arc::new(info);
    let all_quotes = all_quote_assets(
        &rules,
        &cfg_snapshot.quote_assets,
        &cfg_snapshot.quote_asset,
    );
    let fx_rates = fetch_fx_rates(&market, &rules, &all_quotes, &cfg_snapshot.quote_asset).await?;

    // El broker se elige al arrancar según el modo activo. Nunca se mezclan wallet ni posiciones.
    let mut paper_funded_value: Option<f64> = None;
    let mut paper_handle: Option<PaperHandle> = None;
    let broker: Arc<dyn Broker> = match cfg_snapshot.trading_mode {
        TradingMode::Paper => {
            let paper =
                PaperBroker::load(market.clone(), rules.clone(), &cfg_snapshot, &fx_rates).await?;
            let handle = paper.handle();
            paper_funded_value = Some(handle.funded_value().await);
            paper_handle = Some(handle);
            Arc::new(paper)
        }
        TradingMode::Live => {
            let credentials = live_credentials
                .clone()
                .context("faltan credenciales para el modo live")?;
            Arc::new(LiveBroker::new(
                cfg_snapshot.bitvavo_base_url.clone(),
                credentials,
                cfg_snapshot.quote_asset.clone(),
                market.clone(),
                rules.clone(),
                metrics.clone(),
            )?)
        }
    };
    let initial_balances = broker.balances().await.with_context(|| {
        if cfg_snapshot.trading_mode == TradingMode::Live {
            "no se pudo consultar /balance real de Bitvavo; revisa las claves live, sus permisos (lectura y negociación) y la conexión"
        } else {
            "no se pudo consultar la wallet simulada"
        }
    })?;

    let mode_dir = cfg_snapshot
        .state_dir
        .join(cfg_snapshot.trading_mode.as_str());
    let store = Arc::new(
        PositionStore::load(mode_dir.join("positions.json"))
            .await
            .context("no se pudo cargar el estado de posiciones")?,
    );
    let open_positions = store.len().await;
    let initial_positions = store.snapshot().await;

    let rate_for = |quote: &str| -> Result<f64> {
        if quote.eq_ignore_ascii_case(&cfg_snapshot.quote_asset) {
            Ok(1.0)
        } else {
            fx_rates
                .get(&quote.to_uppercase())
                .copied()
                .filter(|rate| rate.is_finite() && *rate > 0.0)
                .with_context(|| format!("falta la tasa FX {quote}/{}", cfg_snapshot.quote_asset))
        }
    };
    let quote_cash = quote_cash_value(
        &initial_balances,
        &all_quotes,
        &fx_rates,
        &cfg_snapshot.quote_asset,
    );
    let mut open_cost = 0.0;
    for position in &initial_positions {
        open_cost += position.quote_invested * rate_for(position.quote_asset())?;
    }
    let legacy_starting_balance = quote_cash + open_cost;
    let risk_path = cfg_snapshot
        .state_dir
        .join(cfg_snapshot.trading_mode.as_str())
        .join("risk.json");
    let risk = RiskHandle::load(risk_path);
    match risk.snapshot().valuation_quote {
        Some(old_valuation) if !old_valuation.eq_ignore_ascii_case(&cfg_snapshot.quote_asset) => {
            let rate = rate_for(&old_valuation)?;
            risk.rebase_valuation(&cfg_snapshot.quote_asset, rate);
        }
        None if !previous_valuation.eq_ignore_ascii_case(&cfg_snapshot.quote_asset) => {
            let rate = rate_for(&previous_valuation)?;
            risk.rebase_valuation_from(&previous_valuation, &cfg_snapshot.quote_asset, rate);
        }
        _ => {}
    }
    let starting_balance = match cfg_snapshot.trading_mode {
        TradingMode::Paper => {
            let target = paper_funded_value
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(legacy_starting_balance);
            risk.reconcile_initial_capital(target, &cfg_snapshot.quote_asset)
        }
        TradingMode::Live => {
            let value = risk.ensure_initial_capital(legacy_starting_balance);
            risk.ensure_valuation_quote(&cfg_snapshot.quote_asset);
            value
        }
    };
    let fee_pct = cfg_snapshot.effective_fee_pct();

    let (bus, logger_rx) = EventBus::new(8096);
    let logger_task =
        tokio::spawn(LoggerAgent::new(cfg_snapshot.log_dir.clone(), logger_rx, bus.weak()).run());

    let control = BotControl::new();
    let reconciliation = if cfg_snapshot.trading_mode == TradingMode::Live {
        ReconciliationHandle::pending_live()
    } else {
        ReconciliationHandle::new()
    };
    let (manual_close, manual_close_rx) = ManualCloseHandle::new();
    let dashboard = DashboardHandle::start(
        cfg.clone(),
        bus.clone(),
        metrics.clone(),
        broker.clone(),
        rules.clone(),
        initial_positions,
        initial_balances,
        control.clone(),
        live_credentials,
        starting_balance,
        manual_close,
        reconciliation.clone(),
        risk.clone(),
        market.clone(),
        fx_rates,
        store.clone(),
        paper_handle,
    )
    .await
    .context("no se pudo iniciar el dashboard")?;
    let dashboard_url = dashboard.url.clone();

    bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::BotStarted {
            mode: cfg_snapshot.trading_mode,
            exchange: catalog::display_name(&cfg_snapshot.exchange),
            quote_asset: cfg_snapshot.quote_asset.clone(),
            base_url: exchange_base_url.clone(),
            fee_pct,
            starting_balance,
            open_positions,
            max_open_positions: cfg_snapshot.max_open_positions,
            risk_per_trade_pct: cfg_snapshot.risk_per_trade_pct,
            min_score: cfg_snapshot.min_score,
            scan_interval_secs: cfg_snapshot.scan_interval_secs,
            sell_check_interval_secs: cfg_snapshot.sell_check_interval_secs,
            tracked_symbols,
            dashboard_url,
        },
    );

    // Canales del pipeline: scanner -> analizador -> filtro -> comprador.
    let (scan_tx, scan_rx) = mpsc::channel::<Vec<TickerCandidate>>(8);
    let (analysis_tx, analysis_rx) = mpsc::channel::<Vec<CoinAnalysis>>(8);
    let (proposal_tx, proposal_rx) = mpsc::channel::<Vec<TradeProposal>>(8);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mut tasks: JoinSet<()> = JoinSet::new();

    {
        let scanner = ScannerAgent::new(
            cfg.clone(),
            market.clone(),
            rules.clone(),
            bus.clone(),
            control.clone(),
        );
        let shutdown = shutdown_rx.clone();
        tasks.spawn(async move { scanner.run(scan_tx, shutdown).await });
    }
    {
        let analyzer =
            AnalyzerAgent::new(cfg.clone(), market.clone(), bus.clone(), control.clone());
        let shutdown = shutdown_rx.clone();
        tasks.spawn(async move { analyzer.run(scan_rx, shutdown, analysis_tx).await });
    }
    {
        let filter = FilterAgent::new(
            cfg.clone(),
            broker.clone(),
            store.clone(),
            rules.clone(),
            bus.clone(),
            control.clone(),
            risk.clone(),
        );
        let shutdown = shutdown_rx.clone();
        tasks.spawn(async move { filter.run(analysis_rx, shutdown, proposal_tx).await });
    }
    {
        let buyer = BuyerAgent::new(
            cfg.clone(),
            broker.clone(),
            market.clone(),
            store.clone(),
            rules.clone(),
            bus.clone(),
            control.clone(),
            reconciliation.clone(),
            risk.clone(),
        );
        let shutdown = shutdown_rx.clone();
        tasks.spawn(async move { buyer.run(proposal_rx, shutdown).await });
    }
    {
        // Control de riesgo independiente del dashboard: capital, pausa automática y
        // límites de cartera. Sigue funcionando aunque el dashboard se sature.
        let monitor = RiskMonitorAgent::new(
            cfg.clone(),
            broker.clone(),
            market.clone(),
            rules.clone(),
            store.clone(),
            bus.clone(),
            control.clone(),
            risk.clone(),
        );
        let shutdown = shutdown_rx.clone();
        tasks.spawn(async move { monitor.run(shutdown).await });
    }
    {
        // Solo en live: compara posiciones locales con saldos y órdenes abiertas de Bitvavo.
        if cfg_snapshot.trading_mode == TradingMode::Live {
            let agent = ReconciliationAgent::new(
                cfg.clone(),
                broker.clone(),
                store.clone(),
                rules.clone(),
                bus.clone(),
                reconciliation.clone(),
            );
            let shutdown = shutdown_rx.clone();
            tasks.spawn(async move { agent.run(shutdown).await });
        }
    }
    {
        // El vigilante de ventas no depende de la pausa: sigue gestionando posiciones abiertas.
        let seller = SellMonitorAgent::new(
            cfg.clone(),
            market.clone(),
            broker.clone(),
            store.clone(),
            rules.clone(),
            bus.clone(),
            risk.clone(),
        );
        let shutdown = shutdown_rx.clone();
        tasks.spawn(async move { seller.run(shutdown, manual_close_rx).await });
    }
    drop(shutdown_rx);

    let mut exit_error: Option<String> = None;
    let mut stop_reason = "señal de parada recibida".to_string();

    tokio::select! {
        _ = wait_for_shutdown_signal() => {}
        joined = tasks.join_next() => {
            match joined {
                Some(Ok(())) => {
                    exit_error = Some("un agente terminó de forma inesperada".to_string());
                    stop_reason = "agente detenido inesperadamente".to_string();
                }
                Some(Err(error)) => {
                    exit_error = Some(format!("un agente falló: {error}"));
                    stop_reason = "fallo de agente".to_string();
                }
                None => {
                    exit_error = Some("el pipeline terminó de forma inesperada".to_string());
                    stop_reason = "pipeline terminado".to_string();
                }
            }
        }
    }

    // Apagado ordenado: los agentes terminan su operación en curso y salen.
    let _ = shutdown_tx.send(true);
    while let Some(joined) = tasks.join_next().await {
        if let Err(error) = joined {
            tracing::error!("tarea de agente falló durante el apagado: {error}");
            if exit_error.is_none() {
                exit_error = Some(format!("un agente falló durante el apagado: {error}"));
            }
        }
    }

    let remaining_positions = store.len().await;
    bus.emit(
        Agent::System,
        EventLevel::Info,
        Event::BotStopped {
            reason: stop_reason,
            open_positions: remaining_positions,
        },
    );

    // El dashboard guarda analytics, métricas, JSONL de sesión y vuelca el estado final.
    dashboard.shutdown().await;

    // Al soltar el último emisor, el logger drena los eventos pendientes y termina.
    drop(bus);
    drop(shutdown_tx);
    drop(store);
    drop(broker);
    drop(market);
    drop(rules);
    if let Err(error) = logger_task.await {
        tracing::error!("la tarea del logger falló: {error}");
    }

    if let Some(error) = exit_error {
        bail!("{error}");
    }
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("trading_crypto_bot=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::Utc;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::domain::{Candle, Ticker24h};
    use crate::exchange::{ExchangeError, OrderBook, SymbolRules};

    struct NoMarket;

    #[async_trait]
    impl MarketData for NoMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
            Err(ExchangeError::State("no usado".into()))
        }

        async fn tickers_24h(&self) -> Result<Vec<Ticker24h>, ExchangeError> {
            Err(ExchangeError::State("no usado".into()))
        }

        async fn klines(
            &self,
            _symbol: &str,
            _interval: &str,
            _limit: usize,
        ) -> Result<Vec<Candle>, ExchangeError> {
            Err(ExchangeError::State("no usado".into()))
        }

        async fn prices(&self, _symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
            Err(ExchangeError::State("no usado".into()))
        }

        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<OrderBook, ExchangeError> {
            Err(ExchangeError::State("no usado".into()))
        }
    }

    fn rule(symbol: &str, base: &str, quote: &str) -> SymbolRules {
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

    fn test_rules() -> ExchangeInfo {
        let mut rules = ExchangeInfo::default();
        for (symbol, base, quote) in [
            ("ADA-EUR", "ADA", "EUR"),
            ("ADA-USDC", "ADA", "USDC"),
            ("EUR-USDC", "EUR", "USDC"),
        ] {
            rules
                .rules
                .insert(symbol.to_string(), rule(symbol, base, quote));
        }
        rules
    }

    fn paper_config(state_dir: PathBuf, valuation: &str, enabled: &[&str]) -> Config {
        Config {
            state_dir,
            trading_mode: TradingMode::Paper,
            quote_asset: valuation.to_string(),
            quote_assets: enabled.iter().map(|quote| quote.to_string()).collect(),
            paper_starting_quote: 1000.0,
            paper_fee_pct: 0.0,
            ..Default::default()
        }
    }

    fn fx_usdc() -> HashMap<String, f64> {
        HashMap::from([("USDC".to_string(), 1.0), ("EUR".to_string(), 1.08)])
    }

    fn fx_eur() -> HashMap<String, f64> {
        HashMap::from([("EUR".to_string(), 1.0), ("USDC".to_string(), 1.0 / 1.08)])
    }

    fn cash_in_valuation(
        balances: &BTreeMap<String, f64>,
        rules: &ExchangeInfo,
        cfg: &Config,
        fx_rates: &HashMap<String, f64>,
    ) -> f64 {
        let quotes = all_quote_assets(rules, &cfg.quote_assets, &cfg.quote_asset);
        quote_cash_value(balances, &quotes, fx_rates, &cfg.quote_asset)
    }

    #[tokio::test]
    async fn paper_capital_accounting_keeps_return_stable_when_enabling_and_disabling_quotes() {
        let dir =
            std::env::temp_dir().join(format!("pulso-paper-capital-{}", uuid::Uuid::new_v4()));
        let state_dir = dir.join("state");
        let rules = Arc::new(test_rules());
        let market: Arc<dyn MarketData> = Arc::new(NoMarket);
        let risk_path = state_dir.join("paper").join("risk.json");

        // 1) Arranque inicial solo con USDC: wallet y capital inicial de 1000 USDC.
        let cfg_usdc = paper_config(state_dir.clone(), "USDC", &["USDC"]);
        let broker = PaperBroker::load(market.clone(), rules.clone(), &cfg_usdc, &fx_usdc())
            .await
            .expect("carga inicial en papel");
        assert!((broker.handle().funded_value().await - 1000.0).abs() < 1e-9);
        let risk = RiskHandle::load(risk_path.clone());
        let starting = risk.reconcile_initial_capital(broker.handle().funded_value().await, "USDC");
        assert!((starting - 1000.0).abs() < 1e-9);
        risk.observe_equity(starting, 5.0, 10.0, Utc::now());
        let balances = broker.balances().await.expect("saldos");
        let cash = cash_in_valuation(&balances, &rules, &cfg_usdc, &fx_usdc());
        assert!((cash - 1000.0).abs() < 1e-9);
        drop(broker);

        // 2) Se activa EUR sobre la wallet existente: se aporta 1000 EUR y el capital
        //    inicial sube a 2080 USDC; el retorno debe seguir siendo 0.
        let cfg_both = paper_config(state_dir.clone(), "USDC", &["EUR", "USDC"]);
        let broker = PaperBroker::load(market.clone(), rules.clone(), &cfg_both, &fx_usdc())
            .await
            .expect("carga con EUR activado");
        assert!((broker.handle().funded_value().await - 2080.0).abs() < 1e-9);
        let risk = RiskHandle::load(risk_path.clone());
        let starting = risk.reconcile_initial_capital(broker.handle().funded_value().await, "USDC");
        assert!((starting - 2080.0).abs() < 1e-9);
        let snapshot = risk.snapshot();
        assert!((snapshot.peak_trading_equity.unwrap_or(0.0) - 2080.0).abs() < 1e-9);
        assert!((snapshot.day_start_trading_equity.unwrap_or(0.0) - 2080.0).abs() < 1e-9);
        let balances = broker.balances().await.expect("saldos");
        let cash = cash_in_valuation(&balances, &rules, &cfg_both, &fx_usdc());
        assert!((cash - 2080.0).abs() < 1e-9);
        let return_pct = (cash - starting) / starting * 100.0;
        assert!(
            return_pct.abs() < 1e-9,
            "retorno inflado al activar EUR: {return_pct}"
        );
        drop(broker);

        // 3) Se desactiva USDC y la valoración pasa a EUR. El efectivo de USDC sigue
        //    contando en el capital total y el retorno debe seguir siendo 0.
        let cfg_eur = paper_config(state_dir.clone(), "EUR", &["EUR"]);
        let broker = PaperBroker::load(market.clone(), rules.clone(), &cfg_eur, &fx_eur())
            .await
            .expect("carga con USDC desactivado");
        let expected_eur = 2080.0 / 1.08;
        assert!((broker.handle().funded_value().await - expected_eur).abs() < 1e-6);
        let risk = RiskHandle::load(risk_path.clone());
        assert_eq!(risk.snapshot().valuation_quote.as_deref(), Some("USDC"));
        risk.rebase_valuation("EUR", 1.0 / 1.08);
        let starting = risk.reconcile_initial_capital(broker.handle().funded_value().await, "EUR");
        assert!((starting - expected_eur).abs() < 1e-6);
        let balances = broker.balances().await.expect("saldos");
        assert!((balances.get("USDC").copied().unwrap_or(0.0) - 1000.0).abs() < 1e-9);
        let cash = cash_in_valuation(&balances, &rules, &cfg_eur, &fx_eur());
        assert!(
            (cash - expected_eur).abs() < 1e-6,
            "efectivo USDC perdido: {cash}"
        );
        let return_pct = (cash - starting) / starting * 100.0;
        assert!(
            return_pct.abs() < 1e-6,
            "retorno alterado al desactivar USDC: {return_pct}"
        );
        drop(broker);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
