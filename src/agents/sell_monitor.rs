use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use crate::config::{Config, SharedConfig};
use crate::domain::{ExitReason, Fill, Position, TradingMode};
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::{Broker, ExchangeInfo, MarketData, ProtectionStatus, SymbolRules};
use crate::risk::RiskHandle;
use crate::store::{PositionStore, RemoveResult};

const MANUAL_CLOSE_TIMEOUT: Duration = Duration::from_secs(45);
const MANUAL_CLOSE_QUEUE_TIMEOUT: Duration = Duration::from_secs(5);
const MANUAL_CLOSE_QUEUE: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct ManualCloseReport {
    pub symbol: String,
    pub quantity_sold: f64,
    pub remaining_quantity: f64,
    pub exit_price: f64,
    pub net_pnl_quote: f64,
    pub net_pnl_pct: f64,
}

#[derive(Debug)]
pub enum ManualCloseResult {
    Closed(ManualCloseReport),
    NotFound,
    Failed(String),
}

pub struct ManualCloseRequest {
    symbol: String,
    reply: oneshot::Sender<ManualCloseResult>,
}

/// Canal para pedir cierres manuales al vigilante de ventas.
#[derive(Clone)]
pub struct ManualCloseHandle {
    tx: mpsc::Sender<ManualCloseRequest>,
}

impl ManualCloseHandle {
    pub fn new() -> (Self, mpsc::Receiver<ManualCloseRequest>) {
        let (tx, rx) = mpsc::channel(MANUAL_CLOSE_QUEUE);
        (Self { tx }, rx)
    }

    /// Envía la orden al vigilante y espera el resultado real de la venta.
    pub async fn close(&self, symbol: &str) -> ManualCloseResult {
        let (reply, response) = oneshot::channel();
        let request = ManualCloseRequest {
            symbol: symbol.to_string(),
            reply,
        };
        match tokio::time::timeout(MANUAL_CLOSE_QUEUE_TIMEOUT, self.tx.send(request)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                return ManualCloseResult::Failed(
                    "El vigilante de ventas no está disponible.".to_string(),
                );
            }
            Err(_) => {
                return ManualCloseResult::Failed(
                    "El vigilante de ventas está ocupado; no se pudo encolar el cierre. Reintenta en unos segundos."
                        .to_string(),
                );
            }
        }
        match tokio::time::timeout(MANUAL_CLOSE_TIMEOUT, response).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                ManualCloseResult::Failed("El vigilante de ventas no respondió.".to_string())
            }
            Err(_) => ManualCloseResult::Failed(
                "El cierre tardó más de 45 s y puede seguir en curso; revisa la posición antes de reintentar."
                    .to_string(),
            ),
        }
    }
}

/// Agente 5: vigila las posiciones abiertas y vende cuando saltan stop loss, take profit, trailing o cierre manual.
pub struct SellMonitorAgent {
    cfg: SharedConfig,
    market: Arc<dyn MarketData>,
    broker: Arc<dyn Broker>,
    store: Arc<PositionStore>,
    rules: Arc<ExchangeInfo>,
    bus: EventBus,
    risk: RiskHandle,
}

