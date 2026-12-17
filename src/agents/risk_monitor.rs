use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

use crate::config::{Config, SharedConfig};
use crate::control::BotControl;
use crate::domain::Position;
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::{all_quote_assets, Broker, ExchangeInfo, MarketData};
use crate::risk::{PortfolioSnapshot, RiskHandle};
use crate::store::PositionStore;

/// Agente independiente del dashboard: calcula el capital de la cartera, aplica la pausa
/// automática por pérdida diaria/drawdown y publica la instantánea para los límites de cartera.
pub struct RiskMonitorAgent {
    cfg: SharedConfig,
    broker: Arc<dyn Broker>,
    market: Arc<dyn MarketData>,
    rules: Arc<ExchangeInfo>,
    store: Arc<PositionStore>,
    bus: EventBus,
    control: BotControl,
    risk: RiskHandle,
    balance_poll_override: Option<Duration>,
}

impl RiskMonitorAgent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: SharedConfig,
        broker: Arc<dyn Broker>,
        market: Arc<dyn MarketData>,
        rules: Arc<ExchangeInfo>,
        store: Arc<PositionStore>,
        bus: EventBus,
        control: BotControl,
        risk: RiskHandle,
    ) -> Self {
        Self {
            cfg,
            broker,
            market,
            rules,
            store,
            bus,
            control,
            risk,
            balance_poll_override: None,
        }
    }

    #[cfg(test)]
    fn with_fast_poll(mut self) -> Self {
        self.balance_poll_override = Some(Duration::from_millis(50));
        self
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut events = self.bus.subscribe();
        if self.risk.snapshot().realized_pnl_by_quote.is_none() {
            let initial = load_realized_pnl_from_analytics(&self.cfg).await;
            self.risk.ensure_realized_pnl(initial);
        }
        let mut marks: HashMap<String, f64> = HashMap::new();
        let mut fx_rates: HashMap<String, f64> = HashMap::new();
        let mut fx_loaded_at: Option<Instant> = None;
        let mut balances: Option<BTreeMap<String, f64>> = None;
        let mut balances_at: Option<Instant> = None;
        let mut marks_checked_at: Option<Instant> = None;
        let poll_override = self.balance_poll_override;
        let mut ticker = tokio::time::interval(poll_override.unwrap_or(Duration::from_secs(1)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                received = events.recv() => {
                    match received {
                        Ok(event) => {
                            observe_mark_event(&event.event, &mut marks);
                            observe_realized_event(&event.event, &self.risk);
                        }
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    }
                }
                _ = ticker.tick() => {
                    let cfg = self.cfg.read().await.clone();
                    let now = Instant::now();
                    if fx_loaded_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
                        self.refresh_fx(&cfg, &mut fx_rates).await;
                        fx_loaded_at = Some(now);
                    }
                    let balance_interval = poll_override.unwrap_or_else(|| {
                        if cfg.trading_mode.is_live() {
                            Duration::from_secs(15)
                        } else {
                            Duration::from_secs(3)
                        }
                    });
                    if balances_at.is_none_or(|at| at.elapsed() >= balance_interval) {
                        if let Ok(account) = self.broker.account_balances().await {
                            let totals = account
                                .into_iter()
                                .map(|(asset, balance)| (asset.to_uppercase(), balance.total()))
                                .filter(|(_, amount)| amount.is_finite() && *amount > 0.0)
                                .collect();
                            balances = Some(totals);
                        }
                        balances_at = Some(now);
                    }

                    let positions = self.store.snapshot().await;
                    let missing: Vec<String> = positions
                        .iter()
                        .filter(|position| {
                            !marks
                                .get(&position.symbol)
                                .is_some_and(|price| price.is_finite() && *price > 0.0)
                        })
                        .map(|position| position.symbol.clone())
                        .collect();
                    if !missing.is_empty()
                        && marks_checked_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(10))
                        && self.market.rate_limit_remaining().is_none()
                    {
                        if let Ok(quotes) = self.market.quotes(&missing).await {
                            for (symbol, quote) in quotes {
                                let price = if quote.last.is_finite() && quote.last > 0.0 {
                                    quote.last
                                } else if quote.bid.is_finite() && quote.bid > 0.0 {
                                    quote.bid
                                } else {
                                    quote.ask
                                };
                                if price.is_finite() && price > 0.0 {
                                    marks.insert(symbol, price);
                                }
                            }
                        }
                        marks_checked_at = Some(now);
                    }

                    let Some(balance_map) = balances.as_ref() else {
                        continue;
                    };
                    let snapshot = compute_portfolio_snapshot(
                        &cfg,
                        &self.rules,
                        &positions,
                        balance_map,
                        &marks,
                        &fx_rates,
                    );
                    let valuation_complete = snapshot.valuation_complete;
                    let valuation_quote = snapshot.valuation_quote.clone();
                    self.risk.set_portfolio(snapshot.clone());

                    // Sin tipos de cambio completos no se actualiza la curva operativa:
                    // un capital parcial no debe provocar pausas ni reanudaciones falsas.
                    if valuation_complete {
                        let risk_state = self.risk.snapshot();
                        let trading_equity = match risk_state
                            .initial_capital
                            .filter(|value| value.is_finite() && *value > 0.0)
                        {
                            Some(initial) => match (
                                convert_realized_pnl(
                                    risk_state.realized_pnl_by_quote.as_ref(),
                                    &fx_rates,
                                    &valuation_quote,
                                ),
                                open_unrealized_pnl_net(
                                    &cfg,
                                    &positions,
                                    &marks,
                                    &fx_rates,
                                    &valuation_quote,
                                ),
                            ) {
                                (Some(realized), Some(unrealized)) => {
                                    Some(initial + realized + unrealized)
                                }
                                _ => None,
                            },
                            None => Some(snapshot.equity_quote),
                        };
                        if let Some(trading_equity) = trading_equity {
                            let had_auto_pause = self.risk.snapshot().auto_pause.is_some();
                            let observation = self.risk.observe_equity(
                                trading_equity,
                                cfg.max_daily_loss_pct,
                                cfg.max_drawdown_pct,
                                Utc::now(),
                            );
                            if let Some(pause) = self.risk.snapshot().auto_pause {
                                self.control.set_paused(true);
                                if let Some(fresh) = observation.newly_paused {
                                    self.bus.emit(
                                        Agent::Risk,
                                        EventLevel::Warn,
                                        Event::RiskAutoPaused {
                                            kind: fresh.kind,
                                            reason: fresh.reason,
                                            drawdown_pct: observation.drawdown_pct,
                                            daily_loss_pct: observation.daily_loss_pct,
                                        },
                                    );
                                }
                                // Si el dashboard se reinició con una pausa persistida, ya arranca en pausa.
                                let _ = pause;
                            } else if had_auto_pause {
                                self.control.set_paused(false);
                                self.bus.emit(
                                    Agent::Risk,
                                    EventLevel::Info,
                                    Event::BotResumed {
                                        open_positions: positions.len(),
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    async fn refresh_fx(&self, cfg: &Config, fx_rates: &mut HashMap<String, f64>) {
        let valuation = cfg.quote_asset.to_uppercase();
        fx_rates.insert(valuation.clone(), 1.0);
        let quotes = all_quote_assets(&self.rules, &cfg.quote_assets, &cfg.quote_asset);
        let mut requests: Vec<(String, String, bool)> = Vec::new();
        for quote in quotes {
            if quote.eq_ignore_ascii_case(&valuation) {
                continue;
            }
            if let Some((symbol, invert)) = self.rules.conversion_symbol(&quote, &valuation) {
                requests.push((quote, symbol, invert));
            }
        }
        if requests.is_empty() {
            return;
        }
        let symbols: Vec<String> = requests
            .iter()
            .map(|(_, symbol, _)| symbol.clone())
            .collect();
        match self.market.prices(&symbols).await {
            Ok(prices) => {
                for (quote, symbol, invert) in requests {
                    if let Some(price) = prices
                        .get(&symbol)
                        .copied()
                        .filter(|price| price.is_finite() && *price > 0.0)
                    {
                        let rate = if invert { 1.0 / price } else { price };
                        fx_rates.insert(quote.to_uppercase(), rate);
                    }
                }
            }
            Err(error) => {
                tracing::warn!("riesgo: no se pudieron refrescar los tipos de cambio: {error}");
            }
        }
    }
}

fn observe_mark_event(event: &Event, marks: &mut HashMap<String, f64>) {
    match event {
        Event::PositionMarked { symbol, price, .. } => {
            if price.is_finite() && *price > 0.0 {
                marks.insert(symbol.clone(), *price);
            }
        }
        Event::PositionOpened { position } => {
            marks
                .entry(position.symbol.clone())
                .or_insert(position.entry_price);
        }
        _ => {}
    }
}

fn observe_realized_event(event: &Event, risk: &RiskHandle) {
    match event {
        Event::PositionReduced {
            symbol,
            net_pnl_quote,
            ..
        }
        | Event::PositionClosed {
            symbol,
            net_pnl_quote,
            ..
        } => {
            let Some((_, quote)) = symbol.rsplit_once('-') else {
                return;
            };
            risk.add_realized_pnl(quote, *net_pnl_quote);
        }
        _ => {}
    }
}

#[derive(Deserialize)]
struct AnalyticsTradesFile {
    #[serde(default)]
    trades: Vec<AnalyticsTradeRow>,
}

#[derive(Deserialize)]
struct AnalyticsTradeRow {
    #[serde(default)]
    net_pnl_quote: f64,
    #[serde(default)]
    quote_asset: String,
    #[serde(default)]
    symbol: String,
}

/// Si el estado de riesgo es anterior al PnL realizado por cotización, lo reconstruye
/// con las operaciones cerradas guardadas por el dashboard.
async fn load_realized_pnl_from_analytics(cfg: &SharedConfig) -> BTreeMap<String, f64> {
    let cfg = cfg.read().await.clone();
    let path = cfg
        .state_dir
        .join(cfg.trading_mode.as_str())
        .join("analytics.json");
    let Ok(raw) = tokio::fs::read_to_string(&path).await else {
        return BTreeMap::new();
    };
    let Ok(file) = serde_json::from_str::<AnalyticsTradesFile>(&raw) else {
        return BTreeMap::new();
    };
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    for trade in file.trades {
        if !trade.net_pnl_quote.is_finite() {
            continue;
        }
        let quote = if !trade.quote_asset.trim().is_empty() {
            trade.quote_asset.trim().to_uppercase()
        } else {
            trade
                .symbol
                .rsplit_once('-')
                .map(|(_, quote)| quote.to_uppercase())
                .unwrap_or_default()
        };
        if quote.is_empty() {
            continue;
        }
        *totals.entry(quote).or_insert(0.0) += trade.net_pnl_quote;
    }
    totals
}

fn strict_rate(quote: &str, valuation: &str, fx_rates: &HashMap<String, f64>) -> Option<f64> {
    let quote = quote.trim().to_uppercase();
    let valuation = valuation.trim().to_uppercase();
    if quote.is_empty() || quote.eq_ignore_ascii_case(&valuation) {
        return Some(1.0);
    }
    fx_rates
        .get(&quote)
        .copied()
        .filter(|rate| rate.is_finite() && *rate > 0.0)
}

fn convert_realized_pnl(
    realized_by_quote: Option<&BTreeMap<String, f64>>,
    fx_rates: &HashMap<String, f64>,
    valuation: &str,
) -> Option<f64> {
    let Some(realized_by_quote) = realized_by_quote else {
        return Some(0.0);
    };
    let mut total = 0.0;
    for (quote, amount) in realized_by_quote {
        if !amount.is_finite() || *amount == 0.0 {
            continue;
        }
        let rate = strict_rate(quote, valuation, fx_rates)?;
        total += amount * rate;
    }
    total.is_finite().then_some(total)
}

fn open_unrealized_pnl_net(
    cfg: &Config,
    positions: &[Position],
    marks: &HashMap<String, f64>,
    fx_rates: &HashMap<String, f64>,
    valuation: &str,
) -> Option<f64> {
    let fee_pct = cfg.effective_fee_pct();
    let mut total = 0.0;
    for position in positions {
        let quote = position.quote_asset();
        let rate = strict_rate(quote, valuation, fx_rates)?;
        let mark = marks
            .get(&position.symbol)
            .copied()
            .filter(|price| price.is_finite() && *price > 0.0)
            .unwrap_or(position.entry_price);
        if !mark.is_finite() || mark <= 0.0 {
            return None;
        }
        let gross = (mark - position.entry_price) * position.quantity;
        let net = gross - position.resolved_entry_fee(fee_pct);
        if !net.is_finite() {
            return None;
        }
        total += net * rate;
    }
    total.is_finite().then_some(total)
}

/// Calcula capital, efectivo y exposición por activo base y por cotización en la moneda
/// de valoración. Las posiciones sin marca usan el precio de entrada.
pub fn compute_portfolio_snapshot(
    cfg: &Config,
    rules: &ExchangeInfo,
    positions: &[Position],
    balances: &BTreeMap<String, f64>,
    marks: &HashMap<String, f64>,
    fx_rates: &HashMap<String, f64>,
) -> PortfolioSnapshot {
    let valuation = cfg.quote_asset.to_uppercase();
    let quotes = all_quote_assets(rules, &cfg.quote_assets, &cfg.quote_asset);
    let mut missing: BTreeSet<String> = BTreeSet::new();
    let mut cash_quote = 0.0;
    for quote in &quotes {
        let amount = balances.get(quote).copied().unwrap_or(0.0);
        if !amount.is_finite() || amount == 0.0 {
            continue;
        }
        match strict_rate(quote, &valuation, fx_rates) {
            Some(rate) => cash_quote += amount * rate,
            None => {
                missing.insert(quote.to_uppercase());
            }
        }
    }
    let mut positions_value_quote = 0.0;
    let mut exposure_by_base: BTreeMap<String, f64> = BTreeMap::new();
    let mut exposure_by_quote: BTreeMap<String, f64> = BTreeMap::new();
    for position in positions {
        let mark = marks
            .get(&position.symbol)
            .copied()
            .filter(|price| price.is_finite() && *price > 0.0)
            .unwrap_or(position.entry_price);
        let value = (mark * position.quantity).max(0.0);
        if !value.is_finite() {
            continue;
        }
        let quote = position.quote_asset().to_uppercase();
        let Some(rate) = strict_rate(&quote, &valuation, fx_rates) else {
            missing.insert(quote);
            continue;
        };
        let value_val = value * rate;
        positions_value_quote += value_val;
        *exposure_by_base
            .entry(position.base_asset.to_uppercase())
            .or_insert(0.0) += value_val;
        *exposure_by_quote.entry(quote).or_insert(0.0) += value_val;
    }
    let mut fx_map = BTreeMap::new();
    if !valuation.is_empty() {
        fx_map.insert(valuation.clone(), 1.0);
    }
    for quote in &quotes {
        let quote = quote.to_uppercase();
        if quote == valuation {
            continue;
        }
        if let Some(rate) = strict_rate(&quote, &valuation, fx_rates) {
            fx_map.insert(quote, rate);
        }
    }
    let missing_fx_quotes: Vec<String> = missing.into_iter().collect();
    let valuation_complete = missing_fx_quotes.is_empty();
    PortfolioSnapshot {
        equity_quote: cash_quote + positions_value_quote,
        cash_quote,
        positions_value_quote,
        total_exposure_quote: positions_value_quote,
        exposure_by_base,
        exposure_by_quote,
        fx_rates: fx_map,
        valuation_quote: valuation,
        valuation_complete,
        missing_fx_quotes,
        updated_at: Some(Utc::now()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{QuoteGroupSelection, RuntimeConfig};
    use crate::domain::TradingMode;
    use crate::events::TradingEvent;
    use crate::exchange::{AssetBalance, ExchangeError, OrderBook};
    use crate::risk::portfolio_limit_violation;
    use async_trait::async_trait;
    use chrono::Utc;
    use std::sync::Mutex;

    fn rule(symbol: &str, base: &str, quote: &str) -> crate::exchange::SymbolRules {
        crate::exchange::SymbolRules {
            symbol: symbol.to_string(),
            base_asset: base.to_string(),
            quote_asset: quote.to_string(),
            status: "TRADING".to_string(),
            tick_size: "0.01".to_string(),
            step_size: "0.01".to_string(),
            min_qty: 1.0,
            max_qty: 1_000_000.0,
            min_notional: 1.0,
            max_notional: None,
        }
    }

    fn rules() -> ExchangeInfo {
        let mut rules = ExchangeInfo::default();
        for (symbol, base, quote) in [("ETH-USDC", "ETH", "USDC"), ("SOL-USDC", "SOL", "USDC")] {
            rules
                .rules
                .insert(symbol.to_string(), rule(symbol, base, quote));
        }
        rules
    }

    fn position(symbol: &str, base: &str, qty: f64, entry: f64) -> Position {
        Position {
            id: format!("pos-{symbol}"),
            symbol: symbol.to_string(),
            base_asset: base.to_string(),
            quantity: qty,
            entry_price: entry,
            initial_stop_loss: entry * 0.9,
            stop_loss: entry * 0.9,
            take_profit: entry * 1.2,
            highest_price: entry,
            stop_loss_pct: 10.0,
            take_profit_pct: 20.0,
            trailing_stop_pct: 2.0,
            breakeven_at_r: 1.0,
            opened_at: Utc::now(),
            score: 70.0,
            entry_order_id: "buy-1".to_string(),
            entry_client_order_id: "client-1".to_string(),
            quote_invested: qty * entry,
            reasons: Vec::new(),
            entry_fee_quote: 0.0,
            entry_slippage_pct: 0.0,
            entry_spread_pct: 0.0,
            entry_reference_price: entry,
            protection_order_id: None,
            protection_price: None,
        }
    }

    #[test]
    fn snapshot_values_cash_and_positions_by_base_and_quote() {
        let mut cfg = Config {
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string()],
            ..Default::default()
        };
        cfg.exchange_markets.quotes.insert(
            "USDC".to_string(),
            QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        let positions = vec![position("ETH-USDC", "ETH", 2.0, 100.0)];
        let balances = BTreeMap::from([("USDC".to_string(), 800.0)]);
        let marks = HashMap::from([("ETH-USDC".to_string(), 110.0)]);
        let fx = HashMap::from([("USDC".to_string(), 1.0)]);
        let snapshot =
            compute_portfolio_snapshot(&cfg, &rules(), &positions, &balances, &marks, &fx);
        assert!((snapshot.cash_quote - 800.0).abs() < 1e-9);
        assert!((snapshot.positions_value_quote - 220.0).abs() < 1e-9);
        assert!((snapshot.equity_quote - 1020.0).abs() < 1e-9);
        assert!((snapshot.exposure_by_base["ETH"] - 220.0).abs() < 1e-9);
        assert!((snapshot.exposure_by_quote["USDC"] - 220.0).abs() < 1e-9);
        assert!(snapshot.valuation_complete);
        assert!(snapshot.missing_fx_quotes.is_empty());
        assert!(snapshot.updated_at.is_some());
    }

    struct StubBroker {
        balances: BTreeMap<String, AssetBalance>,
    }

    #[async_trait]
    impl Broker for StubBroker {
        async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
            Ok(self
                .balances
                .iter()
                .map(|(asset, balance)| (asset.clone(), balance.available))
                .collect())
        }
        async fn free_balance(&self, asset: &str) -> Result<f64, ExchangeError> {
            Ok(self
                .balances
                .get(asset)
                .map(|balance| balance.available)
                .unwrap_or(0.0))
        }
        async fn account_balances(&self) -> Result<BTreeMap<String, AssetBalance>, ExchangeError> {
            Ok(self.balances.clone())
        }
        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State("no usado".to_string()))
        }
        async fn sell_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State("no usado".to_string()))
        }
    }

    struct MutableBroker {
        balances: Arc<Mutex<BTreeMap<String, AssetBalance>>>,
    }

    #[async_trait]
    impl Broker for MutableBroker {
        async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
            Ok(self
                .balances
                .lock()
                .unwrap()
                .iter()
                .map(|(asset, balance)| (asset.clone(), balance.available))
                .collect())
        }
        async fn free_balance(&self, asset: &str) -> Result<f64, ExchangeError> {
            Ok(self
                .balances
                .lock()
                .unwrap()
                .get(asset)
                .map(|balance| balance.available)
                .unwrap_or(0.0))
        }
        async fn account_balances(&self) -> Result<BTreeMap<String, AssetBalance>, ExchangeError> {
            Ok(self.balances.lock().unwrap().clone())
        }
        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State("no usado".to_string()))
        }
        async fn sell_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State("no usado".to_string()))
        }
    }

    struct StubMarket {
        quote: Mutex<f64>,
        prices_error: bool,
    }

    #[async_trait]
    impl MarketData for StubMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
            Ok(rules())
        }
        async fn tickers_24h(&self) -> Result<Vec<crate::domain::Ticker24h>, ExchangeError> {
            Ok(Vec::new())
        }
        async fn klines(
            &self,
            _symbol: &str,
            _interval: &str,
            _limit: usize,
        ) -> Result<Vec<crate::domain::Candle>, ExchangeError> {
            Ok(Vec::new())
        }
        async fn prices(&self, symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
            if self.prices_error {
                return Err(ExchangeError::State("sin cotización FX".to_string()));
            }
            Ok(symbols.iter().map(|symbol| (symbol.clone(), 1.0)).collect())
        }
        async fn quotes(
            &self,
            symbols: &[String],
        ) -> Result<HashMap<String, crate::exchange::MarketQuote>, ExchangeError> {
            let price = *self.quote.lock().unwrap();
            Ok(symbols
                .iter()
                .map(|symbol| {
                    (
                        symbol.clone(),
                        crate::exchange::MarketQuote {
                            bid: price,
                            ask: price,
                            last: price,
                        },
                    )
                })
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

    async fn wait_for(timeout_ms: u64, mut predicate: impl FnMut() -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if predicate() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn monitor_pauses_without_dashboard_and_keeps_emergency_pause() {
        let dir = std::env::temp_dir().join(format!("pulso-risk-monitor-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store"),
        );
        store
            .insert(position("ETH-USDC", "ETH", 2.0, 100.0))
            .await
            .expect("posición");
        let mut cfg_value = Config {
            trading_mode: TradingMode::Paper,
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string()],
            ..Default::default()
        };
        cfg_value.state_dir = dir.clone();
        cfg_value.exchange_markets.quotes.insert(
            "USDC".to_string(),
            QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        let runtime = RuntimeConfig::from_config(&cfg_value);
        runtime.apply_to(&mut cfg_value);
        let cfg: SharedConfig = Arc::new(tokio::sync::RwLock::new(cfg_value));
        let broker: Arc<dyn Broker> = Arc::new(StubBroker {
            balances: BTreeMap::from([(
                "USDC".to_string(),
                AssetBalance {
                    available: 100.0,
                    in_order: 0.0,
                },
            )]),
        });
        // 100 USDC + 2 ETH compradas a 100 y marcadas a 40: capital operativo 880
        // frente a un capital inicial de 1000, drawdown > 10 %.
        let market: Arc<dyn MarketData> = Arc::new(StubMarket {
            quote: Mutex::new(40.0),
            prices_error: false,
        });
        let rules = Arc::new(rules());
        let (bus, mut rx) = EventBus::new(32);
        let control = BotControl::new();
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        let monitor = RiskMonitorAgent::new(
            cfg,
            broker,
            market,
            rules,
            store,
            bus,
            control.clone(),
            risk.clone(),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { monitor.run(shutdown_rx).await });

        assert!(
            wait_for(3000, || control.is_paused()
                && risk.buy_block_reason().is_some())
            .await,
            "el monitor de riesgo no pausó el bot a tiempo"
        );
        let mut saw_pause = false;
        while let Ok(TradingEvent { event, .. }) = rx.try_recv() {
            if matches!(event, Event::RiskAutoPaused { .. }) {
                saw_pause = true;
            }
        }
        assert!(saw_pause, "debe emitir RiskAutoPaused");
        let snap = risk.portfolio_snapshot();
        assert!(
            (snap.equity_quote - 180.0).abs() < 1e-6,
            "equity={}",
            snap.equity_quote
        );

        // La emergencia no se deshace al recuperar el capital; solo al reanudar manualmente.
        risk.engage_emergency("prueba");
        control.set_paused(true);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(control.is_paused());
        assert!(risk.buy_block_reason().is_some());

        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn monitor_snapshot_with_missing_fx_is_not_valued_at_one_and_limits_reject() {
        let dir = std::env::temp_dir().join(format!("pulso-risk-fx-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store"),
        );
        let mut cfg_value = Config {
            trading_mode: TradingMode::Paper,
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string(), "EUR".to_string()],
            ..Default::default()
        };
        cfg_value.state_dir = dir.clone();
        cfg_value.exchange_markets.quotes.insert(
            "USDC".to_string(),
            QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        let runtime = RuntimeConfig::from_config(&cfg_value);
        runtime.apply_to(&mut cfg_value);
        let cfg_arc: SharedConfig = Arc::new(tokio::sync::RwLock::new(cfg_value.clone()));
        let broker: Arc<dyn Broker> = Arc::new(StubBroker {
            balances: BTreeMap::from([
                (
                    "USDC".to_string(),
                    AssetBalance {
                        available: 100.0,
                        in_order: 0.0,
                    },
                ),
                (
                    "EUR".to_string(),
                    AssetBalance {
                        available: 500.0,
                        in_order: 0.0,
                    },
                ),
            ]),
        });
        let market: Arc<dyn MarketData> = Arc::new(StubMarket {
            quote: Mutex::new(100.0),
            prices_error: true,
        });
        let mut rich_rules = rules();
        rich_rules
            .rules
            .insert("EUR-USDC".to_string(), rule("EUR-USDC", "EUR", "USDC"));
        let rules = Arc::new(rich_rules);
        let (bus, _rx) = EventBus::new(32);
        let control = BotControl::new();
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(600.0);
        let monitor = RiskMonitorAgent::new(
            cfg_arc.clone(),
            broker,
            market,
            rules,
            store,
            bus,
            control,
            risk.clone(),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { monitor.run(shutdown_rx).await });

        assert!(
            wait_for(3000, || risk.portfolio_snapshot().updated_at.is_some()).await,
            "el monitor no publicó la cartera"
        );
        let snap = risk.portfolio_snapshot();
        assert!(!snap.valuation_complete);
        assert_eq!(snap.missing_fx_quotes, vec!["EUR".to_string()]);
        assert!(
            (snap.cash_quote - 100.0).abs() < 1e-9,
            "500 EUR no deben valorarse como 500 USDC: {}",
            snap.cash_quote
        );
        assert!(!snap.fx_rates.contains_key("EUR"));
        assert!((snap.equity_quote - 100.0).abs() < 1e-9);
        let cfg_check = cfg_arc.read().await.clone();
        let rejection = portfolio_limit_violation(&cfg_check, &snap, "ETH", "USDC", 10.0)
            .expect("con cartera incompleta debe rechazar la compra");
        assert!(
            rejection.contains("tipo de cambio") && rejection.contains("EUR"),
            "{rejection}"
        );
        assert!(
            risk.snapshot().auto_pause.is_none(),
            "una valoración incompleta no debe provocar pausas automáticas"
        );
        assert!(risk.snapshot().day_start_trading_equity.is_none());

        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn monitor_ignores_deposits_and_withdrawals_in_trading_equity() {
        let dir = std::env::temp_dir().join(format!("pulso-risk-flows-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store"),
        );
        store
            .insert(position("ETH-USDC", "ETH", 2.0, 100.0))
            .await
            .expect("posición");
        let mut cfg_value = Config {
            trading_mode: TradingMode::Paper,
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string()],
            ..Default::default()
        };
        cfg_value.state_dir = dir.clone();
        cfg_value.exchange_markets.quotes.insert(
            "USDC".to_string(),
            QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        let runtime = RuntimeConfig::from_config(&cfg_value);
        runtime.apply_to(&mut cfg_value);
        cfg_value.paper_fee_pct = 0.0;
        cfg_value.live_fee_pct = 0.0;
        let cfg: SharedConfig = Arc::new(tokio::sync::RwLock::new(cfg_value));
        let balances = Arc::new(Mutex::new(BTreeMap::from([(
            "USDC".to_string(),
            AssetBalance {
                available: 800.0,
                in_order: 0.0,
            },
        )])));
        let broker: Arc<dyn Broker> = Arc::new(MutableBroker {
            balances: balances.clone(),
        });
        let market: Arc<dyn MarketData> = Arc::new(StubMarket {
            quote: Mutex::new(100.0),
            prices_error: false,
        });
        let rules = Arc::new(rules());
        let (bus, _rx) = EventBus::new(128);
        let control = BotControl::new();
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        let monitor = RiskMonitorAgent::new(
            cfg,
            broker,
            market,
            rules,
            store,
            bus.clone(),
            control.clone(),
            risk.clone(),
        )
        .with_fast_poll();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { monitor.run(shutdown_rx).await });

        // 800 USDC + 2 ETH a 100 = 1000 de capital inicial.
        assert!(
            wait_for(2000, || {
                risk.snapshot().peak_trading_equity.is_some()
                    && risk.snapshot().day_start_trading_equity.is_some()
            })
            .await,
            "el monitor no inicializó la curva operativa"
        );
        let initial = risk.snapshot();
        assert!((initial.peak_trading_equity.unwrap() - 1000.0).abs() < 1e-6);
        assert!((initial.day_start_trading_equity.unwrap() - 1000.0).abs() < 1e-6);

        // Depósito de 500: el capital total sube a 1500, el operativo sigue en 1000.
        balances.lock().unwrap().get_mut("USDC").unwrap().available = 1300.0;
        assert!(
            wait_for(2000, || {
                (risk.portfolio_snapshot().equity_quote - 1500.0).abs() < 1e-6
            })
            .await,
            "el snapshot no reflejó el depósito"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        let after_deposit = risk.snapshot();
        assert!(after_deposit.auto_pause.is_none());
        assert!((after_deposit.peak_trading_equity.unwrap() - 1000.0).abs() < 1e-6);
        assert!((after_deposit.day_start_trading_equity.unwrap() - 1000.0).abs() < 1e-6);

        // Retirada de 700: el capital total baja a 800, el operativo sigue en 1000.
        balances.lock().unwrap().get_mut("USDC").unwrap().available = 600.0;
        assert!(
            wait_for(2000, || {
                (risk.portfolio_snapshot().equity_quote - 800.0).abs() < 1e-6
            })
            .await,
            "el snapshot no reflejó la retirada"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        let after_withdraw = risk.snapshot();
        assert!(
            after_withdraw.auto_pause.is_none(),
            "una retirada no debe simular drawdown: {:?}",
            after_withdraw.auto_pause
        );
        assert!((after_withdraw.peak_trading_equity.unwrap() - 1000.0).abs() < 1e-6);
        assert!((after_withdraw.day_start_trading_equity.unwrap() - 1000.0).abs() < 1e-6);

        // Una caída real de precio sí debe pausar: 1000 -> 880 es un drawdown del 12 %.
        bus.emit(
            Agent::SellMonitor,
            EventLevel::Info,
            Event::PositionMarked {
                symbol: "ETH-USDC".to_string(),
                price: 40.0,
                unrealized_pnl_gross_quote: -120.0,
                unrealized_pnl_net_quote: -120.0,
                unrealized_pnl_net_pct: -60.0,
                distance_to_stop_pct: -60.0,
                distance_to_take_profit_pct: 200.0,
            },
        );
        assert!(
            wait_for(2000, || risk.snapshot().auto_pause.is_some()).await,
            "la caída real de precio debe pausar"
        );
        let paused = risk.snapshot();
        let pause = paused.auto_pause.expect("pausa automática");
        assert_eq!(pause.kind, "drawdown");
        assert!(
            (paused.max_drawdown_pct - 12.0).abs() < 0.05,
            "drawdown={}",
            paused.max_drawdown_pct
        );
        assert!((paused.peak_trading_equity.unwrap() - 1000.0).abs() < 1e-6);
        assert!(control.is_paused());

        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
