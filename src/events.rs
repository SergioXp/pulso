use std::fmt;
use std::sync::{Arc, Weak};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::domain::{ExitReason, Fill, Position, TradingMode, Trend};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    System,
    Scanner,
    Analyzer,
    Filter,
    Buyer,
    SellMonitor,
    Reconcile,
    Risk,
    Logger,
}

impl Agent {
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::System => "system",
            Agent::Scanner => "scanner",
            Agent::Analyzer => "analyzer",
            Agent::Filter => "filter",
            Agent::Buyer => "buyer",
            Agent::SellMonitor => "sell_monitor",
            Agent::Reconcile => "reconcile",
            Agent::Risk => "risk",
            Agent::Logger => "logger",
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventLevel {
    Info,
    Warn,
    Error,
}

impl EventLevel {
    pub fn label(self) -> &'static str {
        match self {
            EventLevel::Info => "INFO",
            EventLevel::Warn => "WARN",
            EventLevel::Error => "ERROR",
        }
    }
}

/// Evento de negocio. Todos los agentes lo publican en el bus y el logger los guarda.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    BotStarted {
        mode: TradingMode,
        exchange: String,
        quote_asset: String,
        base_url: String,
        fee_pct: f64,
        starting_balance: f64,
        open_positions: usize,
        max_open_positions: usize,
        risk_per_trade_pct: f64,
        min_score: f64,
        scan_interval_secs: u64,
        sell_check_interval_secs: u64,
        tracked_symbols: usize,
        dashboard_url: String,
    },
    BotStopped {
        reason: String,
        open_positions: usize,
    },
    BotPaused {
        open_positions: usize,
    },
    BotResumed {
        open_positions: usize,
    },
    ConfigUpdated {
        detail: String,
    },
    ScanCompleted {
        tickers_received: usize,
        eligible: usize,
        candidates: usize,
        symbols: Vec<String>,
    },
    CandidateSelected {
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
    },
    ScanFailed {
        error: String,
    },
    AnalysisCompleted {
        symbol: String,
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
    },
    AnalysisRejected {
        symbol: String,
        reason: String,
    },
    FilterRejected {
        symbol: String,
        score: f64,
        reasons: Vec<String>,
    },
    FilterAccepted {
        symbol: String,
        score: f64,
        entry_price: f64,
        stop_loss: f64,
        take_profit: f64,
        quantity: f64,
        notional_quote: f64,
        risk_quote: f64,
        stop_loss_pct: f64,
        take_profit_pct: f64,
    },
    FilterCompleted {
        analyzed: usize,
        accepted: usize,
        open_positions: usize,
        symbols: Vec<String>,
    },
    BuyOrderSubmitted {
        symbol: String,
        quantity: f64,
        estimated_price: f64,
        estimated_notional: f64,
        client_order_id: String,
    },
    OrderFilled {
        fill: Fill,
    },
    PositionOpened {
        position: Position,
    },
    BuyRejected {
        symbol: String,
        reason: String,
    },
    PositionUpdated {
        symbol: String,
        old_stop_loss: f64,
        new_stop_loss: f64,
        highest_price: f64,
        reason: String,
    },
    PositionReduced {
        symbol: String,
        quantity_sold: f64,
        remaining_quantity: f64,
        exit_price: f64,
        net_pnl_quote: f64,
        net_pnl_pct: f64,
        exit_order_id: String,
    },
    PositionMarked {
        symbol: String,
        price: f64,
        unrealized_pnl_gross_quote: f64,
        unrealized_pnl_net_quote: f64,
        unrealized_pnl_net_pct: f64,
        distance_to_stop_pct: f64,
        distance_to_take_profit_pct: f64,
    },
    SellTriggered {
        symbol: String,
        reason: ExitReason,
        trigger_price: f64,
        quantity: f64,
    },
    PositionClosed {
        symbol: String,
        base_asset: String,
        score: f64,
        exit_reason: ExitReason,
        quantity_sold: f64,
        original_quantity: f64,
        entry_price: f64,
        exit_price: f64,
        entry_slippage_pct: f64,
        exit_slippage_pct: f64,
        exit_spread_pct: f64,
        gross_pnl_quote: f64,
        gross_pnl_pct: f64,
        entry_fee_quote: f64,
        exit_fee_quote: f64,
        fees_quote: f64,
        net_pnl_quote: f64,
        net_pnl_pct: f64,
        quote_invested: f64,
        quote_received: f64,
        opened_at: DateTime<Utc>,
        closed_at: DateTime<Utc>,
        entry_order_id: String,
        exit_order_id: String,
    },
    SellFailed {
        symbol: String,
        reason: String,
        attempts: u32,
    },
    Heartbeat {
        open_positions: usize,
        symbols: Vec<String>,
        /// Saldo libre por cotización relevante (por ejemplo EUR y USDC).
        quote_balances: Vec<(String, f64)>,
    },
    ReconciliationChecked {
        blocked: bool,
        issues: Vec<String>,
        local_positions: usize,
        exchange_assets: usize,
        open_orders: usize,
    },
    RiskAutoPaused {
        kind: String,
        reason: String,
        drawdown_pct: f64,
        daily_loss_pct: f64,
    },
    ProtectionOrder {
        symbol: String,
        order_id: String,
        stop_price: f64,
        quantity: f64,
        status: String,
    },
    AgentError {
        context: String,
        error: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct TradingEvent {
    pub ts: DateTime<Utc>,
    pub agent: Agent,
    pub level: EventLevel,
    #[serde(flatten)]
    pub event: Event,
}

impl TradingEvent {
    /// Resumen legible en una línea para la consola y el dashboard.
    pub fn summary(&self) -> String {
        match &self.event {
            Event::BotStarted {
                mode,
                exchange,
                quote_asset,
                base_url,
                fee_pct,
                starting_balance,
                open_positions,
                max_open_positions,
                risk_per_trade_pct,
                min_score,
                scan_interval_secs,
                sell_check_interval_secs,
                tracked_symbols,
                dashboard_url,
            } => format!(
                "Bot iniciado | exchange={exchange} | modo={mode} | quote={quote_asset} | símbolos={tracked_symbols} | posiciones={open_positions}/{max_open_positions} | riesgo={risk_per_trade_pct:.2}% | score mínimo={min_score:.1} | escaneo={scan_interval_secs}s | ventas={sell_check_interval_secs}s | comisión={fee_pct:.2}%/lado | saldo inicial={starting_balance:.2} {quote_asset} | api={base_url} | dashboard={dashboard_url}"
            ),
            Event::BotStopped { reason, open_positions } => {
                format!("Bot detenido ({reason}) | posiciones abiertas={open_positions}")
            }
            Event::BotPaused { open_positions } => format!(
                "Bot en pausa | escaneos y compras nuevas detenidos | el vigilante sigue activo | posiciones abiertas={open_positions}"
            ),
            Event::BotResumed { open_positions } => format!(
                "Bot reanudado | se reanudan escaneos y compras nuevas | posiciones abiertas={open_positions}"
            ),
            Event::ConfigUpdated { detail } => {
                format!("Configuración actualizada ({detail}) | se aplica a nuevos escaneos, compras y ventas")
            }
            Event::ScanCompleted {
                tickers_received,
                eligible,
                candidates,
                symbols,
            } => format!(
                "Escaneo completado | tickers={tickers_received} | elegibles={eligible} | candidatos={candidates} [{}]",
                symbols.join(", ")
            ),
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
            } => format!(
                "Candidato {symbol} ({base_asset}) | precio={} | 24h={change_24h_pct:+.2}% | volumen24h={quote_volume_24h:.0} | volumen base={base_volume_24h:.4} | máx/mín 24h={}/{} | bid/ask={}/{} | spread={spread_pct:.3}% | ranking={rank_score:.3}",
                fmt_price(*price),
                fmt_price(*high_24h),
                fmt_price(*low_24h),
                fmt_price(*bid),
                fmt_price(*ask)
            ),
            Event::ScanFailed { error } => format!("Fallo en el escaneo: {error}"),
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
            } => format!(
                "Análisis {symbol} | score={score:.1}/100 | tendencia={} | precio={} | RSI={rsi:.1} | EMA9/21/50={}/{}/{} | ATR={} ({atr_pct:.2}%) | volumen=x{volume_ratio:.2} | momentum={momentum_pct:+.2}% | 24h={change_24h_pct:+.2}% | spread={spread_pct:.3}% | velas={candles_used} | {}",
                trend.as_str(),
                fmt_price(*price),
                fmt_price(*ema_fast),
                fmt_price(*ema_slow),
                fmt_price(*ema_trend),
                fmt_price(*atr),
                reasons.join("; ")
            ),
            Event::AnalysisRejected { symbol, reason } => {
                format!("Análisis {symbol} descartado: {reason}")
            }
            Event::FilterRejected { symbol, score, reasons } => {
                format!("Filtro rechazó {symbol} (score={score:.1}): {}", reasons.join("; "))
            }
            Event::FilterAccepted {
                symbol,
                score,
                entry_price,
                stop_loss,
                take_profit,
                quantity,
                notional_quote,
                risk_quote,
                stop_loss_pct,
                take_profit_pct,
            } => format!(
                "Filtro aceptó {symbol} | score={score:.1} | entrada~{} | SL={} (-{stop_loss_pct:.2}%) | TP={} (+{take_profit_pct:.2}%) | cantidad={quantity} | nocional={notional_quote:.2} | riesgo={risk_quote:.2}",
                fmt_price(*entry_price),
                fmt_price(*stop_loss),
                fmt_price(*take_profit)
            ),
            Event::FilterCompleted {
                analyzed,
                accepted,
                open_positions,
                symbols,
            } => format!(
                "Filtro completado | analizadas={analyzed} | aceptadas={accepted} | posiciones abiertas={open_positions} | propuestas=[{}]",
                symbols.join(", ")
            ),
            Event::BuyOrderSubmitted {
                symbol,
                quantity,
                estimated_price,
                estimated_notional,
                client_order_id,
            } => format!(
                "Orden de COMPRA enviada {symbol} | cantidad={quantity} | precio estimado={} | nocional~{estimated_notional:.2} | id={client_order_id}",
                fmt_price(*estimated_price)
            ),
            Event::OrderFilled { fill } => format!(
                "ORDEN EJECUTADA {} {} | cantidad={} | precio medio={} | nocional={:.4} | comisión={:.4} ({:.3}%) | bid/ask={}/{} | spread={:.3}% | deslizamiento={:+.3}% | niveles={} | estado={} | id={}",
                fill.side_label(),
                fill.symbol,
                fmt_qty(fill.executed_qty),
                fmt_price(fill.avg_price),
                fill.quote_qty,
                fill.fee_quote,
                fill.fee_pct,
                fmt_price(fill.best_bid),
                fmt_price(fill.best_ask),
                fill.spread_pct,
                fill.slippage_pct,
                fill.book_levels_used,
                fill.status,
                fill.order_id
            ),
            Event::PositionOpened { position } => format!(
                "POSICIÓN ABIERTA {} | cantidad={} | entrada={} | SL={} (-{:.2}%) | TP={} (+{:.2}%) | score={:.1} | coste total={:.4} (comisión={:.4}, deslizamiento={:+.3}%) | id={}",
                position.symbol,
                fmt_qty(position.quantity),
                fmt_price(position.entry_price),
                fmt_price(position.stop_loss),
                position.stop_loss_pct,
                fmt_price(position.take_profit),
                position.take_profit_pct,
                position.score,
                position.quote_invested,
                position.entry_fee_quote,
                position.entry_slippage_pct,
                position.entry_order_id
            ),
            Event::BuyRejected { symbol, reason } => format!("Compra de {symbol} rechazada: {reason}"),
            Event::PositionUpdated {
                symbol,
                old_stop_loss,
                new_stop_loss,
                highest_price,
                reason,
            } => format!(
                "Posición {symbol} actualizada ({reason}) | máximo={} | SL {} -> {}",
                fmt_price(*highest_price),
                fmt_price(*old_stop_loss),
                fmt_price(*new_stop_loss)
            ),
            Event::PositionReduced {
                symbol,
                quantity_sold,
                remaining_quantity,
                exit_price,
                net_pnl_quote,
                net_pnl_pct,
                exit_order_id,
            } => format!(
                "POSICIÓN REDUCIDA {symbol} | vendido={} | queda={} | salida={} | PnL neto parcial={net_pnl_quote:+.4} ({net_pnl_pct:+.2}%) | orden={exit_order_id}",
                fmt_qty(*quantity_sold),
                fmt_qty(*remaining_quantity),
                fmt_price(*exit_price)
            ),
            Event::PositionMarked {
                symbol,
                price,
                unrealized_pnl_gross_quote,
                unrealized_pnl_net_quote,
                unrealized_pnl_net_pct,
                distance_to_stop_pct,
                distance_to_take_profit_pct,
            } => format!(
                "Marca {symbol} | precio={} | PnL bruto={unrealized_pnl_gross_quote:+.4} | PnL neto est. si se cierra={unrealized_pnl_net_quote:+.4} ({unrealized_pnl_net_pct:+.2}%) | a stop={distance_to_stop_pct:+.2}% | a TP={distance_to_take_profit_pct:+.2}%",
                fmt_price(*price)
            ),
            Event::SellTriggered {
                symbol,
                reason,
                trigger_price,
                quantity,
            } => format!(
                "VENTA disparada {symbol} por {} | precio~{} | cantidad={}",
                reason.as_str(),
                fmt_price(*trigger_price),
                fmt_qty(*quantity)
            ),
            Event::PositionClosed {
                symbol,
                exit_reason,
                quantity_sold,
                original_quantity,
                entry_price,
                exit_price,
                gross_pnl_quote,
                gross_pnl_pct,
                fees_quote,
                net_pnl_quote,
                net_pnl_pct,
                exit_slippage_pct,
                exit_order_id,
                entry_order_id,
                ..
            } => {
                let extra = if (quantity_sold - original_quantity).abs() > 1e-12 {
                    format!(" | cantidad original={original_quantity}")
                } else {
                    String::new()
                };
                format!(
                    "POSICIÓN CERRADA {symbol} por {} | cantidad={quantity_sold}{extra} | entrada={} | salida={} | PnL bruto={gross_pnl_quote:+.4} ({gross_pnl_pct:+.2}%) | comisiones={fees_quote:.4} | PnL NETO={net_pnl_quote:+.4} ({net_pnl_pct:+.2}%) | deslizamiento salida={exit_slippage_pct:+.3}% | órdenes={entry_order_id}/{exit_order_id}",
                    exit_reason.as_str(),
                    fmt_price(*entry_price),
                    fmt_price(*exit_price)
                )
            }
            Event::SellFailed { symbol, reason, attempts } => {
                format!("Venta de {symbol} falló (intento {attempts}): {reason}")
            }
            Event::Heartbeat {
                open_positions,
                symbols,
                quote_balances,
            } => {
                let balance = if quote_balances.is_empty() {
                    "no disponible".to_string()
                } else {
                    quote_balances
                        .iter()
                        .map(|(asset, amount)| format!("{amount:.4} {asset}"))
                        .collect::<Vec<_>>()
                        .join(" + ")
                };
                format!(
                    "Latido | posiciones abiertas={open_positions} [{}] | saldo={balance}",
                    symbols.join(", ")
                )
            }
            Event::ReconciliationChecked {
                blocked,
                issues,
                local_positions,
                exchange_assets,
                open_orders,
            } => {
                if *blocked {
                    format!(
                        "Reconciliación live: COMPRAS BLOQUEADAS | posiciones locales={local_positions} | activos en Bitvavo={exchange_assets} | órdenes abiertas={open_orders} | {}",
                        issues.join("; ")
                    )
                } else {
                    format!(
                        "Reconciliación live correcta | posiciones locales={local_positions} | activos en Bitvavo={exchange_assets} | órdenes abiertas={open_orders}"
                    )
                }
            }
            Event::RiskAutoPaused {
                reason,
                drawdown_pct,
                daily_loss_pct,
                ..
            } => format!(
                "Riesgo: PAUSA AUTOMÁTICA | {reason} | drawdown={drawdown_pct:.2}% | pérdida diaria={daily_loss_pct:.2}%"
            ),
            Event::ProtectionOrder {
                symbol,
                order_id,
                stop_price,
                quantity,
                status,
            } => format!(
                "Protección nativa {symbol}: {status} | stop={} | cantidad={} | orden={order_id}",
                fmt_price(*stop_price),
                fmt_qty(*quantity)
            ),
            Event::AgentError { context, error } => format!("Error en {context}: {error}"),
        }
    }
}