impl SellMonitorAgent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: SharedConfig,
        market: Arc<dyn MarketData>,
        broker: Arc<dyn Broker>,
        store: Arc<PositionStore>,
        rules: Arc<ExchangeInfo>,
        bus: EventBus,
        risk: RiskHandle,
    ) -> Self {
        Self {
            cfg,
            market,
            broker,
            store,
            rules,
            bus,
            risk,
        }
    }

    pub async fn run(
        self,
        mut shutdown: watch::Receiver<bool>,
        mut manual_rx: mpsc::Receiver<ManualCloseRequest>,
    ) {
        let mut ticker_clock = tokio::time::interval(Duration::from_secs(1));
        ticker_clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_tick: Option<Instant> = None;
        let mut last_heartbeat: Option<Instant> = None;
        let mut sell_failures: HashMap<String, u32> = HashMap::new();
        let mut protection_failures: HashMap<String, u32> = HashMap::new();
        let mut manual_open = true;

        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                request = manual_rx.recv(), if manual_open => match request {
                    Some(request) => {
                        let cfg = self.cfg.read().await.clone();
                        let result = self.manual_close(&cfg, &request.symbol).await;
                        let _ = request.reply.send(result);
                    }
                    None => manual_open = false,
                },
                _ = ticker_clock.tick() => {
                    let cfg = self.cfg.read().await.clone();
                    let due = last_tick.is_none_or(|at| {
                        at.elapsed() >= Duration::from_secs(cfg.sell_check_interval_secs)
                    });
                    if !due {
                        continue;
                    }
                    last_tick = Some(Instant::now());
                    // Un tick completo (incluida una venta en curso) termina antes de salir.
                    self.tick(
                        &cfg,
                        &mut last_heartbeat,
                        &mut sell_failures,
                        &mut protection_failures,
                    )
                    .await;
                }
            }
        }
    }

    async fn tick(
        &self,
        cfg: &Config,
        last_heartbeat: &mut Option<Instant>,
        sell_failures: &mut HashMap<String, u32>,
        protection_failures: &mut HashMap<String, u32>,
    ) {
        let positions = self.store.snapshot().await;

        let heartbeat_due = match last_heartbeat {
            None => true,
            Some(last) => last.elapsed() >= Duration::from_secs(cfg.heartbeat_interval_secs),
        };
        if heartbeat_due {
            let quote_balances = self.quote_balances(cfg).await;
            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Info,
                Event::Heartbeat {
                    open_positions: positions.len(),
                    symbols: positions.iter().map(|p| p.symbol.clone()).collect(),
                    quote_balances,
                },
            );
            *last_heartbeat = Some(Instant::now());
        }

        if positions.is_empty() {
            sell_failures.clear();
            protection_failures.clear();
            return;
        }

        // Con la API en espera no se piden cotizaciones ni se repiten errores en cada tick.
        if self.market.rate_limit_remaining().is_some() {
            return;
        }

        let active_symbols: HashSet<String> = positions.iter().map(|p| p.symbol.clone()).collect();
        let symbols: Vec<String> = positions.iter().map(|p| p.symbol.clone()).collect();
        let quotes = match self.market.quotes(&symbols).await {
            Ok(quotes) => quotes,
            Err(error) => {
                self.bus.emit(
                    Agent::SellMonitor,
                    EventLevel::Error,
                    Event::AgentError {
                        context: "ventas: obtener cotizaciones de posiciones".to_string(),
                        error: error.to_string(),
                    },
                );
                return;
            }
        };

        for position in positions {
            let Some(quote) = quotes.get(&position.symbol) else {
                self.bus.emit(
                    Agent::SellMonitor,
                    EventLevel::Error,
                    Event::AgentError {
                        context: format!("ventas: sin cotización para {}", position.symbol),
                        error: "el exchange no devolvió cotización para el símbolo".to_string(),
                    },
                );
                continue;
            };
            let bid = quote.bid;
            let ask = quote.ask;
            if !bid.is_finite() || bid <= 0.0 {
                continue;
            }
            // La marca usa el último precio; si faltara, usa el punto medio del bid/ask.
            let price = if quote.last.is_finite() && quote.last > 0.0 {
                quote.last
            } else if ask.is_finite() && ask > bid {
                (bid + ask) / 2.0
            } else {
                bid
            };

            // Marca en vivo para el dashboard y el histórico de marcas del JSONL.
            let fee_pct = cfg.effective_fee_pct();
            let entry_fee = position.resolved_entry_fee(fee_pct);
            let quote_invested = position.resolved_quote_invested(fee_pct);
            let gross = (price - position.entry_price) * position.quantity;
            let exit_fee_est = price * position.quantity * fee_pct / 100.0;
            let net = gross - entry_fee - exit_fee_est;
            let net_pct = if quote_invested > 0.0 {
                net / quote_invested * 100.0
            } else {
                0.0
            };
            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Info,
                Event::PositionMarked {
                    symbol: position.symbol.clone(),
                    price,
                    unrealized_pnl_gross_quote: gross,
                    unrealized_pnl_net_quote: net,
                    unrealized_pnl_net_pct: net_pct,
                    distance_to_stop_pct: (price - position.stop_loss) / price * 100.0,
                    distance_to_take_profit_pct: (position.take_profit - price) / price * 100.0,
                },
            );

            // Las ventas se disparan con el bid, que es el precio realmente disponible al vender.
            if let Some(reason) = exit_reason_for(&position, bid) {
                self.close_position(cfg, &position, bid, reason, sell_failures)
                    .await;
                continue;
            }

            self.maybe_update_trailing(&position, bid).await;
            if cfg.trading_mode == TradingMode::Live {
                if let Some(rule) = self.rules.get(&position.symbol) {
                    let fresh = self
                        .store
                        .snapshot()
                        .await
                        .into_iter()
                        .find(|candidate| candidate.symbol == position.symbol);
                    if let Some(fresh) = fresh {
                        match self.ensure_native_protection(cfg, &fresh, rule).await {
                            Ok(()) => {
                                protection_failures.remove(&position.symbol);
                            }
                            Err(error) => {
                                let attempts = protection_failures
                                    .entry(position.symbol.clone())
                                    .or_insert(0);
                                *attempts += 1;
                                if *attempts <= 3 || attempts.is_multiple_of(10) {
                                    self.bus.emit(
                                        Agent::SellMonitor,
                                        EventLevel::Warn,
                                        Event::AgentError {
                                            context: format!(
                                                "protección nativa stopLoss de {} (intento {})",
                                                position.symbol, *attempts
                                            ),
                                            error,
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        sell_failures.retain(|symbol, _| active_symbols.contains(symbol));
        protection_failures.retain(|symbol, _| active_symbols.contains(symbol));
    }

    /// Saldo libre de todas las cotizaciones relevantes (habilitadas y moneda de valoración).
    async fn quote_balances(&self, cfg: &Config) -> Vec<(String, f64)> {
        let Ok(balances) = self.broker.balances().await else {
            return Vec::new();
        };
        let mut quotes = cfg.quote_assets.clone();
        quotes.push(cfg.quote_asset.clone());
        quotes.sort();
        quotes.dedup();
        quotes
            .into_iter()
            .filter_map(|quote| {
                balances
                    .iter()
                    .find(|(asset, _)| asset.eq_ignore_ascii_case(&quote))
                    .map(|(_, amount)| (quote, *amount))
            })
            .filter(|(_, amount)| amount.is_finite())
            .collect()
    }

    /// Mantiene una orden stopLoss nativa en modo live: la coloca si falta y la recrea
    /// cuando el trailing sube el stop. Si falla, el bot sigue vigilando la posición.
    async fn ensure_native_protection(
        &self,
        cfg: &Config,
        position: &Position,
        rule: &SymbolRules,
    ) -> Result<(), String> {
        if cfg.trading_mode != TradingMode::Live {
            return Ok(());
        }
        let desired_stop = rule.round_price(position.stop_loss);
        if desired_stop <= 0.0 {
            return Err("stop de protección inválido".to_string());
        }
        if let Some(order_id) = position.protection_order_id.as_deref() {
            let price_matches = position
                .protection_price
                .map(|saved| (saved - desired_stop).abs() <= desired_stop.abs() * 1e-9 + 1e-12)
                .unwrap_or(false);
            if price_matches && !order_id.trim().is_empty() {
                return Ok(());
            }
            self.cancel_native_protection(cfg, position).await?;
        }
        self.place_native_protection(&position.symbol, position.quantity, desired_stop, rule)
            .await
    }

    async fn cancel_native_protection(
        &self,
        cfg: &Config,
        position: &Position,
    ) -> Result<(), String> {
        if cfg.trading_mode != TradingMode::Live {
            return Ok(());
        }
        let Some(order_id) = position.protection_order_id.as_deref() else {
            return Ok(());
        };
        if order_id.trim().is_empty() {
            return Ok(());
        }
        self.broker
            .cancel_stop_loss(&position.symbol, order_id)
            .await
            .map_err(|error| {
                format!(
                    "no se pudo cancelar la protección nativa {order_id} de {}: {error}",
                    position.symbol
                )
            })?;
        if let Err(error) = self.store.clear_protection(&position.symbol).await {
            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Error,
                Event::AgentError {
                    context: format!(
                        "ventas: borrar protección nativa de {} en {}",
                        position.symbol,
                        self.store.path().display()
                    ),
                    error,
                },
            );
        }
        self.bus.emit(
            Agent::SellMonitor,
            EventLevel::Info,
            Event::ProtectionOrder {
                symbol: position.symbol.clone(),
                order_id: order_id.to_string(),
                stop_price: position.protection_price.unwrap_or(position.stop_loss),
                quantity: position.quantity,
                status: "cancelada".to_string(),
            },
        );
        Ok(())
    }

    async fn place_native_protection(
        &self,
        symbol: &str,
        quantity: f64,
        stop_price: f64,
        rule: &SymbolRules,
    ) -> Result<(), String> {
        let qty = rule.round_qty_down(quantity);
        if qty <= 0.0 {
            return Err("cantidad de protección 0 tras redondear".to_string());
        }
        let quantity_str = rule.format_qty(qty);
        let price_str = rule.format_price(stop_price);
        let client_order_id = Uuid::new_v4().to_string();
        let order = self
            .broker
            .place_stop_loss(symbol, &quantity_str, &price_str, &client_order_id)
            .await
            .map_err(|error| error.to_string())?;
        if let Err(error) = self
            .store
            .set_protection(symbol, &order.order_id, stop_price)
            .await
        {
            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Error,
                Event::AgentError {
                    context: format!(
                        "ventas: guardar protección nativa de {symbol} en {}",
                        self.store.path().display()
                    ),
                    error,
                },
            );
        }
        self.bus.emit(
            Agent::SellMonitor,
            EventLevel::Info,
            Event::ProtectionOrder {
                symbol: symbol.to_string(),
                order_id: order.order_id,
                stop_price,
                quantity: qty,
                status: "colocada".to_string(),
            },
        );
        Ok(())
    }

    async fn maybe_update_trailing(&self, position: &Position, price: f64) {
        let Some((highest, new_stop_loss)) =
            plan_level_update(position, price, self.rules.get(&position.symbol))
        else {
            return;
        };

        match self
            .store
            .update_levels(&position.symbol, highest, new_stop_loss)
            .await
        {
            Ok(Some(update)) => {
                if (update.new_stop_loss - update.old_stop_loss).abs() > f64::EPSILON {
                    self.bus.emit(
                        Agent::SellMonitor,
                        EventLevel::Info,
                        Event::PositionUpdated {
                            symbol: position.symbol.clone(),
                            old_stop_loss: update.old_stop_loss,
                            new_stop_loss: update.new_stop_loss,
                            highest_price: update.highest_price,
                            reason: format!(
                                "trailing {:.2}% (máximo {})",
                                position.trailing_stop_pct, update.highest_price
                            ),
                        },
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                self.bus.emit(
                    Agent::SellMonitor,
                    EventLevel::Error,
                    Event::AgentError {
                        context: format!("ventas: guardar trailing de {}", position.symbol),
                        error: format!("{error:#}"),
                    },
                );
            }
        }
    }

    async fn close_position(
        &self,
        cfg: &Config,
        position: &Position,
        trigger_price: f64,
        reason: ExitReason,
        sell_failures: &mut HashMap<String, u32>,
    ) {
        match self
            .execute_close(cfg, position, trigger_price, reason)
            .await
        {
            Ok(report) => {
                sell_failures.remove(&position.symbol);
                if report.remaining_quantity <= 1e-12 && reason == ExitReason::StopLoss {
                    self.risk
                        .record_stop_loss(&position.symbol, cfg.cooldown_after_stop_minutes);
                }
            }
            Err(error) => self.sell_failed(position, &error, sell_failures),
        }
    }

    async fn manual_close(&self, cfg: &Config, symbol: &str) -> ManualCloseResult {
        let Some(position) = self
            .store
            .snapshot()
            .await
            .into_iter()
            .find(|position| position.symbol == symbol)
        else {
            return ManualCloseResult::NotFound;
        };
        let price = match self
            .market
            .quotes(std::slice::from_ref(&position.symbol))
            .await
        {
            Ok(quotes) => quotes
                .get(&position.symbol)
                .map(|quote| quote.bid)
                .filter(|price| price.is_finite() && *price > 0.0),
            Err(_) => None,
        };
        let Some(price) = price else {
            let reason = format!("no se pudo obtener la cotización actual de {symbol}");
            self.manual_close_failed(symbol, &reason);
            return ManualCloseResult::Failed(reason);
        };
        match self
            .execute_close(cfg, &position, price, ExitReason::Manual)
            .await
        {
            Ok(report) => ManualCloseResult::Closed(report),
            Err(reason) => {
                self.manual_close_failed(symbol, &reason);
                ManualCloseResult::Failed(reason)
            }
        }
    }

    fn manual_close_failed(&self, symbol: &str, reason: &str) {
        self.bus.emit(
            Agent::SellMonitor,
            EventLevel::Error,
            Event::SellFailed {
                symbol: symbol.to_string(),
                reason: reason.to_string(),
                attempts: 1,
            },
        );
    }

    async fn execute_close(
        &self,
        cfg: &Config,
        position: &Position,
        trigger_price: f64,
        reason: ExitReason,
    ) -> Result<ManualCloseReport, String> {
        let Some(rule) = self.rules.get(&position.symbol) else {
            return Err("sin reglas de mercado para el símbolo".to_string());
        };
        if !rule.is_trading() {
            return Err(format!(
                "el mercado {} no está en estado TRADING",
                position.symbol
            ));
        }
        // En live la orden stopLoss bloquea el activo base. Antes de cancelarla se consulta:
        // si ya saltó en el exchange, se contabiliza su fill real en vez de intentar vender
        // otra vez (la orden ya no se puede cancelar y el saldo libre puede ser cero).
        let mut native_fill = None;
        if cfg.trading_mode == TradingMode::Live {
            if let Some(order_id) = position
                .protection_order_id
                .as_deref()
                .filter(|id| !id.trim().is_empty())
            {
                match self
                    .broker
                    .protection_status(&position.symbol, order_id, trigger_price)
                    .await
                {
                    Ok(ProtectionStatus::Filled(fill)) => {
                        if let Err(error) = self.store.clear_protection(&position.symbol).await {
                            self.bus.emit(
                                Agent::SellMonitor,
                                EventLevel::Error,
                                Event::AgentError {
                                    context: format!(
                                        "ventas: borrar protección nativa ejecutada de {} en {}",
                                        position.symbol,
                                        self.store.path().display()
                                    ),
                                    error,
                                },
                            );
                        }
                        self.bus.emit(
                            Agent::SellMonitor,
                            EventLevel::Info,
                            Event::ProtectionOrder {
                                symbol: position.symbol.clone(),
                                order_id: order_id.to_string(),
                                stop_price: position.protection_price.unwrap_or(position.stop_loss),
                                quantity: fill.executed_qty,
                                status: "ejecutada".to_string(),
                            },
                        );
                        native_fill = Some(fill);
                    }
                    Ok(ProtectionStatus::Inactive) => {
                        if let Err(error) = self.store.clear_protection(&position.symbol).await {
                            self.bus.emit(
                                Agent::SellMonitor,
                                EventLevel::Error,
                                Event::AgentError {
                                    context: format!(
                                        "ventas: borrar protección nativa inactiva de {} en {}",
                                        position.symbol,
                                        self.store.path().display()
                                    ),
                                    error,
                                },
                            );
                        }
                    }
                    Ok(ProtectionStatus::Open) => {
                        self.cancel_native_protection(cfg, position).await?;
                    }
                    Err(error) => {
                        return Err(format!(
                            "no se pudo consultar la protección nativa {order_id} de {}: {error}",
                            position.symbol
                        ));
                    }
                }
            }
        } else {
            self.cancel_native_protection(cfg, position).await?;
        }

        let fill = if let Some(fill) = native_fill {
            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Warn,
                Event::SellTriggered {
                    symbol: position.symbol.clone(),
                    reason,
                    trigger_price,
                    quantity: fill.executed_qty,
                },
            );
            fill
        } else {
            let free_balance = self
                .broker
                .free_balance(&position.base_asset)
                .await
                .map_err(|error| {
                    format!(
                        "no se pudo consultar el saldo en {}: {error}",
                        position.base_asset
                    )
                })?;

            // Nunca vender más de lo que el bot compró, aunque la wallet tenga saldo previo.
            let usable = position.quantity.min(free_balance);
            let qty_rounded = rule.round_qty_down(usable);
            if qty_rounded <= 0.0 {
                return Err(format!(
                    "saldo disponible insuficiente en {} (libre={free_balance}, posición={})",
                    position.base_asset, position.quantity
                ));
            }
            if rule.min_qty > 0.0 && qty_rounded < rule.min_qty {
                return Err(format!(
                    "cantidad a vender {qty_rounded} menor que el mínimo del par {}",
                    rule.min_qty
                ));
            }
            let estimated_notional = qty_rounded * trigger_price;
            if estimated_notional < rule.min_notional {
                return Err(format!(
                    "nocional a vender {estimated_notional:.2} menor que el mínimo {} (posible polvo)",
                    rule.min_notional
                ));
            }

            let quantity_str = rule.format_qty(qty_rounded);
            let quantity = quantity_str.parse::<f64>().unwrap_or(qty_rounded);
            if quantity <= 0.0 {
                return Err("cantidad a vender inválida".to_string());
            }

            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Warn,
                Event::SellTriggered {
                    symbol: position.symbol.clone(),
                    reason,
                    trigger_price,
                    quantity,
                },
            );

            let client_order_id = if cfg.trading_mode == TradingMode::Live {
                Uuid::new_v4().to_string()
            } else {
                format!("bs-{}", Uuid::new_v4().simple())
            };
            self.broker
                .sell_market(&position.symbol, &quantity_str, &client_order_id)
                .await
                .map_err(|error| format!("la orden falló: {error}"))?
        };
        if !fill.executed_qty.is_finite()
            || fill.executed_qty <= 0.0
            || !fill.avg_price.is_finite()
            || fill.avg_price <= 0.0
            || !fill.quote_qty.is_finite()
            || fill.quote_qty < 0.0
            || !fill.fee_quote.is_finite()
            || fill.fee_quote < 0.0
        {
            return Err(format!(
                "la venta de {} devolvió un fill inválido (executedQty={}, avgPrice={}, quoteQty={}, fee={})",
                position.symbol, fill.executed_qty, fill.avg_price, fill.quote_qty, fill.fee_quote
            ));
        }
        self.bus.emit(
            Agent::SellMonitor,
            EventLevel::Info,
            Event::OrderFilled { fill: fill.clone() },
        );

        let accounting = close_accounting(position, &fill, cfg.effective_fee_pct());
        let remaining_quantity = (position.quantity - fill.executed_qty).max(0.0);
        let report = ManualCloseReport {
            symbol: position.symbol.clone(),
            quantity_sold: accounting.quantity_sold,
            remaining_quantity,
            exit_price: fill.avg_price,
            net_pnl_quote: accounting.net_pnl_quote,
            net_pnl_pct: accounting.net_pnl_pct,
        };

        if remaining_quantity > 1e-12 {
            let remaining_quote_invested =
                (position.quote_invested - accounting.quote_invested).max(0.0);
            let remaining_entry_fee =
                (position.entry_fee_quote - accounting.entry_fee_quote).max(0.0);
            if let Err(error) = self
                .store
                .resize_position(
                    &position.symbol,
                    remaining_quantity,
                    remaining_quote_invested,
                    remaining_entry_fee,
                )
                .await
            {
                self.bus.emit(
                    Agent::SellMonitor,
                    EventLevel::Error,
                    Event::AgentError {
                        context: format!(
                            "ventas: {} se redujo por venta parcial pero no se pudo guardar {}; la memoria ya tiene la cantidad restante",
                            position.symbol,
                            self.store.path().display()
                        ),
                        error,
                    },
                );
            }
            self.bus.emit(
                Agent::SellMonitor,
                EventLevel::Info,
                Event::PositionReduced {
                    symbol: position.symbol.clone(),
                    quantity_sold: accounting.quantity_sold,
                    remaining_quantity,
                    exit_price: fill.avg_price,
                    net_pnl_quote: accounting.net_pnl_quote,
                    net_pnl_pct: accounting.net_pnl_pct,
                    exit_order_id: fill.order_id.clone(),
                },
            );
            if cfg.trading_mode == TradingMode::Live {
                if let Err(error) = self
                    .place_native_protection(
                        &position.symbol,
                        remaining_quantity,
                        rule.round_price(position.stop_loss),
                        rule,
                    )
                    .await
                {
                    self.bus.emit(
                        Agent::SellMonitor,
                        EventLevel::Warn,
                        Event::AgentError {
                            context: format!(
                                "protección nativa tras venta parcial de {}: se reintentará en el próximo tick",
                                position.symbol
                            ),
                            error,
                        },
                    );
                }
            }
            return Ok(report);
        }

        let removed = match self.store.remove(&position.symbol).await {
            RemoveResult::Removed => true,
            RemoveResult::NotFound => {
                self.bus.emit(
                    Agent::SellMonitor,
                    EventLevel::Error,
                    Event::AgentError {
                        context: format!(
                            "ventas: {} se vendió pero ya no estaba en el almacén",
                            position.symbol
                        ),
                        error: "posición no encontrada".to_string(),
                    },
                );
                true
            }
            RemoveResult::PersistFailed { error } => match self.store.retry_persist().await {
                Ok(()) => true,
                Err(retry_error) => {
                    self.bus.emit(
                        Agent::SellMonitor,
                        EventLevel::Error,
                        Event::AgentError {
                            context: format!(
                                "ventas: {} se vendió pero no se pudo guardar {}; no se emite el cierre hasta revisar el archivo",
                                position.symbol,
                                self.store.path().display()
                            ),
                            error: format!("{error}; reintento: {retry_error}"),
                        },
                    );
                    false
                }
            },
        };
        if !removed {
            return Err(format!(
                "la venta de {} se ejecutó pero no se pudo guardar el cierre; revisa {} antes de reiniciar",
                position.symbol,
                self.store.path().display()
            ));
        }

        self.bus.emit(
            Agent::SellMonitor,
            EventLevel::Info,
            Event::PositionClosed {
                symbol: position.symbol.clone(),
                base_asset: position.base_asset.clone(),
                score: position.score,
                exit_reason: reason,
                quantity_sold: accounting.quantity_sold,
                original_quantity: position.quantity,
                entry_price: position.entry_price,
                exit_price: fill.avg_price,
                entry_slippage_pct: position.entry_slippage_pct,
                exit_slippage_pct: fill.slippage_pct,
                exit_spread_pct: fill.spread_pct,
                gross_pnl_quote: accounting.gross_pnl_quote,
                gross_pnl_pct: accounting.gross_pnl_pct,
                entry_fee_quote: accounting.entry_fee_quote,
                exit_fee_quote: accounting.exit_fee_quote,
                fees_quote: accounting.fees_quote,
                net_pnl_quote: accounting.net_pnl_quote,
                net_pnl_pct: accounting.net_pnl_pct,
                quote_invested: accounting.quote_invested,
                quote_received: accounting.quote_received,
                opened_at: position.opened_at,
                closed_at: Utc::now(),
                entry_order_id: position.entry_order_id.clone(),
                exit_order_id: fill.order_id,
            },
        );
        Ok(report)
    }

    fn sell_failed(
        &self,
        position: &Position,
        reason: &str,
        sell_failures: &mut HashMap<String, u32>,
    ) {
        let attempts = sell_failures.entry(position.symbol.clone()).or_insert(0);
        *attempts += 1;
        let attempts = *attempts;
        // Evita llenar el log si el error se repite; se reintenta en cada tick.
        if attempts <= 3 || attempts.is_multiple_of(10) {
            self.bus.emit(
                Agent::SellMonitor,
                if attempts <= 3 {
                    EventLevel::Error
                } else {
                    EventLevel::Warn
                },
                Event::SellFailed {
                    symbol: position.symbol.clone(),
                    reason: reason.to_string(),
                    attempts,
                },
            );
        }
    }
}

fn exit_reason_for(position: &Position, bid: f64) -> Option<ExitReason> {
    if !bid.is_finite() || bid <= 0.0 {
        return None;
    }
    if bid >= position.take_profit {
        Some(ExitReason::TakeProfit)
    } else if bid <= position.stop_loss {
        // Si el trailing ya subió el stop hasta la entrada o por encima, el cierre es
        // un trailing stop (normalmente con ganancia), no un stop loss inicial.
        if position.trailing_stop_pct > 0.0 && position.stop_loss >= position.entry_price {
            Some(ExitReason::TrailingStop)
        } else {
            Some(ExitReason::StopLoss)
        }
    } else {
        None
    }
}

struct CloseAccounting {
    quantity_sold: f64,
    gross_pnl_quote: f64,
    gross_pnl_pct: f64,
    entry_fee_quote: f64,
    exit_fee_quote: f64,
    fees_quote: f64,
    net_pnl_quote: f64,
    net_pnl_pct: f64,
    quote_invested: f64,
    quote_received: f64,
}

fn close_accounting(position: &Position, fill: &Fill, fee_pct: f64) -> CloseAccounting {
    let quantity_sold = fill.executed_qty;
    let gross_pnl_quote = (fill.avg_price - position.entry_price) * quantity_sold;
    let gross_pnl_pct = if position.entry_price > 0.0 {
        (fill.avg_price / position.entry_price - 1.0) * 100.0
    } else {
        0.0
    };
    let sold_fraction = if position.quantity > 0.0 {
        (quantity_sold / position.quantity).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let entry_fee_quote = position.resolved_entry_fee(fee_pct) * sold_fraction;
    let exit_fee_quote = fill.fee_quote;
    let fees_quote = entry_fee_quote + exit_fee_quote;
    let net_pnl_quote = gross_pnl_quote - fees_quote;
    let quote_invested = position.resolved_quote_invested(fee_pct) * sold_fraction;
    let net_pnl_pct = if quote_invested > 0.0 {
        net_pnl_quote / quote_invested * 100.0
    } else {
        0.0
    };
    // Recibido neto en equivalente de quote: descuenta la comisión de salida, cobre en quote o en base.
    let quote_received = fill.quote_qty - fill.fee_quote;
    CloseAccounting {
        quantity_sold,
        gross_pnl_quote,
        gross_pnl_pct,
        entry_fee_quote,
        exit_fee_quote,
        fees_quote,
        net_pnl_quote,
        net_pnl_pct,
        quote_invested,
        quote_received,
    }
}

/// Calcula el nuevo máximo favorable y, si el trailing está activo, el nuevo stop.
/// Devuelve None si no hay nada que actualizar.
fn plan_level_update(
    position: &Position,
    price: f64,
    rule: Option<&SymbolRules>,
) -> Option<(f64, Option<f64>)> {
    if !price.is_finite() || price <= 0.0 {
        return None;
    }
    let highest = position.highest_price.max(price);
    let mut new_stop_loss: Option<f64> = None;

    if position.trailing_stop_pct > 0.0 {
        let risk = position.risk_per_unit();
        if risk > 0.0 {
            // El trailing solo se activa cuando el precio gana BREAKEVEN_AT_R veces el riesgo inicial.
            let activation_price = position.entry_price + risk * position.breakeven_at_r;
            if highest >= activation_price {
                if let Some(rule) = rule {
                    let raw_candidate = (highest * (1.0 - position.trailing_stop_pct / 100.0))
                        .max(position.entry_price);
                    let candidate = rule.round_price(raw_candidate).max(position.entry_price);
                    if candidate.is_finite() && candidate > position.stop_loss {
                        new_stop_loss = Some(candidate);
                    }
                }
            }
        }
    }

    if new_stop_loss.is_none() && highest <= position.highest_price {
        return None;
    }
    Some((highest, new_stop_loss))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::Utc;
    use std::sync::{Arc, Mutex};
    use tokio::sync::RwLock;

    use crate::exchange::OrderBook;
    use crate::store::PositionStore;

    fn sample_position(trailing_stop_pct: f64) -> Position {
        Position {
            id: "pos-test".to_string(),
            symbol: "TEST-USDC".to_string(),
            base_asset: "TEST".to_string(),
            quantity: 1.0,
            entry_price: 100.0,
            initial_stop_loss: 90.0,
            stop_loss: 90.0,
            take_profit: 120.0,
            highest_price: 100.0,
            stop_loss_pct: 10.0,
            take_profit_pct: 20.0,
            trailing_stop_pct,
            breakeven_at_r: 1.0,
            opened_at: Utc::now(),
            score: 70.0,
            entry_order_id: "order-test".to_string(),
            entry_client_order_id: "client-test".to_string(),
            quote_invested: 100.05,
            reasons: Vec::new(),
            entry_fee_quote: 0.05,
            entry_slippage_pct: 0.0,
            entry_spread_pct: 0.1,
            entry_reference_price: 100.0,
            protection_order_id: None,
            protection_price: None,
        }
    }

    fn sample_rule() -> SymbolRules {
        SymbolRules {
            symbol: "TEST-USDC".to_string(),
            base_asset: "TEST".to_string(),
            quote_asset: "USDC".to_string(),
            status: "TRADING".to_string(),
            tick_size: "0.01".to_string(),
            step_size: "1".to_string(),
            min_qty: 1.0,
            max_qty: 1000.0,
            min_notional: 1.0,
            max_notional: None,
        }
    }

    fn exit_fill(quantity: f64, price: f64, fee_quote: f64) -> Fill {
        Fill {
            order_id: "sell-1".to_string(),
            client_order_id: "client-sell-1".to_string(),
            symbol: "TEST-USDC".to_string(),
            side: crate::domain::OrderSide::Sell,
            executed_qty: quantity,
            quote_qty: quantity * price,
            avg_price: price,
            status: "FILLED".to_string(),
            fee_quote,
            fee_paid_quote: fee_quote,
            fee_pct: 0.25,
            reference_price: price,
            best_bid: price,
            best_ask: price,
            spread_pct: 0.0,
            slippage_pct: 0.0,
            book_levels_used: 1,
        }
    }

    #[test]
    fn close_accounting_counts_entry_fee_once_for_quote_and_base_fees() {
        // Compra con comisión en quote: coste real 100,25; salida 100 con comisión 0,25.
        let mut quote_fee_position = sample_position(2.0);
        quote_fee_position.entry_price = 50.0;
        quote_fee_position.quantity = 2.0;
        quote_fee_position.quote_invested = 100.25;
        quote_fee_position.entry_fee_quote = 0.25;
        let quote_case = close_accounting(&quote_fee_position, &exit_fill(2.0, 50.0, 0.25), 0.25);
        assert!((quote_case.gross_pnl_quote - 0.0).abs() < 1e-12);
        assert!((quote_case.fees_quote - 0.5).abs() < 1e-12);
        assert!((quote_case.net_pnl_quote - (-0.5)).abs() < 1e-12);
        assert!((quote_case.quote_invested - 100.25).abs() < 1e-12);
        assert!((quote_case.quote_received - 99.75).abs() < 1e-12);
        assert!(
            (quote_case.net_pnl_quote - (quote_case.quote_received - quote_case.quote_invested))
                .abs()
                < 1e-12
        );

        // Compra con comisión en base: se reciben 1,99 unidades y se gastan 100 quote.
        // El coste invertido es 100 (la comisión en base ya reduce la cantidad recibida),
        // y la comisión de entrada se resta una sola vez del PnL junto con la salida.
        let mut base_fee_position = sample_position(2.0);
        base_fee_position.entry_price = 50.0;
        base_fee_position.quantity = 1.99;
        base_fee_position.quote_invested = 100.0;
        base_fee_position.entry_fee_quote = 0.5;
        let base_case = close_accounting(&base_fee_position, &exit_fill(1.99, 50.0, 0.25), 0.25);
        assert!((base_case.gross_pnl_quote - 0.0).abs() < 1e-12);
        assert!((base_case.fees_quote - 0.75).abs() < 1e-12);
        assert!((base_case.net_pnl_quote - (-0.75)).abs() < 1e-12);
        assert!((base_case.quote_invested - 100.0).abs() < 1e-12);
        assert!((base_case.quote_received - 99.25).abs() < 1e-12);
        assert!(
            (base_case.net_pnl_quote - (base_case.quote_received - base_case.quote_invested)).abs()
                < 1e-12
        );
        assert!((base_case.net_pnl_pct - (-0.75)).abs() < 1e-12);
    }

    #[test]
    fn sell_triggers_use_bid_not_last_price() {
        let position = sample_position(2.0);
        assert!(exit_reason_for(&position, 105.0).is_none());
        assert_eq!(
            exit_reason_for(&position, 120.0),
            Some(ExitReason::TakeProfit)
        );
        assert_eq!(exit_reason_for(&position, 90.0), Some(ExitReason::StopLoss));
        assert!(exit_reason_for(&position, 0.0).is_none());
    }

    #[test]
    fn stop_moved_to_or_above_entry_is_a_trailing_stop() {
        let mut position = sample_position(2.0);
        position.stop_loss = 103.0;
        assert_eq!(
            exit_reason_for(&position, 103.0),
            Some(ExitReason::TrailingStop)
        );
        assert_eq!(
            exit_reason_for(&position, 102.0),
            Some(ExitReason::TrailingStop)
        );

        // Empate en la entrada (protección de punto de equilibrio) también es trailing.
        position.stop_loss = position.entry_price;
        assert_eq!(
            exit_reason_for(&position, 100.0),
            Some(ExitReason::TrailingStop)
        );

        // Sin trailing configurado, un stop bajo la entrada sigue siendo stop loss.
        let plain = sample_position(0.0);
        assert_eq!(exit_reason_for(&plain, 90.0), Some(ExitReason::StopLoss));
    }

    #[test]
    fn updates_highest_even_when_trailing_disabled() {
        let position = sample_position(0.0);
        let rule = sample_rule();
        let (highest, stop) = plan_level_update(&position, 105.0, Some(&rule))
            .expect("el máximo favorable debe subir");
        assert_eq!(highest, 105.0);
        assert!(stop.is_none());
        assert!(plan_level_update(&position, 99.0, Some(&rule)).is_none());
    }

    #[test]
    fn trailing_waits_for_activation_and_then_moves_stop() {
        let position = sample_position(2.0);
        let rule = sample_rule();
        // Activación en 100 + 10 * 1R = 110.
        let (highest, stop) = plan_level_update(&position, 108.0, Some(&rule)).unwrap();
        assert_eq!(highest, 108.0);
        assert!(stop.is_none());

        let (highest, stop) = plan_level_update(&position, 111.0, Some(&rule)).unwrap();
        assert_eq!(highest, 111.0);
        let stop = stop.expect("el trailing debe subir el stop");
        assert!((stop - 108.78).abs() < 1e-9, "stop={stop}");
    }

    struct FakeMarket;

    #[async_trait]
    impl MarketData for FakeMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, crate::exchange::ExchangeError> {
            Ok(ExchangeInfo::default())
        }
        async fn tickers_24h(
            &self,
        ) -> Result<Vec<crate::domain::Ticker24h>, crate::exchange::ExchangeError> {
            Ok(Vec::new())
        }
        async fn klines(
            &self,
            _symbol: &str,
            _interval: &str,
            _limit: usize,
        ) -> Result<Vec<crate::domain::Candle>, crate::exchange::ExchangeError> {
            Ok(Vec::new())
        }
        async fn prices(
            &self,
            symbols: &[String],
        ) -> Result<std::collections::HashMap<String, f64>, crate::exchange::ExchangeError>
        {
            Ok(symbols
                .iter()
                .map(|symbol| (symbol.clone(), 100.0))
                .collect())
        }
        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<OrderBook, crate::exchange::ExchangeError> {
            Ok(OrderBook {
                bids: Vec::new(),
                asks: Vec::new(),
            })
        }
    }

    struct FakeBroker {
        sold: Arc<Mutex<Vec<(String, String)>>>,
    }

    #[async_trait]
    impl Broker for FakeBroker {
        async fn balances(
            &self,
        ) -> Result<std::collections::BTreeMap<String, f64>, crate::exchange::ExchangeError>
        {
            Ok(std::collections::BTreeMap::new())
        }
        async fn free_balance(&self, _asset: &str) -> Result<f64, crate::exchange::ExchangeError> {
            Ok(1.0)
        }
        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<Fill, crate::exchange::ExchangeError> {
            Err(crate::exchange::ExchangeError::State(
                "no usado en la prueba".to_string(),
            ))
        }
        async fn sell_market(
            &self,
            symbol: &str,
            quantity: &str,
            client_order_id: &str,
        ) -> Result<Fill, crate::exchange::ExchangeError> {
            self.sold
                .lock()
                .unwrap()
                .push((symbol.to_string(), quantity.to_string()));
            let quantity = quantity.parse::<f64>().unwrap_or(0.0);
            let mut fill = exit_fill(quantity, 100.0, 0.05);
            fill.order_id = "order-manual".to_string();
            fill.client_order_id = client_order_id.to_string();
            Ok(fill)
        }
    }

    struct PartialBroker {
        fill_quantity: f64,
        sell_error: Option<String>,
        sold: Arc<Mutex<Vec<(String, String)>>>,
    }

    #[async_trait]
    impl Broker for PartialBroker {
        async fn balances(
            &self,
        ) -> Result<std::collections::BTreeMap<String, f64>, crate::exchange::ExchangeError>
        {
            Ok(std::collections::BTreeMap::new())
        }
        async fn free_balance(&self, _asset: &str) -> Result<f64, crate::exchange::ExchangeError> {
            Ok(1.0)
        }
        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<Fill, crate::exchange::ExchangeError> {
            Err(crate::exchange::ExchangeError::State(
                "no usado en la prueba".to_string(),
            ))
        }
        async fn sell_market(
            &self,
            symbol: &str,
            quantity: &str,
            client_order_id: &str,
        ) -> Result<Fill, crate::exchange::ExchangeError> {
            self.sold
                .lock()
                .unwrap()
                .push((symbol.to_string(), quantity.to_string()));
            if let Some(error) = &self.sell_error {
                return Err(crate::exchange::ExchangeError::Http(error.clone()));
            }
            let mut fill = exit_fill(self.fill_quantity, 95.0, 0.095);
            fill.client_order_id = client_order_id.to_string();
            Ok(fill)
        }
    }

    #[tokio::test]
    async fn partial_fill_keeps_remaining_position_and_records_reduction() {
        let root =
            std::env::temp_dir().join(format!("pulso-sell-partial-{}", Uuid::new_v4().simple()));
        let store = Arc::new(
            PositionStore::load(root.join("positions.json"))
                .await
                .expect("store de prueba"),
        );
        store.insert(sample_position(2.0)).await.expect("posición");
        let mut rule = sample_rule();
        rule.step_size = "0.1".to_string();
        rule.min_qty = 0.1;
        let mut rules = HashMap::new();
        rules.insert("TEST-USDC".to_string(), rule);
        let cfg: SharedConfig = Arc::new(RwLock::new(Config::default()));
        let (bus, mut events_rx) = EventBus::new(64);
        let sold = Arc::new(Mutex::new(Vec::new()));
        let agent = SellMonitorAgent::new(
            cfg.clone(),
            Arc::new(FakeMarket),
            Arc::new(PartialBroker {
                fill_quantity: 0.4,
                sell_error: None,
                sold: sold.clone(),
            }),
            store.clone(),
            Arc::new(ExchangeInfo {
                rules: rules.clone(),
            }),
            bus.clone(),
            RiskHandle::in_memory(),
        );
        let position = store.snapshot().await.remove(0);
        let cfg_snapshot = cfg.read().await.clone();
        let report = agent
            .execute_close(&cfg_snapshot, &position, 95.0, ExitReason::Manual)
            .await
            .expect("venta parcial");
        assert!((report.quantity_sold - 0.4).abs() < 1e-12);
        assert!((report.remaining_quantity - 0.6).abs() < 1e-12);
        let remaining = store.snapshot().await;
        assert_eq!(remaining.len(), 1, "la posición debe conservarse");
        assert!((remaining[0].quantity - 0.6).abs() < 1e-12);
        assert!((remaining[0].quote_invested - 100.05 * 0.6).abs() < 1e-9);
        assert!((remaining[0].entry_fee_quote - 0.05 * 0.6).abs() < 1e-9);
        let expected_net = (95.0 - 100.0) * 0.4 - 0.02 - 0.095;
        assert!((report.net_pnl_quote - expected_net).abs() < 1e-9);
        let expected_pct = expected_net / (100.05 * 0.4) * 100.0;
        assert!((report.net_pnl_pct - expected_pct).abs() < 1e-9);
        // El vigilante pide vender toda la posición; el broker solo ejecuta 0,4.
        assert_eq!(
            *sold.lock().unwrap(),
            vec![("TEST-USDC".to_string(), "1".to_string())]
        );
        let mut saw_reduced = false;
        let mut saw_closed = false;
        while let Ok(event) = events_rx.try_recv() {
            match event.event {
                Event::PositionReduced {
                    remaining_quantity, ..
                } => {
                    saw_reduced = true;
                    assert!((remaining_quantity - 0.6).abs() < 1e-12);
                }
                Event::PositionClosed { .. } => saw_closed = true,
                _ => {}
            }
        }
        assert!(saw_reduced, "falta PositionReduced");
        assert!(
            !saw_closed,
            "no debe emitirse PositionClosed con posición restante"
        );
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn sell_error_keeps_position_unchanged_without_reduction_events() {
        let root =
            std::env::temp_dir().join(format!("pulso-sell-error-{}", Uuid::new_v4().simple()));
        let store = Arc::new(
            PositionStore::load(root.join("positions.json"))
                .await
                .expect("store de prueba"),
        );
        store.insert(sample_position(2.0)).await.expect("posición");
        let mut rules = HashMap::new();
        rules.insert("TEST-USDC".to_string(), sample_rule());
        let cfg: SharedConfig = Arc::new(RwLock::new(Config::default()));
        let (bus, mut events_rx) = EventBus::new(64);
        let agent = SellMonitorAgent::new(
            cfg.clone(),
            Arc::new(FakeMarket),
            Arc::new(PartialBroker {
                fill_quantity: 0.0,
                sell_error: Some("timeout de red".to_string()),
                sold: Arc::new(Mutex::new(Vec::new())),
            }),
            store.clone(),
            Arc::new(ExchangeInfo { rules }),
            bus,
            RiskHandle::in_memory(),
        );
        let position = store.snapshot().await.remove(0);
        let cfg_snapshot = cfg.read().await.clone();
        let error = agent
            .execute_close(&cfg_snapshot, &position, 95.0, ExitReason::StopLoss)
            .await
            .expect_err("la venta debe fallar");
        assert!(error.contains("timeout de red"), "error={error}");
        let positions = store.snapshot().await;
        assert_eq!(positions.len(), 1);
        assert!((positions[0].quantity - 1.0).abs() < 1e-12);
        let mut saw_reduced_or_closed = false;
        while let Ok(event) = events_rx.try_recv() {
            if matches!(
                event.event,
                Event::PositionReduced { .. } | Event::PositionClosed { .. }
            ) {
                saw_reduced_or_closed = true;
            }
        }
        assert!(!saw_reduced_or_closed);
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    struct NativeFilledBroker {
        sold: Arc<Mutex<Vec<(String, String)>>>,
    }

    #[async_trait]
    impl Broker for NativeFilledBroker {
        async fn balances(
            &self,
        ) -> Result<std::collections::BTreeMap<String, f64>, crate::exchange::ExchangeError>
        {
            Ok(std::collections::BTreeMap::new())
        }
        async fn free_balance(&self, _asset: &str) -> Result<f64, crate::exchange::ExchangeError> {
            Ok(0.0)
        }
        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<Fill, crate::exchange::ExchangeError> {
            Err(crate::exchange::ExchangeError::State(
                "no usado en la prueba".to_string(),
            ))
        }
        async fn sell_market(
            &self,
            symbol: &str,
            quantity: &str,
            _client_order_id: &str,
        ) -> Result<Fill, crate::exchange::ExchangeError> {
            self.sold
                .lock()
                .unwrap()
                .push((symbol.to_string(), quantity.to_string()));
            Err(crate::exchange::ExchangeError::State(
                "no se debe vender si el stopLoss nativo ya se ejecutó".to_string(),
            ))
        }
        async fn protection_status(
            &self,
            _symbol: &str,
            _order_id: &str,
            _reference_price: f64,
        ) -> Result<crate::exchange::ProtectionStatus, crate::exchange::ExchangeError> {
            Ok(crate::exchange::ProtectionStatus::Filled(exit_fill(
                1.0, 90.0, 0.09,
            )))
        }
    }

    #[tokio::test]
    async fn native_stop_fill_is_accounted_without_selling_again() {
        let root =
            std::env::temp_dir().join(format!("pulso-sell-native-{}", Uuid::new_v4().simple()));
        let store = Arc::new(
            PositionStore::load(root.join("positions.json"))
                .await
                .expect("store de prueba"),
        );
        let mut position = sample_position(2.0);
        position.protection_order_id = Some("stop-native-1".to_string());
        position.protection_price = Some(90.0);
        store.insert(position.clone()).await.expect("posición");
        let mut rules = HashMap::new();
        rules.insert("TEST-USDC".to_string(), sample_rule());
        let config = Config {
            trading_mode: TradingMode::Live,
            ..Config::default()
        };
        let cfg: SharedConfig = Arc::new(RwLock::new(config));
        let (bus, mut events_rx) = EventBus::new(64);
        let sold = Arc::new(Mutex::new(Vec::new()));
        let agent = SellMonitorAgent::new(
            cfg.clone(),
            Arc::new(FakeMarket),
            Arc::new(NativeFilledBroker { sold: sold.clone() }),
            store.clone(),
            Arc::new(ExchangeInfo { rules }),
            bus,
            RiskHandle::in_memory(),
        );
        let cfg_snapshot = cfg.read().await.clone();
        let report = agent
            .execute_close(&cfg_snapshot, &position, 90.0, ExitReason::StopLoss)
            .await
            .expect("cierre contabilizando el stopLoss nativo");
        assert!((report.quantity_sold - 1.0).abs() < 1e-12);
        assert!(report.remaining_quantity <= 1e-12);
        assert!((report.exit_price - 90.0).abs() < 1e-12);
        assert!((report.net_pnl_quote - (-10.14)).abs() < 1e-9);
        assert!(store.snapshot().await.is_empty());
        assert!(
            sold.lock().unwrap().is_empty(),
            "no debe lanzar otra venta a mercado"
        );
        let mut saw_native = false;
        let mut saw_closed = false;
        while let Ok(event) = events_rx.try_recv() {
            match event.event {
                Event::ProtectionOrder { status, .. } if status == "ejecutada" => {
                    saw_native = true;
                }
                Event::PositionClosed {
                    exit_reason: ExitReason::StopLoss,
                    ..
                } => saw_closed = true,
                _ => {}
            }
        }
        assert!(saw_native, "falta el evento de protección ejecutada");
        assert!(saw_closed, "falta PositionClosed");
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn manual_close_sells_position_once_with_manual_reason() {
        let root =
            std::env::temp_dir().join(format!("pulso-sell-test-{}", Uuid::new_v4().simple()));
        let store = Arc::new(
            PositionStore::load(root.join("positions.json"))
                .await
                .expect("store de prueba"),
        );
        store.insert(sample_position(2.0)).await.expect("posición");
        let mut rules = HashMap::new();
        rules.insert("TEST-USDC".to_string(), sample_rule());
        let cfg: SharedConfig = Arc::new(RwLock::new(Config::default()));
        let (bus, mut events_rx) = EventBus::new(64);
        let sold = Arc::new(Mutex::new(Vec::new()));
        let agent = SellMonitorAgent::new(
            cfg,
            Arc::new(FakeMarket),
            Arc::new(FakeBroker { sold: sold.clone() }),
            store.clone(),
            Arc::new(ExchangeInfo { rules }),
            bus,
            RiskHandle::in_memory(),
        );
        let (handle, manual_rx) = ManualCloseHandle::new();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { agent.run(shutdown_rx, manual_rx).await });

        let result = handle.close("TEST-USDC").await;
        let ManualCloseResult::Closed(report) = result else {
            panic!("cierre manual falló: {result:?}");
        };
        assert_eq!(report.symbol, "TEST-USDC");
        assert!((report.quantity_sold - 1.0).abs() < 1e-12);
        assert!((report.exit_price - 100.0).abs() < 1e-12);
        assert!((report.net_pnl_quote - (-0.1)).abs() < 1e-12);
        let expected_pct = -0.1 / 100.05 * 100.0;
        assert!((report.net_pnl_pct - expected_pct).abs() < 1e-9);
        assert_eq!(
            *sold.lock().unwrap(),
            vec![("TEST-USDC".to_string(), "1".to_string())]
        );
        assert_eq!(store.len().await, 0);

        let mut saw_trigger = false;
        let mut saw_closed = false;
        while let Ok(event) = events_rx.try_recv() {
            match event.event {
                Event::SellTriggered {
                    reason: ExitReason::Manual,
                    ..
                } => {
                    saw_trigger = true;
                }
                Event::PositionClosed {
                    exit_reason: ExitReason::Manual,
                    ..
                } => {
                    saw_closed = true;
                }
                _ => {}
            }
        }
        assert!(saw_trigger, "falta SellTriggered con motivo manual");
        assert!(saw_closed, "falta PositionClosed con motivo manual");

        let missing = handle.close("TEST-USDC").await;
        assert!(matches!(missing, ManualCloseResult::NotFound));
        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        let _ = tokio::fs::remove_dir_all(&root).await;
    }
}
