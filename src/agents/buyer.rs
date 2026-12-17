use std::sync::{Arc, Mutex};

use chrono::Utc;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::agents::reconcile::ReconciliationHandle;
use crate::config::SharedConfig;
use crate::control::BotControl;
use crate::domain::{Position, TradeProposal, TradingMode};
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::{Broker, BuyLimits, ExchangeInfo, MarketData, SymbolRules};
use crate::risk::{correlation_rejection, portfolio_limit_violation, RiskHandle};
use crate::store::PositionStore;

/// Agente 4: ejecuta las compras a mercado y registra las posiciones abiertas.
pub struct BuyerAgent {
    cfg: SharedConfig,
    broker: Arc<dyn Broker>,
    market: Arc<dyn MarketData>,
    store: Arc<PositionStore>,
    rules: Arc<ExchangeInfo>,
    bus: EventBus,
    control: BotControl,
    reconciliation: ReconciliationHandle,
    risk: RiskHandle,
    blocked: Arc<Mutex<Option<String>>>,
}

impl BuyerAgent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: SharedConfig,
        broker: Arc<dyn Broker>,
        market: Arc<dyn MarketData>,
        store: Arc<PositionStore>,
        rules: Arc<ExchangeInfo>,
        bus: EventBus,
        control: BotControl,
        reconciliation: ReconciliationHandle,
        risk: RiskHandle,
    ) -> Self {
        Self {
            cfg,
            broker,
            market,
            store,
            rules,
            bus,
            control,
            reconciliation,
            risk,
            blocked: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn run(
        self,
        mut rx: mpsc::Receiver<Vec<TradeProposal>>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                msg = rx.recv() => {
                    let Some(proposals) = msg else { break; };
                    // El apagado solo se atiende entre lotes: una compra en curso siempre termina
                    // y se guarda antes de salir.
                    self.process(proposals).await;
                }
            }
        }
    }

    async fn process(&self, proposals: Vec<TradeProposal>) {
        if proposals.is_empty() || self.control.is_paused() {
            return;
        }
        if let Some(reason) = self.reconciliation_rejection() {
            for proposal in &proposals {
                self.reject(&proposal.symbol, &reason);
            }
            return;
        }
        if let Some(reason) = self.risk.buy_block_reason() {
            for proposal in &proposals {
                self.reject(
                    &proposal.symbol,
                    &format!("riesgo: pausa automática activa: {reason}"),
                );
            }
            return;
        }
        let mut available_by_quote = match self.broker.balances().await {
            Ok(balances) => balances,
            Err(error) => {
                self.bus.emit(
                    Agent::Buyer,
                    EventLevel::Error,
                    Event::AgentError {
                        context: "comprador: consultar saldos".to_string(),
                        error: error.to_string(),
                    },
                );
                for proposal in &proposals {
                    self.reject(
                        &proposal.symbol,
                        &format!("no se pudo consultar el saldo: {error}"),
                    );
                }
                return;
            }
        };

        for proposal in proposals {
            let symbol = proposal.symbol.clone();
            if self.control.is_paused() {
                self.reject(&symbol, "bot en pausa: no se abren compras nuevas");
                continue;
            }
            if let Some(reason) = self.reconciliation_rejection() {
                self.reject(&symbol, &reason);
                continue;
            }
            if let Some(reason) = self.risk_rejection(&symbol) {
                self.reject(&symbol, &reason);
                continue;
            }
            let cfg = self.cfg.read().await.clone();
            let buy_limits = BuyLimits {
                max_spread_pct: cfg.max_spread_pct,
                max_slippage_pct: cfg.max_slippage_pct,
            };
            if self.store.len().await >= cfg.max_open_positions {
                self.reject(&symbol, "se alcanzó el máximo de posiciones abiertas");
                continue;
            }
            if self.store.contains_symbol(&symbol).await {
                self.reject(&symbol, "ya existe una posición abierta en este símbolo");
                continue;
            }
            let Some(rule) = self.rules.get(&symbol).cloned() else {
                self.reject(&symbol, "sin reglas de mercado para el símbolo");
                continue;
            };
            if !cfg.is_market_enabled(&rule) {
                self.reject(
                    &symbol,
                    "el mercado ya no está habilitado o no está en estado TRADING",
                );
                continue;
            }

            let quantity_str = rule.format_qty(proposal.quantity);
            let quantity = quantity_str.parse::<f64>().unwrap_or(0.0);
            if quantity <= 0.0 || !proposal.price.is_finite() || proposal.price <= 0.0 {
                self.reject(&symbol, "cantidad o precio de la propuesta inválidos");
                continue;
            }
            if !proposal.stop_loss_pct.is_finite()
                || proposal.stop_loss_pct <= 0.0
                || proposal.stop_loss_pct >= 100.0
                || !proposal.take_profit_pct.is_finite()
                || proposal.take_profit_pct <= 0.0
                || !proposal.score.is_finite()
            {
                self.reject(&symbol, "porcentajes de stop/take o score inválidos");
                continue;
            }

            let estimated_notional = quantity * proposal.price;
            let min_notional = rule.min_notional.max(cfg.min_order_quote);
            if estimated_notional < min_notional {
                self.reject(
                    &symbol,
                    &format!(
                        "nocional estimado {estimated_notional:.2} menor que el mínimo {min_notional:.2}"
                    ),
                );
                continue;
            }
            let quote_asset = rule.quote_asset.clone();
            let available = available_by_quote.get(&quote_asset).copied().unwrap_or(0.0);
            let estimated_fee = estimated_notional * cfg.effective_fee_pct() / 100.0;
            let estimated_slippage = estimated_notional * cfg.buy_buffer_pct / 100.0;
            let estimated_cost = estimated_notional + estimated_fee + estimated_slippage;
            if estimated_cost > available + 1e-9 {
                self.reject(
                    &symbol,
                    &format!(
                        "saldo insuficiente: se estiman {estimated_cost:.4} {quote_asset} (con comisión y margen) y hay {available:.4}"
                    ),
                );
                continue;
            }

            if self.control.is_paused() {
                self.reject(&symbol, "bot en pausa: no se abren compras nuevas");
                continue;
            }
            if let Some(reason) = self.reconciliation_rejection() {
                self.reject(&symbol, &reason);
                continue;
            }
            if let Some(reason) = self.risk_rejection(&symbol) {
                self.reject(&symbol, &reason);
                continue;
            }
            if let Some(reason) = self.portfolio_rejection(&cfg, &proposal, &rule).await {
                self.reject(&symbol, &reason);
                continue;
            }
            let client_order_id = if cfg.trading_mode == TradingMode::Live {
                Uuid::new_v4().to_string()
            } else {
                format!("bb-{}", Uuid::new_v4().simple())
            };
            self.bus.emit(
                Agent::Buyer,
                EventLevel::Info,
                Event::BuyOrderSubmitted {
                    symbol: symbol.clone(),
                    quantity,
                    estimated_price: proposal.price,
                    estimated_notional,
                    client_order_id: client_order_id.clone(),
                },
            );

            let fill = match self
                .broker
                .buy_market(&symbol, &quantity_str, &client_order_id, buy_limits)
                .await
            {
                Ok(fill) => fill,
                Err(error) => {
                    self.reject(&symbol, &format!("la orden falló: {error}"));
                    continue;
                }
            };

            if !fill.executed_qty.is_finite()
                || fill.executed_qty <= 0.0
                || !fill.avg_price.is_finite()
                || fill.avg_price <= 0.0
                || !fill.quote_qty.is_finite()
                || fill.quote_qty <= 0.0
                || !fill.fee_quote.is_finite()
                || fill.fee_quote < 0.0
                || !fill.fee_paid_quote.is_finite()
                || fill.fee_paid_quote < 0.0
            {
                let reason = format!(
                    "compra de {symbol} devolvió un fill inválido (orden {}; executedQty={}, avgPrice={}, quoteQty={}, fee={}); se bloquean compras nuevas",
                    fill.order_id, fill.executed_qty, fill.avg_price, fill.quote_qty, fill.fee_quote
                );
                self.bus.emit(
                    Agent::Buyer,
                    EventLevel::Error,
                    Event::AgentError {
                        context: "comprador: fill inválido tras compra".to_string(),
                        error: reason.clone(),
                    },
                );
                self.block_purchases(reason);
                return;
            }
            let spent_quote = fill.quote_qty + fill.fee_paid_quote;
            let remaining = available_by_quote.get(&quote_asset).copied().unwrap_or(0.0);
            available_by_quote.insert(quote_asset.clone(), (remaining - spent_quote).max(0.0));
            self.bus.emit(
                Agent::Buyer,
                EventLevel::Info,
                Event::OrderFilled { fill: fill.clone() },
            );

            let entry_price = fill.avg_price;
            let rounded_stop =
                rule.round_price(entry_price * (1.0 - proposal.stop_loss_pct / 100.0));
            let rounded_take =
                rule.round_price(entry_price * (1.0 + proposal.take_profit_pct / 100.0));
            // Los niveles se recalculan sobre el precio real de ejecución para mantener el riesgo.
            let stop_loss = if rounded_stop > 0.0 && rounded_stop < entry_price {
                rounded_stop
            } else {
                entry_price * (1.0 - proposal.stop_loss_pct / 100.0)
            };
            let take_profit = if rounded_take > entry_price {
                rounded_take
            } else {
                entry_price * (1.0 + proposal.take_profit_pct / 100.0)
            };

            // Solo la comisión pagada en quote sale de la caja; la cobrada en base ya reduce executed_qty.
            let quote_invested = fill.quote_qty + fill.fee_paid_quote;
            let position = Position {
                id: format!("pos-{}", Uuid::new_v4().simple()),
                symbol: symbol.clone(),
                base_asset: rule.base_asset.clone(),
                quantity: fill.executed_qty,
                entry_price,
                initial_stop_loss: stop_loss,
                stop_loss,
                take_profit,
                highest_price: entry_price,
                stop_loss_pct: proposal.stop_loss_pct,
                take_profit_pct: proposal.take_profit_pct,
                trailing_stop_pct: cfg.trailing_stop_pct,
                breakeven_at_r: cfg.breakeven_at_r,
                opened_at: Utc::now(),
                score: proposal.score,
                entry_order_id: fill.order_id.clone(),
                entry_client_order_id: fill.client_order_id.clone(),
                quote_invested,
                reasons: proposal.reasons.clone(),
                entry_fee_quote: fill.fee_quote,
                entry_slippage_pct: fill.slippage_pct,
                entry_spread_pct: fill.spread_pct,
                entry_reference_price: fill.reference_price,
                protection_order_id: None,
                protection_price: None,
            };

            match self.store.insert(position.clone()).await {
                Ok(()) => {
                    self.bus.emit(
                        Agent::Buyer,
                        EventLevel::Info,
                        Event::PositionOpened {
                            position: position.clone(),
                        },
                    );
                    if cfg.trading_mode == TradingMode::Live {
                        if let Err(error) = self.place_initial_protection(&position, &rule).await {
                            self.bus.emit(
                                Agent::Buyer,
                                EventLevel::Warn,
                                Event::AgentError {
                                    context: format!(
                                        "comprador: protección nativa stopLoss de {symbol}"
                                    ),
                                    error: format!(
                                        "{error}; la posición queda abierta y el vigilante de ventas reintentará colocarla"
                                    ),
                                },
                            );
                        }
                    }
                }
                Err(error) => {
                    let reason = format!(
                        "la compra de {symbol} se ejecutó (orden {}) pero NO se pudo guardar la posición: {error}; se bloquean compras nuevas hasta revisar la cuenta y reiniciar",
                        fill.order_id
                    );
                    self.bus.emit(
                        Agent::Buyer,
                        EventLevel::Error,
                        Event::AgentError {
                            context: format!(
                                "comprador: la compra de {symbol} se ejecutó (orden {}) pero NO se pudo guardar la posición; revísala y gestiónala manualmente",
                                fill.order_id
                            ),
                            error: error.to_string(),
                        },
                    );
                    self.block_purchases(reason);
                    return;
                }
            }
        }
    }

    async fn place_initial_protection(
        &self,
        position: &Position,
        rule: &SymbolRules,
    ) -> Result<(), String> {
        let qty = rule.round_qty_down(position.quantity);
        if qty <= 0.0 {
            return Err("la cantidad de la posición es 0 tras redondear".to_string());
        }
        let quantity_str = rule.format_qty(qty);
        let price_str = rule.format_price(position.stop_loss);
        let client_order_id = Uuid::new_v4().to_string();
        let order = self
            .broker
            .place_stop_loss(
                &position.symbol,
                &quantity_str,
                &price_str,
                &client_order_id,
            )
            .await
            .map_err(|error| error.to_string())?;
        if let Err(error) = self
            .store
            .set_protection(&position.symbol, &order.order_id, position.stop_loss)
            .await
        {
            self.bus.emit(
                Agent::Buyer,
                EventLevel::Error,
                Event::AgentError {
                    context: format!(
                        "comprador: guardar protección nativa de {} en {}",
                        position.symbol,
                        self.store.path().display()
                    ),
                    error,
                },
            );
        }
        self.bus.emit(
            Agent::Buyer,
            EventLevel::Info,
            Event::ProtectionOrder {
                symbol: position.symbol.clone(),
                order_id: order.order_id,
                stop_price: position.stop_loss,
                quantity: qty,
                status: "colocada".to_string(),
            },
        );
        Ok(())
    }

    async fn portfolio_rejection(
        &self,
        cfg: &crate::config::Config,
        proposal: &TradeProposal,
        rule: &SymbolRules,
    ) -> Option<String> {
        let snapshot = self.risk.portfolio_snapshot();
        if let Some(reason) = portfolio_limit_violation(
            cfg,
            &snapshot,
            &rule.base_asset,
            &rule.quote_asset,
            proposal.notional_quote,
        ) {
            return Some(format!("riesgo de cartera: {reason}"));
        }
        if cfg.max_correlation > 0.0 {
            let positions = self.store.snapshot().await;
            if !positions.is_empty() {
                if let Some(reason) = correlation_rejection(
                    &self.market,
                    cfg,
                    &positions,
                    &proposal.symbol,
                    &rule.quote_asset,
                )
                .await
                {
                    return Some(format!("riesgo de cartera: {reason}"));
                }
            }
        }
        None
    }

    fn block_purchases(&self, reason: String) {
        let mut blocked = self
            .blocked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if blocked.is_none() {
            *blocked = Some(reason);
        }
    }

    fn reconciliation_rejection(&self) -> Option<String> {
        if let Some(reason) = self
            .blocked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return Some(reason);
        }
        self.reconciliation
            .block_reason()
            .map(|reason| format!("reconciliación live bloqueada: {reason}"))
    }

    fn risk_rejection(&self, symbol: &str) -> Option<String> {
        if let Some(reason) = self.risk.buy_block_reason() {
            return Some(format!("riesgo: pausa automática activa: {reason}"));
        }
        self.risk.cooldown_until(symbol).map(|until| {
            format!(
                "símbolo en enfriamiento tras stop loss hasta {}",
                until.format("%Y-%m-%d %H:%M UTC")
            )
        })
    }

    fn reject(&self, symbol: &str, reason: &str) {
        self.bus.emit(
            Agent::Buyer,
            EventLevel::Warn,
            Event::BuyRejected {
                symbol: symbol.to_string(),
                reason: reason.to_string(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::RwLock;

    use async_trait::async_trait;

    use crate::agents::reconcile::ReconciliationHandle;
    use crate::config::Config;
    use crate::events::TradingEvent;
    use crate::exchange::{AssetBalance, ExchangeError, OpenOrder};

    struct NeverCalledBroker {
        calls: Arc<AtomicUsize>,
    }

    struct NoMarket;

    #[async_trait]
    impl MarketData for NoMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
            Ok(ExchangeInfo::default())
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
            Err(ExchangeError::State(
                "mercado no usado en la prueba".to_string(),
            ))
        }
        async fn prices(
            &self,
            _symbols: &[String],
        ) -> Result<std::collections::HashMap<String, f64>, ExchangeError> {
            Ok(std::collections::HashMap::new())
        }
        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<crate::exchange::OrderBook, ExchangeError> {
            Ok(crate::exchange::OrderBook {
                bids: Vec::new(),
                asks: Vec::new(),
            })
        }
    }

    #[async_trait]
    impl Broker for NeverCalledBroker {
        async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(BTreeMap::from([("USDC".to_string(), 1000.0)]))
        }

        async fn free_balance(&self, _asset: &str) -> Result<f64, ExchangeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(1000.0)
        }

        async fn account_balances(&self) -> Result<BTreeMap<String, AssetBalance>, ExchangeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(BTreeMap::new())
        }

        async fn open_orders(&self) -> Result<Vec<OpenOrder>, ExchangeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: BuyLimits,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ExchangeError::State("no se debió comprar".to_string()))
        }

        async fn sell_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ExchangeError::State("no se debió vender".to_string()))
        }
    }

    fn proposal(symbol: &str) -> TradeProposal {
        TradeProposal {
            symbol: symbol.to_string(),
            price: 0.12,
            quantity: 100.0,
            notional_quote: 12.0,
            stop_loss: 0.118,
            take_profit: 0.124,
            stop_loss_pct: 1.5,
            take_profit_pct: 3.0,
            risk_quote: 0.2,
            score: 75.0,
            reasons: vec!["prueba".to_string()],
        }
    }

    #[tokio::test]
    async fn blocked_reconciliation_rejects_purchases_without_calling_broker() {
        let cfg: SharedConfig = Arc::new(RwLock::new(Config::default()));
        let calls = Arc::new(AtomicUsize::new(0));
        let broker: Arc<dyn Broker> = Arc::new(NeverCalledBroker {
            calls: calls.clone(),
        });
        let dir = std::env::temp_dir().join(format!("pulso-buyer-{}", Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store temporal"),
        );
        let rules = Arc::new(ExchangeInfo::default());
        let (bus, mut rx) = EventBus::new(16);
        let reconciliation = ReconciliationHandle::pending_live();
        let buyer = BuyerAgent::new(
            cfg,
            broker,
            Arc::new(NoMarket),
            store,
            rules,
            bus.clone(),
            BotControl::new(),
            reconciliation,
            RiskHandle::in_memory(),
        );

        buyer.process(vec![proposal("ADA-USDC")]).await;

        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "el broker no debe recibir llamadas"
        );
        let event: TradingEvent =
            tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .expect("evento de rechazo")
                .expect("bus abierto");
        assert_eq!(event.level, EventLevel::Warn);
        assert!(
            event.summary().contains("reconciliación live bloqueada"),
            "summary={}",
            event.summary()
        );
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn disabled_market_rejects_proposal_without_calling_buy() {
        use crate::exchange::SymbolRules;

        let cfg: SharedConfig = Arc::new(RwLock::new(Config::default()));
        let calls = Arc::new(AtomicUsize::new(0));
        let broker: Arc<dyn Broker> = Arc::new(NeverCalledBroker {
            calls: calls.clone(),
        });
        let dir = std::env::temp_dir().join(format!("pulso-buyer-market-{}", Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store temporal"),
        );
        let mut exchange = ExchangeInfo::default();
        exchange.rules.insert(
            "ADA-USDC".to_string(),
            SymbolRules {
                symbol: "ADA-USDC".to_string(),
                base_asset: "ADA".to_string(),
                quote_asset: "USDC".to_string(),
                status: "TRADING".to_string(),
                tick_size: "0.0001".to_string(),
                step_size: "1".to_string(),
                min_qty: 1.0,
                max_qty: 1_000_000.0,
                min_notional: 1.0,
                max_notional: None,
            },
        );
        let (bus, mut rx) = EventBus::new(16);
        let buyer = BuyerAgent::new(
            cfg,
            broker,
            Arc::new(NoMarket),
            store,
            Arc::new(exchange),
            bus,
            BotControl::new(),
            ReconciliationHandle::new(),
            RiskHandle::in_memory(),
        );

        buyer.process(vec![proposal("ADA-USDC")]).await;

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "solo debe consultar saldos"
        );
        let event: TradingEvent =
            tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .expect("evento de rechazo")
                .expect("bus abierto");
        assert!(
            event.summary().contains("no está habilitado"),
            "summary={}",
            event.summary()
        );
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn portfolio_exposure_limit_rejects_purchase_before_broker_order() {
        use crate::exchange::SymbolRules;
        use crate::risk::PortfolioSnapshot;

        let mut config = Config::default();
        config.exchange_markets.quotes.insert(
            "USDC".to_string(),
            crate::config::QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        let cfg: SharedConfig = Arc::new(RwLock::new(config));
        let calls = Arc::new(AtomicUsize::new(0));
        let broker: Arc<dyn Broker> = Arc::new(NeverCalledBroker {
            calls: calls.clone(),
        });
        let dir = std::env::temp_dir().join(format!("pulso-buyer-portfolio-{}", Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store temporal"),
        );
        let mut exchange = ExchangeInfo::default();
        exchange.rules.insert(
            "ADA-USDC".to_string(),
            SymbolRules {
                symbol: "ADA-USDC".to_string(),
                base_asset: "ADA".to_string(),
                quote_asset: "USDC".to_string(),
                status: "TRADING".to_string(),
                tick_size: "0.0001".to_string(),
                step_size: "1".to_string(),
                min_qty: 1.0,
                max_qty: 1_000_000.0,
                min_notional: 1.0,
                max_notional: None,
            },
        );
        let risk = RiskHandle::in_memory();
        risk.set_portfolio(PortfolioSnapshot {
            equity_quote: 1000.0,
            cash_quote: 200.0,
            positions_value_quote: 800.0,
            total_exposure_quote: 800.0,
            exposure_by_base: BTreeMap::from([("BTC".to_string(), 800.0)]),
            exposure_by_quote: BTreeMap::from([("USDC".to_string(), 800.0)]),
            fx_rates: BTreeMap::from([("USDC".to_string(), 1.0)]),
            valuation_quote: "USDC".to_string(),
            valuation_complete: true,
            missing_fx_quotes: Vec::new(),
            updated_at: Some(chrono::Utc::now()),
        });
        let (bus, mut rx) = EventBus::new(16);
        let buyer = BuyerAgent::new(
            cfg,
            broker,
            Arc::new(NoMarket),
            store,
            Arc::new(exchange),
            bus,
            BotControl::new(),
            ReconciliationHandle::new(),
            risk,
        );

        buyer.process(vec![proposal("ADA-USDC")]).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "solo debe consultar saldos; no debe enviar orden"
        );
        let event: TradingEvent =
            tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .expect("evento de rechazo")
                .expect("bus abierto");
        assert!(
            event.summary().contains("riesgo de cartera")
                && event.summary().contains("exposición total"),
            "summary={}",
            event.summary()
        );
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn risk_pause_and_cooldown_reject_purchases_without_calling_broker() {
        let cfg: SharedConfig = Arc::new(RwLock::new(Config::default()));
        let calls = Arc::new(AtomicUsize::new(0));
        let broker: Arc<dyn Broker> = Arc::new(NeverCalledBroker {
            calls: calls.clone(),
        });
        let dir = std::env::temp_dir().join(format!("pulso-buyer-risk-{}", Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store temporal"),
        );
        let rules = Arc::new(ExchangeInfo::default());
        let (bus, mut rx) = EventBus::new(16);
        let risk = RiskHandle::in_memory();
        let until = risk
            .record_stop_loss("ADA-USDC", 60)
            .expect("cooldown registrado");
        assert!(until > chrono::Utc::now());
        let buyer = BuyerAgent::new(
            cfg.clone(),
            broker.clone(),
            Arc::new(NoMarket),
            store.clone(),
            rules.clone(),
            bus.clone(),
            BotControl::new(),
            ReconciliationHandle::new(),
            risk.clone(),
        );

        buyer.process(vec![proposal("ADA-USDC")]).await;
        // Solo consulta el saldo libre; no llega a llamar a buy_market.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let event: TradingEvent =
            tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .expect("evento de enfriamiento")
                .expect("bus abierto");
        assert!(
            event.summary().contains("enfriamiento tras stop loss"),
            "summary={}",
            event.summary()
        );

        let risk_paused = RiskHandle::in_memory();
        risk_paused.ensure_initial_capital(1000.0);
        risk_paused.observe_equity(1000.0, 3.0, 0.0, chrono::Utc::now());
        risk_paused.observe_equity(900.0, 3.0, 0.0, chrono::Utc::now());
        assert!(risk_paused.buy_block_reason().is_some());
        let buyer_paused = BuyerAgent::new(
            cfg,
            broker,
            Arc::new(NoMarket),
            store,
            rules,
            bus,
            BotControl::new(),
            ReconciliationHandle::new(),
            risk_paused,
        );
        buyer_paused.process(vec![proposal("BTC-USDC")]).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let event: TradingEvent =
            tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .expect("evento de pausa")
                .expect("bus abierto");
        assert!(
            event.summary().contains("pausa automática"),
            "summary={}",
            event.summary()
        );
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