trait FillLabel {
    fn side_label(&self) -> &'static str;
}

impl FillLabel for Fill {
    fn side_label(&self) -> &'static str {
        match self.side {
            crate::domain::OrderSide::Buy => "COMPRA",
            crate::domain::OrderSide::Sell => "VENTA",
        }
    }
}

#[derive(Clone)]
pub struct EventBus {
    tx: Arc<broadcast::Sender<TradingEvent>>,
}

impl EventBus {
    pub fn new(capacity: usize) -> (Self, broadcast::Receiver<TradingEvent>) {
        let (tx, rx) = broadcast::channel(capacity);
        (Self { tx: Arc::new(tx) }, rx)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TradingEvent> {
        self.tx.subscribe()
    }

    pub fn weak(&self) -> WeakEventBus {
        WeakEventBus {
            tx: Arc::downgrade(&self.tx),
        }
    }

    pub fn emit(&self, agent: Agent, level: EventLevel, event: Event) {
        let _ = self.tx.send(TradingEvent {
            ts: Utc::now(),
            agent,
            level,
            event,
        });
    }
}

/// Referencia débil al bus para el logger: le permite avisar de sus errores sin impedir
/// que el canal se cierre cuando el resto de tareas termina.
pub struct WeakEventBus {
    tx: Weak<broadcast::Sender<TradingEvent>>,
}

impl WeakEventBus {
    pub fn emit(&self, agent: Agent, level: EventLevel, event: Event) {
        if let Some(tx) = self.tx.upgrade() {
            let _ = tx.send(TradingEvent {
                ts: Utc::now(),
                agent,
                level,
                event,
            });
        }
    }
}

pub fn fmt_price(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_string();
    }
    let abs = value.abs();
    let decimals = if abs >= 1000.0 {
        2
    } else if abs >= 1.0 {
        4
    } else if abs >= 0.01 {
        6
    } else {
        10
    };
    let mut out = format!("{value:.decimals$}");
    if out.contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    out
}

fn fmt_qty(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_string();
    }
    let mut out = format!("{value:.10}");
    while out.contains('.') && out.ends_with('0') {
        out.pop();
    }
    if out.ends_with('.') {
        out.pop();
    }
    out
}
