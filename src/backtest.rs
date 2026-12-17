//! Backtest histórico de la estrategia con comisiones, spread, deslizamiento e impacto.
//!
//! Usa la misma lógica de indicadores, score, filtros y cálculo de stop/objetivo/trailing
//! que el bot. Hay dos modos:
//! - Por símbolo: una posición por símbolo a la vez.
//! - Cartera: varios símbolos comparten caja y límites (`max_open_positions`,
//!   `max_new_positions_per_scan`), con una cartera valorada a mercado.
//!
//! Además se puede separar una parte final (holdout) para validación fuera de muestra.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::config::RuntimeConfig;
use crate::domain::{Candle, ExitReason};
use crate::indicators::{atr, ema, mean, rsi, score_technical, CandleOhlc, ScoreInput};

const EMA_FAST: usize = 9;
const EMA_SLOW: usize = 21;
const EMA_TREND: usize = 50;
const RSI_PERIOD: usize = 14;
const ATR_PERIOD: usize = 14;
const MOMENTUM_LOOKBACK: usize = 10;
const VOLUME_RECENT: usize = 5;
const VOLUME_BASE: usize = 20;
const MIN_CANDLES: usize = 60;
#[cfg(test)]
const DEFAULT_SPREAD_PCT: f64 = 0.10;

#[derive(Debug, Clone, Serialize)]
pub struct BacktestReport {
    pub symbol: String,
    pub interval: String,
    pub candles: usize,
    pub from: String,
    pub to: String,
    pub starting_balance: f64,
    pub fee_pct: f64,
    pub slippage_pct: f64,
    pub spread_pct: f64,
    pub final_equity: f64,
    pub strategy_return_pct: f64,
    pub hold_final_equity: f64,
    pub hold_return_pct: f64,
    pub outperformance_pct: f64,
    pub trades: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate_pct: f64,
    pub profit_factor: Option<f64>,
    pub max_drawdown_pct: f64,
    pub fees_paid: f64,
    pub open_position_at_end: bool,
    /// Resultado sobre la parte final reservada (fuera de muestra), si está activada.
    pub holdout: Option<Box<BacktestReport>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortfolioEquityPoint {
    pub ts: u64,
    pub equity: f64,
    pub exposure_pct: f64,
    pub open_positions: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortfolioReport {
    pub symbols: Vec<String>,
    pub interval: String,
    pub candles: usize,
    pub from: String,
    pub to: String,
    pub starting_balance: f64,
    pub fee_pct: f64,
    pub slippage_pct: f64,
    pub spread_pct: f64,
    pub final_equity: f64,
    pub strategy_return_pct: f64,
    pub trades: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate_pct: f64,
    pub profit_factor: Option<f64>,
    pub max_drawdown_pct: f64,
    pub fees_paid: f64,
    pub open_positions_at_end: usize,
    pub max_concurrent_positions: usize,
    pub avg_exposure_pct: f64,
    pub equity_curve: Vec<PortfolioEquityPoint>,
    pub holdout: Option<Box<PortfolioReport>>,
}

struct OpenPosition {
    quantity: f64,
    entry_price: f64,
    initial_stop: f64,
    stop_loss: f64,
    take_profit: f64,
    highest_price: f64,
    entry_cost: f64,
}

struct ClosedTrade {
    net_pnl: f64,
}

struct PendingEntry {
    stop_pct: f64,
}

fn effective_slippage_pct(
    base_slippage_pct: f64,
    spread_pct: f64,
    order_notional: f64,
    reference_price: f64,
    candle_base_volume: f64,
) -> f64 {
    let base = base_slippage_pct.max(0.0) + spread_pct.max(0.0) / 2.0;
    let quote_volume = (candle_base_volume.max(0.0) * reference_price.max(0.0)).max(0.0);
    let impact_pct = if quote_volume > 0.0 && order_notional.is_finite() && order_notional > 0.0 {
        // Impacto lineal acotado: 1 % de participación en el volumen de la vela añade 0,05 %.
        let participation_pct = order_notional / quote_volume * 100.0;
        (participation_pct * 0.05).clamp(0.0, 1.0)
    } else {
        0.0
    };
    base + impact_pct
}

fn exit_price_with_costs(
    trigger: f64,
    quantity: f64,
    slippage_pct: f64,
    spread_pct: f64,
    volume: f64,
) -> f64 {
    let slip = effective_slippage_pct(
        slippage_pct,
        spread_pct,
        quantity * trigger,
        trigger,
        volume,
    );
    trigger * (1.0 - slip / 100.0)
}

/// Ejecuta el backtest por símbolo con los valores por defecto de spread y holdout.
#[cfg(test)]
pub fn run_backtest(
    symbol: &str,
    interval: &str,
    candles: &[Candle],
    cfg: &RuntimeConfig,
    fee_pct: f64,
    slippage_pct: f64,
    starting_balance: f64,
) -> BacktestReport {
    run_backtest_with_options(
        symbol,
        interval,
        candles,
        cfg,
        fee_pct,
        slippage_pct,
        DEFAULT_SPREAD_PCT,
        0.0,
        starting_balance,
    )
}

/// Backtest por símbolo configurable: spread explícito y porcentaje final de holdout
/// (0 lo desactiva). El holdout usa el histórico previo para calcular indicadores y
/// solo permite entradas a partir del punto de corte.
#[allow(clippy::too_many_arguments)]
pub fn run_backtest_with_options(
    symbol: &str,
    interval: &str,
    candles: &[Candle],
    cfg: &RuntimeConfig,
    fee_pct: f64,
    slippage_pct: f64,
    spread_pct: f64,
    holdout_pct: f64,
    starting_balance: f64,
) -> BacktestReport {
    let spread_pct = spread_pct.max(0.0);
    let base_report = run_backtest_core(
        symbol,
        interval,
        candles,
        cfg,
        fee_pct,
        slippage_pct,
        spread_pct,
        starting_balance,
        MIN_CANDLES - 1,
    );
    let mut report = base_report;
    let holdout_pct = holdout_pct.clamp(0.0, 90.0);
    if holdout_pct > 0.0 && candles.len() >= MIN_CANDLES * 2 {
        let split = ((candles.len() as f64) * (1.0 - holdout_pct / 100.0)) as usize;
        let split = split.clamp(MIN_CANDLES, candles.len().saturating_sub(2));
        if split < candles.len().saturating_sub(1) {
            let mut holdout = run_backtest_core(
                symbol,
                interval,
                candles,
                cfg,
                fee_pct,
                slippage_pct,
                spread_pct,
                starting_balance,
                split,
            );
            holdout.holdout = None;
            report.holdout = Some(Box::new(holdout));
        }
    }
    report
}

#[allow(clippy::too_many_arguments)]
fn run_backtest_core(
    symbol: &str,
    interval: &str,
    candles: &[Candle],
    cfg: &RuntimeConfig,
    fee_pct: f64,
    slippage_pct: f64,
    spread_pct: f64,
    starting_balance: f64,
    trade_start_index: usize,
) -> BacktestReport {
    let from = candles
        .first()
        .map(|c| format_time(c.close_time))
        .unwrap_or_else(|| "—".to_string());
    let to = candles
        .last()
        .map(|c| format_time(c.close_time))
        .unwrap_or_else(|| "—".to_string());
    let starting_balance = starting_balance.max(0.0);
    let fee_pct = fee_pct.max(0.0);
    let slippage_pct = slippage_pct.max(0.0);
    // En el holdout la comparación «mantener» debe cubrir el mismo tramo reservado,
    // no todo el histórico.
    let hold_candles = if trade_start_index > MIN_CANDLES - 1 {
        &candles[trade_start_index.min(candles.len())..]
    } else {
        candles
    };
    let (hold_final_equity, hold_return_pct) = buy_and_hold(
        hold_candles,
        fee_pct,
        slippage_pct + spread_pct / 2.0,
        starting_balance,
    );

    let mut report = BacktestReport {
        symbol: symbol.to_string(),
        interval: interval.to_string(),
        candles: candles.len(),
        from,
        to,
        starting_balance,
        fee_pct,
        slippage_pct,
        spread_pct,
        final_equity: starting_balance,
        strategy_return_pct: 0.0,
        hold_final_equity,
        hold_return_pct,
        outperformance_pct: 0.0,
        trades: 0,
        wins: 0,
        losses: 0,
        win_rate_pct: 0.0,
        profit_factor: None,
        max_drawdown_pct: 0.0,
        fees_paid: 0.0,
        open_position_at_end: false,
        holdout: None,
    };
    if candles.len() < MIN_CANDLES + 2 || starting_balance <= 0.0 {
        report.outperformance_pct = report.strategy_return_pct - report.hold_return_pct;
        return report;
    }

    let mut cash = starting_balance;
    let mut position: Option<OpenPosition> = None;
    let mut pending_entry: Option<PendingEntry> = None;
    let mut closed: Vec<ClosedTrade> = Vec::new();
    let mut last_stop_close_time: Option<u64> = None;
    let mut peak_equity = starting_balance;
    let mut max_drawdown = 0.0_f64;
    let cooldown_ms = (cfg.cooldown_after_stop_minutes as u64).saturating_mul(60_000);
    let start_index = trade_start_index.max(MIN_CANDLES - 1);

    for i in start_index..candles.len() {
        let candle = &candles[i];

        // 1. Entrada pendiente al open de esta vela (la señal se calculó con la vela anterior).
        if position.is_none() {
            if let Some(pending) = pending_entry.take() {
                let intended_notional = cash * cfg.max_position_pct / 100.0;
                let entry_slip = effective_slippage_pct(
                    slippage_pct,
                    spread_pct,
                    intended_notional,
                    candle.open,
                    candle.volume,
                );
                let entry_price = candle.open * (1.0 + entry_slip / 100.0);
                let stop_pct = pending.stop_pct;
                let stop_loss = entry_price * (1.0 - stop_pct / 100.0);
                let take_profit = entry_price * (1.0 + stop_pct * cfg.risk_reward_ratio / 100.0);
                let risk_budget = cash * cfg.risk_per_trade_pct / 100.0;
                let risk_per_unit = (entry_price - stop_loss).max(0.0);
                let qty_by_risk = if risk_per_unit > 0.0 {
                    risk_budget / risk_per_unit
                } else {
                    0.0
                };
                let qty_by_cap = cash * cfg.max_position_pct / 100.0 / entry_price;
                let quantity = qty_by_risk.min(qty_by_cap).max(0.0);
                let notional = quantity * entry_price;
                if quantity > 0.0
                    && notional >= cfg.min_order_quote
                    && notional * (1.0 + fee_pct / 100.0) <= cash
                {
                    let entry_fee = notional * fee_pct / 100.0;
                    cash -= notional + entry_fee;
                    report.fees_paid += entry_fee;
                    position = Some(OpenPosition {
                        quantity,
                        entry_price,
                        initial_stop: stop_loss,
                        stop_loss,
                        take_profit,
                        highest_price: entry_price,
                        entry_cost: notional + entry_fee,
                    });
                }
            }
        }

        // 2. Salidas dentro de la vela: stop antes que objetivo (supuesto conservador).
        let exit = if let Some(pos) = position.as_ref() {
            if candle.low <= pos.stop_loss {
                let trigger = if candle.open <= pos.stop_loss {
                    candle.open
                } else {
                    pos.stop_loss
                };
                Some((
                    exit_price_with_costs(
                        trigger,
                        pos.quantity,
                        slippage_pct,
                        spread_pct,
                        candle.volume,
                    ),
                    ExitReason::StopLoss,
                ))
            } else if candle.high >= pos.take_profit {
                let trigger = if candle.open >= pos.take_profit {
                    candle.open
                } else {
                    pos.take_profit
                };
                Some((
                    exit_price_with_costs(
                        trigger,
                        pos.quantity,
                        slippage_pct,
                        spread_pct,
                        candle.volume,
                    ),
                    ExitReason::TakeProfit,
                ))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((exit_price, reason)) = exit {
            let pos = position.take().expect("posición abierta");
            let proceeds = pos.quantity * exit_price;
            let exit_fee = proceeds * fee_pct / 100.0;
            cash += proceeds - exit_fee;
            report.fees_paid += exit_fee;
            if reason == ExitReason::StopLoss {
                last_stop_close_time = Some(candle.close_time);
            }
            closed.push(ClosedTrade {
                net_pnl: proceeds - exit_fee - pos.entry_cost,
            });
        }

        // 3. Trailing y máximo favorable (para la siguiente vela).
        if let Some(pos) = position.as_mut() {
            if candle.high > pos.highest_price {
                pos.highest_price = candle.high;
            }
            let risk_per_unit = (pos.entry_price - pos.initial_stop).max(0.0);
            if cfg.trailing_stop_pct > 0.0
                && risk_per_unit > 0.0
                && pos.highest_price >= pos.entry_price + risk_per_unit * cfg.breakeven_at_r
            {
                let candidate = pos.highest_price * (1.0 - cfg.trailing_stop_pct / 100.0);
                let protected = candidate.max(pos.entry_price);
                if protected > pos.stop_loss {
                    pos.stop_loss = protected;
                }
            }
        }

        // 4. Equity marcada a cierre y drawdown.
        let marked_equity = cash
            + position
                .as_ref()
                .map(|p| p.quantity * candle.close)
                .unwrap_or(0.0);
        if marked_equity > peak_equity {
            peak_equity = marked_equity;
        }
        if peak_equity > 0.0 {
            max_drawdown = max_drawdown.max((peak_equity - marked_equity) / peak_equity * 100.0);
        }

        // 5. Señal de entrada para la próxima vela, solo si no hay posición.
        if position.is_some() || i + 1 >= candles.len() || i < start_index {
            continue;
        }
        let in_cooldown = last_stop_close_time
            .map(|stop_time| candle.close_time.saturating_sub(stop_time) < cooldown_ms)
            .unwrap_or(false);
        if in_cooldown && cooldown_ms > 0 {
            continue;
        }
        pending_entry = entry_signal(&candles[..=i], cfg).map(|stop_pct| PendingEntry { stop_pct });
    }

    // Cerrar la posición abierta al final del histórico.
    if let Some(pos) = position.take() {
        report.open_position_at_end = true;
        let last = candles.last();
        let last_close = last.map(|c| c.close).unwrap_or(pos.entry_price);
        let volume = last.map(|c| c.volume).unwrap_or(0.0);
        let exit_price =
            exit_price_with_costs(last_close, pos.quantity, slippage_pct, spread_pct, volume);
        let proceeds = pos.quantity * exit_price;
        let exit_fee = proceeds * fee_pct / 100.0;
        cash += proceeds - exit_fee;
        report.fees_paid += exit_fee;
        closed.push(ClosedTrade {
            net_pnl: proceeds - exit_fee - pos.entry_cost,
        });
    }

    report.final_equity = cash;
    report.strategy_return_pct = (cash / starting_balance - 1.0) * 100.0;
    report.outperformance_pct = report.strategy_return_pct - report.hold_return_pct;
    report.trades = closed.len();
    report.wins = closed.iter().filter(|t| t.net_pnl > 0.0).count();
    report.losses = closed.iter().filter(|t| t.net_pnl <= 0.0).count();
    report.win_rate_pct = if report.trades > 0 {
        report.wins as f64 / report.trades as f64 * 100.0
    } else {
        0.0
    };
    let gross_win: f64 = closed
        .iter()
        .filter(|t| t.net_pnl > 0.0)
        .map(|t| t.net_pnl)
        .sum();
    let gross_loss: f64 = closed
        .iter()
        .filter(|t| t.net_pnl < 0.0)
        .map(|t| -t.net_pnl)
        .sum();
    report.profit_factor = if gross_loss > 0.0 {
        Some((gross_win / gross_loss).abs())
    } else if gross_win > 0.0 {
        None
    } else {
        Some(0.0)
    };
    report.max_drawdown_pct = max_drawdown;
    report
}

/// Backtest de cartera con varios símbolos, caja compartida y límites de posiciones.
/// La curva de capital se registra a mercado en cada instante.
#[allow(clippy::too_many_arguments)]
pub fn run_portfolio_backtest(
    symbol_candles: &[(String, Vec<Candle>)],
    interval: &str,
    cfg: &RuntimeConfig,
    fee_pct: f64,
    slippage_pct: f64,
    spread_pct: f64,
    holdout_pct: f64,
    starting_balance: f64,
) -> PortfolioReport {
    let spread_pct = spread_pct.max(0.0);
    let starts: Vec<usize> = symbol_candles
        .iter()
        .map(|(_, candles)| {
            if candles.len() >= MIN_CANDLES {
                MIN_CANDLES - 1
            } else {
                candles.len()
            }
        })
        .collect();
    let mut report = run_portfolio_core(
        symbol_candles,
        interval,
        cfg,
        fee_pct,
        slippage_pct,
        spread_pct,
        starting_balance,
        &starts,
    );
    let holdout_pct = holdout_pct.clamp(0.0, 90.0);
    if holdout_pct > 0.0
        && !symbol_candles.is_empty()
        && symbol_candles
            .iter()
            .all(|(_, candles)| candles.len() >= MIN_CANDLES * 2)
    {
        let holdout_starts: Vec<usize> = symbol_candles
            .iter()
            .map(|(_, candles)| {
                let split = ((candles.len() as f64) * (1.0 - holdout_pct / 100.0)) as usize;
                split.clamp(MIN_CANDLES, candles.len().saturating_sub(2))
            })
            .collect();
        let mut holdout = run_portfolio_core(
            symbol_candles,
            interval,
            cfg,
            fee_pct,
            slippage_pct,
            spread_pct,
            starting_balance,
            &holdout_starts,
        );
        holdout.holdout = None;
        report.holdout = Some(Box::new(holdout));
    }
    report
}

struct PortfolioSymbol {
    candles: Vec<Candle>,
    pending_entry: Option<PendingEntry>,
    position: Option<OpenPosition>,
    last_stop_close_time: Option<u64>,
    last_close: Option<f64>,
    trade_start: usize,
}

#[allow(clippy::too_many_arguments)]
fn run_portfolio_core(
    symbol_candles: &[(String, Vec<Candle>)],
    interval: &str,
    cfg: &RuntimeConfig,
    fee_pct: f64,
    slippage_pct: f64,
    spread_pct: f64,
    starting_balance: f64,
    trade_starts: &[usize],
) -> PortfolioReport {
    let starting_balance = starting_balance.max(0.0);
    let fee_pct = fee_pct.max(0.0);
    let slippage_pct = slippage_pct.max(0.0);
    let symbols: Vec<String> = symbol_candles
        .iter()
        .map(|(symbol, _)| symbol.clone())
        .collect();
    let from = symbol_candles
        .iter()
        .filter_map(|(_, candles)| candles.first().map(|c| c.close_time))
        .min()
        .map(format_time)
        .unwrap_or_else(|| "—".to_string());
    let to = symbol_candles
        .iter()
        .filter_map(|(_, candles)| candles.last().map(|c| c.close_time))
        .max()
        .map(format_time)
        .unwrap_or_else(|| "—".to_string());
    let total_candles: usize = symbol_candles.iter().map(|(_, c)| c.len()).sum();

    // Índice por timestamp para recorrer cada vela una sola vez.
    let mut by_time: BTreeMap<u64, Vec<(usize, usize)>> = BTreeMap::new();
    for (idx, (_, candles)) in symbol_candles.iter().enumerate() {
        for (candle_idx, candle) in candles.iter().enumerate() {
            by_time
                .entry(candle.close_time)
                .or_default()
                .push((idx, candle_idx));
        }
    }

    let mut states: Vec<PortfolioSymbol> = symbol_candles
        .iter()
        .enumerate()
        .map(|(idx, _)| PortfolioSymbol {
            candles: Vec::new(),
            pending_entry: None,
            position: None,
            last_stop_close_time: None,
            last_close: None,
            trade_start: trade_starts.get(idx).copied().unwrap_or(MIN_CANDLES - 1),
        })
        .collect();
    let mut cash = starting_balance;
    let mut closed: Vec<ClosedTrade> = Vec::new();
    let mut fees_paid = 0.0;
    let mut peak_equity = starting_balance;
    let mut max_drawdown = 0.0_f64;
    let mut max_concurrent = 0usize;
    let mut exposure_sum = 0.0;
    let mut exposure_count = 0usize;
    let mut equity_curve: Vec<PortfolioEquityPoint> = Vec::new();
    let mut open_at_end = 0usize;
    let cooldown_ms = (cfg.cooldown_after_stop_minutes as u64).saturating_mul(60_000);
    let mut open_positions = 0usize;

    if starting_balance <= 0.0 {
        return portfolio_report_placeholder(
            symbols,
            interval,
            total_candles,
            from,
            to,
            starting_balance,
            fee_pct,
            slippage_pct,
            spread_pct,
        );
    }

    for (time, entries) in by_time {
        let mut new_entries_this_time = 0usize;
        let mut entries_sorted = entries;
        entries_sorted.sort_unstable_by_key(|(idx, candle_idx)| (*idx, *candle_idx));
        for (sym_index, candle_index) in entries_sorted {
            let state_index = sym_index;
            // Copia de la vela para no mantener préstamos mutables sobre states.
            let candle = symbol_candles[sym_index].1[candle_index].clone();
            let state = &mut states[state_index];

            // 1. Entrada pendiente al open de esta vela.
            if state.position.is_none() {
                if let Some(pending) = state.pending_entry.take() {
                    let slots_ok = open_positions < cfg.max_open_positions
                        && new_entries_this_time < cfg.max_new_positions_per_scan;
                    if slots_ok {
                        let intended_notional = cash * cfg.max_position_pct / 100.0;
                        let entry_slip = effective_slippage_pct(
                            slippage_pct,
                            spread_pct,
                            intended_notional,
                            candle.open,
                            candle.volume,
                        );
                        let entry_price = candle.open * (1.0 + entry_slip / 100.0);
                        let stop_pct = pending.stop_pct;
                        let stop_loss = entry_price * (1.0 - stop_pct / 100.0);
                        let take_profit =
                            entry_price * (1.0 + stop_pct * cfg.risk_reward_ratio / 100.0);
                        let risk_budget = cash * cfg.risk_per_trade_pct / 100.0;
                        let risk_per_unit = (entry_price - stop_loss).max(0.0);
                        let qty_by_risk = if risk_per_unit > 0.0 {
                            risk_budget / risk_per_unit
                        } else {
                            0.0
                        };
                        let qty_by_cap = cash * cfg.max_position_pct / 100.0 / entry_price;
                        let quantity = qty_by_risk.min(qty_by_cap).max(0.0);
                        let notional = quantity * entry_price;
                        if quantity > 0.0
                            && notional >= cfg.min_order_quote
                            && notional * (1.0 + fee_pct / 100.0) <= cash
                        {
                            let entry_fee = notional * fee_pct / 100.0;
                            cash -= notional + entry_fee;
                            fees_paid += entry_fee;
                            state.position = Some(OpenPosition {
                                quantity,
                                entry_price,
                                initial_stop: stop_loss,
                                stop_loss,
                                take_profit,
                                highest_price: entry_price,
                                entry_cost: notional + entry_fee,
                            });
                            open_positions += 1;
                            new_entries_this_time += 1;
                            max_concurrent = max_concurrent.max(open_positions);
                        }
                    }
                }
            }

            // 2. Salidas dentro de la vela.
            let exit = if let Some(pos) = state.position.as_ref() {
                if candle.low <= pos.stop_loss {
                    let trigger = if candle.open <= pos.stop_loss {
                        candle.open
                    } else {
                        pos.stop_loss
                    };
                    Some((
                        exit_price_with_costs(
                            trigger,
                            pos.quantity,
                            slippage_pct,
                            spread_pct,
                            candle.volume,
                        ),
                        ExitReason::StopLoss,
                    ))
                } else if candle.high >= pos.take_profit {
                    let trigger = if candle.open >= pos.take_profit {
                        candle.open
                    } else {
                        pos.take_profit
                    };
                    Some((
                        exit_price_with_costs(
                            trigger,
                            pos.quantity,
                            slippage_pct,
                            spread_pct,
                            candle.volume,
                        ),
                        ExitReason::TakeProfit,
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((exit_price, reason)) = exit {
                let pos = state.position.take().expect("posición abierta");
                let proceeds = pos.quantity * exit_price;
                let exit_fee = proceeds * fee_pct / 100.0;
                cash += proceeds - exit_fee;
                fees_paid += exit_fee;
                if reason == ExitReason::StopLoss {
                    state.last_stop_close_time = Some(candle.close_time);
                }
                closed.push(ClosedTrade {
                    net_pnl: proceeds - exit_fee - pos.entry_cost,
                });
                open_positions = open_positions.saturating_sub(1);
            }

            // 3. Trailing y máximo favorable.
            if let Some(pos) = state.position.as_mut() {
                if candle.high > pos.highest_price {
                    pos.highest_price = candle.high;
                }
                let risk_per_unit = (pos.entry_price - pos.initial_stop).max(0.0);
                if cfg.trailing_stop_pct > 0.0
                    && risk_per_unit > 0.0
                    && pos.highest_price >= pos.entry_price + risk_per_unit * cfg.breakeven_at_r
                {
                    let candidate = pos.highest_price * (1.0 - cfg.trailing_stop_pct / 100.0);
                    let protected = candidate.max(pos.entry_price);
                    if protected > pos.stop_loss {
                        pos.stop_loss = protected;
                    }
                }
            }

            state.last_close = Some(candle.close);
            state.candles.push(candle.clone());

            // 4. Señal para la siguiente vela (solo si no hay posición).
            let i = state.candles.len() - 1;
            if i + 1 >= symbol_candles[sym_index].1.len()
                || state.position.is_some()
                || i < state.trade_start
                || state.pending_entry.is_some()
            {
                continue;
            }
            let in_cooldown = state
                .last_stop_close_time
                .map(|stop_time| candle.close_time.saturating_sub(stop_time) < cooldown_ms)
                .unwrap_or(false);
            if in_cooldown && cooldown_ms > 0 {
                continue;
            }
            state.pending_entry =
                entry_signal(&state.candles, cfg).map(|stop_pct| PendingEntry { stop_pct });
        }

        // 5. Equity de la cartera a cierre del instante.
        let positions_value: f64 = states
            .iter()
            .filter_map(|state| {
                state
                    .position
                    .as_ref()
                    .map(|pos| pos.quantity * state.last_close.unwrap_or(pos.entry_price))
            })
            .sum();
        let equity = cash + positions_value;
        if equity > peak_equity {
            peak_equity = equity;
        }
        if peak_equity > 0.0 {
            max_drawdown = max_drawdown.max((peak_equity - equity) / peak_equity * 100.0);
        }
        let exposure_pct = if equity > 0.0 {
            positions_value / equity * 100.0
        } else {
            0.0
        };
        exposure_sum += exposure_pct;
        exposure_count += 1;
        equity_curve.push(PortfolioEquityPoint {
            ts: time,
            equity,
            exposure_pct,
            open_positions,
        });
    }

    // Cerrar posiciones abiertas al final del histórico.
    let last_candle_by_symbol: HashMap<usize, (f64, f64)> = symbol_candles
        .iter()
        .enumerate()
        .filter_map(|(idx, (_, candles))| candles.last().map(|c| (idx, (c.close, c.volume))))
        .collect();
    for (idx, state) in states.iter_mut().enumerate() {
        let Some(pos) = state.position.take() else {
            continue;
        };
        open_at_end += 1;
        let (last_close, volume) = last_candle_by_symbol
            .get(&idx)
            .copied()
            .unwrap_or((pos.entry_price, 0.0));
        let exit_price =
            exit_price_with_costs(last_close, pos.quantity, slippage_pct, spread_pct, volume);
        let proceeds = pos.quantity * exit_price;
        let exit_fee = proceeds * fee_pct / 100.0;
        cash += proceeds - exit_fee;
        fees_paid += exit_fee;
        closed.push(ClosedTrade {
            net_pnl: proceeds - exit_fee - pos.entry_cost,
        });
    }

    let trades = closed.len();
    let wins = closed.iter().filter(|t| t.net_pnl > 0.0).count();
    let losses = closed.iter().filter(|t| t.net_pnl <= 0.0).count();
    let gross_win: f64 = closed
        .iter()
        .filter(|t| t.net_pnl > 0.0)
        .map(|t| t.net_pnl)
        .sum();
    let gross_loss: f64 = closed
        .iter()
        .filter(|t| t.net_pnl < 0.0)
        .map(|t| -t.net_pnl)
        .sum();
    let profit_factor = if gross_loss > 0.0 {
        Some((gross_win / gross_loss).abs())
    } else if gross_win > 0.0 {
        None
    } else {
        Some(0.0)
    };
    PortfolioReport {
        symbols,
        interval: interval.to_string(),
        candles: total_candles,
        from,
        to,
        starting_balance,
        fee_pct,
        slippage_pct,
        spread_pct,
        final_equity: cash,
        strategy_return_pct: (cash / starting_balance - 1.0) * 100.0,
        trades,
        wins,
        losses,
        win_rate_pct: if trades > 0 {
            wins as f64 / trades as f64 * 100.0
        } else {
            0.0
        },
        profit_factor,
        max_drawdown_pct: max_drawdown,
        fees_paid,
        open_positions_at_end: open_at_end,
        max_concurrent_positions: max_concurrent,
        avg_exposure_pct: if exposure_count > 0 {
            exposure_sum / exposure_count as f64
        } else {
            0.0
        },
        equity_curve,
        holdout: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn portfolio_report_placeholder(
    symbols: Vec<String>,
    interval: &str,
    candles: usize,
    from: String,
    to: String,
    starting_balance: f64,
    fee_pct: f64,
    slippage_pct: f64,
    spread_pct: f64,
) -> PortfolioReport {
    PortfolioReport {
        symbols,
        interval: interval.to_string(),
        candles,
        from,
        to,
        starting_balance,
        fee_pct,
        slippage_pct,
        spread_pct,
        final_equity: starting_balance,
        strategy_return_pct: 0.0,
        trades: 0,
        wins: 0,
        losses: 0,
        win_rate_pct: 0.0,
        profit_factor: None,
        max_drawdown_pct: 0.0,
        fees_paid: 0.0,
        open_positions_at_end: 0,
        max_concurrent_positions: 0,
        avg_exposure_pct: 0.0,
        equity_curve: Vec::new(),
        holdout: None,
    }
}

/// Devuelve la distancia porcentual del stop si la vela i genera señal de compra.
fn entry_signal(candles: &[Candle], cfg: &RuntimeConfig) -> Option<f64> {
    if candles.len() < MIN_CANDLES {
        return None;
    }
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    if closes.iter().any(|c| !c.is_finite() || *c <= 0.0) {
        return None;
    }
    let ema_fast_series = ema(&closes, EMA_FAST);
    let ema_slow_series = ema(&closes, EMA_SLOW);
    let ema_trend_series = ema(&closes, EMA_TREND);
    if ema_fast_series.len() <= MOMENTUM_LOOKBACK
        || ema_slow_series.is_empty()
        || ema_trend_series.is_empty()
    {
        return None;
    }
    let ema_fast = *ema_fast_series.last()?;
    let ema_fast_prev = ema_fast_series[ema_fast_series.len() - 1 - 5];
    let ema_slow = *ema_slow_series.last()?;
    let ema_trend = *ema_trend_series.last()?;
    let rsi_value = rsi(&closes, RSI_PERIOD)?;
    let ohlc: Vec<CandleOhlc> = candles
        .iter()
        .map(|c| CandleOhlc {
            high: c.high,
            low: c.low,
            close: c.close,
        })
        .collect();
    let atr_value = atr(&ohlc, ATR_PERIOD)?;
    let last_close = *closes.last()?;
    let atr_pct = atr_value / last_close * 100.0;
    let volume_r = volume_ratio(candles);
    let momentum_pct = (last_close / closes[closes.len() - 1 - MOMENTUM_LOOKBACK] - 1.0) * 100.0;

    if rsi_value < cfg.min_rsi
        || rsi_value > cfg.max_rsi
        || atr_pct < cfg.min_atr_pct
        || atr_pct > cfg.max_atr_pct
        || volume_r < cfg.min_volume_ratio
    {
        return None;
    }
    let bearish = ema_fast < ema_slow && ema_slow < ema_trend;
    if bearish {
        return None;
    }
    if cfg.require_uptrend && !(ema_fast > ema_slow && ema_slow > ema_trend) {
        return None;
    }
    let scored = score_technical(&ScoreInput {
        price: last_close,
        ema_fast,
        ema_fast_prev,
        ema_slow,
        ema_trend,
        rsi: rsi_value,
        atr_pct,
        volume_ratio: volume_r,
        momentum_pct,
    });
    if scored.score < cfg.min_score {
        return None;
    }
    let stop_pct = (atr_pct * cfg.stop_atr_multiplier).clamp(cfg.min_stop_pct, cfg.max_stop_pct);
    if !stop_pct.is_finite() || stop_pct <= 0.0 {
        return None;
    }
    Some(stop_pct)
}

fn volume_ratio(candles: &[Candle]) -> f64 {
    if candles.len() < VOLUME_RECENT + VOLUME_BASE {
        return 0.0;
    }
    let recent_start = candles.len() - VOLUME_RECENT;
    let base_start = recent_start - VOLUME_BASE;
    let recent_values: Vec<f64> = candles[recent_start..].iter().map(|c| c.volume).collect();
    let base_values: Vec<f64> = candles[base_start..recent_start]
        .iter()
        .map(|c| c.volume)
        .collect();
    let recent = mean(&recent_values).unwrap_or(0.0);
    let base = mean(&base_values).unwrap_or(0.0);
    if base <= 0.0 {
        0.0
    } else {
        recent / base
    }
}

fn buy_and_hold(
    candles: &[Candle],
    fee_pct: f64,
    slippage_pct: f64,
    starting_balance: f64,
) -> (f64, f64) {
    if candles.len() < 2 || starting_balance <= 0.0 {
        return (starting_balance, 0.0);
    }
    let buy_price = candles[0].open * (1.0 + slippage_pct / 100.0);
    let sell_price = candles[candles.len() - 1].close * (1.0 - slippage_pct / 100.0);
    if buy_price <= 0.0 || sell_price <= 0.0 {
        return (starting_balance, 0.0);
    }
    let quantity = starting_balance / (buy_price * (1.0 + fee_pct / 100.0));
    let final_equity = quantity * sell_price * (1.0 - fee_pct / 100.0);
    (
        final_equity,
        (final_equity / starting_balance - 1.0) * 100.0,
    )
}

fn format_time(close_time_ms: u64) -> String {
    DateTime::<Utc>::from_timestamp_millis(close_time_ms.min(i64::MAX as u64) as i64)
        .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| close_time_ms.to_string())
}

/// Imprime una tabla legible con los resultados de cada símbolo.
pub fn print_reports(reports: &[BacktestReport], interval: &str, fee_pct: f64, slippage_pct: f64) {
    let spread = reports.first().map(|r| r.spread_pct).unwrap_or(0.0);
    println!(
        "Backtest — intervalo {interval}, comisión {fee_pct:.3}% por lado, deslizamiento base {slippage_pct:.3}%, spread {spread:.3}%"
    );
    println!(
        "{:<12} {:>7} {:>11} {:>11} {:>11} {:>7} {:>6} {:>8} {:>8} {:>10}",
        "Símbolo",
        "Velas",
        "Estrategia",
        "Mantener",
        "Diferencia",
        "Trades",
        "Acierto",
        "Drawdown",
        "PF",
        "Holdout"
    );
    for r in reports {
        let pf = match r.profit_factor {
            Some(v) if v.is_finite() => format!("{v:.2}"),
            _ if r.wins > 0 => "∞".to_string(),
            _ => "—".to_string(),
        };
        let holdout = r
            .holdout
            .as_ref()
            .map(|h| format!("{:+.2}% ({} tr)", h.strategy_return_pct, h.trades))
            .unwrap_or_else(|| "—".to_string());
        println!(
            "{:<12} {:>7} {:>10.2}% {:>10.2}% {:>+10.2}% {:>7} {:>5.1}% {:>7.2}% {:>8} {:>10}",
            r.symbol,
            r.candles,
            r.strategy_return_pct,
            r.hold_return_pct,
            r.outperformance_pct,
            r.trades,
            r.win_rate_pct,
            r.max_drawdown_pct,
            pf,
            holdout
        );
    }
    println!(
        "Detalle: comisiones + spread + impacto por participación en el volumen de la vela. «Holdout» es la parte final reservada (fuera de muestra, indicadores con histórico previo). «Diferencia» = Estrategia − Mantener."
    );
}

/// Imprime el resumen de la cartera multi-posición.
pub fn print_portfolio_report(report: &PortfolioReport, interval: &str) {
    println!(
        "\nCartera multi-posición — intervalo {interval}, {} símbolos, caja compartida, máx. posiciones concurrentes {}",
        report.symbols.len(),
        report.max_concurrent_positions
    );
    println!(
        "  Retorno {:+.2}% | Equity final {:.2} | Trades {} (acierto {:.1}%) | DD máx {:.2}% | Exposición media {:.1}% | Comisiones {:.2} | Abiertas al final {}",
        report.strategy_return_pct,
        report.final_equity,
        report.trades,
        report.win_rate_pct,
        report.max_drawdown_pct,
        report.avg_exposure_pct,
        report.fees_paid,
        report.open_positions_at_end
    );
    if let Some(holdout) = &report.holdout {
        println!(
            "  Holdout fuera de muestra: retorno {:+.2}% | Trades {} | DD máx {:.2}% | Exposición media {:.1}%",
            holdout.strategy_return_pct,
            holdout.trades,
            holdout.max_drawdown_pct,
            holdout.avg_exposure_pct
        );
    }
    println!(
        "  Nota: el backtest no modela pausas por pérdida diaria/drawdown ni límites de correlación; las posiciones simultáneas comparten caja y límites de número de posiciones."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_candles(n: usize) -> Vec<Candle> {
        (0..n)
            .map(|i| {
                let close = 100.0 + i as f64 * 0.3;
                Candle {
                    open: close - 0.2,
                    high: close + 0.5,
                    low: close - 0.5,
                    close,
                    volume: 1000.0,
                    close_time: 1_700_000_000_000 + i as u64 * 3_600_000,
                }
            })
            .collect()
    }

    #[test]
    fn backtest_with_insufficient_candles_has_no_trades() {
        let candles = sample_candles(30);
        let cfg = RuntimeConfig::default();
        let report = run_backtest("TEST-EUR", "1h", &candles, &cfg, 0.05, 0.1, 1000.0);
        assert_eq!(report.trades, 0);
        assert_eq!(report.final_equity, 1000.0);
        assert_eq!(report.strategy_return_pct, 0.0);
    }

    #[test]
    fn buy_and_hold_includes_costs() {
        let candles = sample_candles(10);
        let (final_equity, return_pct) = buy_and_hold(&candles, 0.1, 0.2, 1000.0);
        assert!(final_equity < 1000.0 * candles.last().unwrap().close / candles[0].open);
        assert!(return_pct < (candles.last().unwrap().close / candles[0].open - 1.0) * 100.0);
    }

    #[test]
    fn realistic_slippage_grows_with_spread_and_participation() {
        let base = effective_slippage_pct(0.05, 0.0, 100.0, 100.0, 1_000_000.0);
        let with_spread = effective_slippage_pct(0.05, 0.2, 100.0, 100.0, 1_000_000.0);
        assert!((with_spread - (base + 0.1)).abs() < 1e-12);
        let illiquid = effective_slippage_pct(0.05, 0.0, 500.0, 100.0, 100.0);
        assert!(illiquid > base + 0.2, "impacto esperado: {illiquid}");
        let capped = effective_slippage_pct(0.05, 0.0, 1e12, 100.0, 1.0);
        assert!(capped <= 0.05 + 1.0 + 1e-12);
    }

    #[test]
    fn portfolio_limits_shared_cash_and_holdout_run() {
        let cfg = RuntimeConfig {
            max_open_positions: 1,
            max_new_positions_per_scan: 1,
            min_score: 0.0,
            min_rsi: 0.0,
            max_rsi: 100.0,
            min_volume_ratio: 0.0,
            min_atr_pct: 0.01,
            max_atr_pct: 50.0,
            require_uptrend: false,
            min_stop_pct: 1.0,
            max_stop_pct: 5.0,
            ..Default::default()
        };
        let a = sample_candles(140);
        let mut b = sample_candles(140);
        // B sube más que A para que ambas generen señales.
        for (i, candle) in b.iter_mut().enumerate() {
            let extra = i as f64 * 0.15;
            candle.open += extra;
            candle.high += extra;
            candle.low += extra;
            candle.close += extra;
        }
        let inputs = vec![("AAA-USDC".to_string(), a), ("BBB-USDC".to_string(), b)];
        let report = run_portfolio_backtest(&inputs, "1h", &cfg, 0.05, 0.05, 0.1, 30.0, 1000.0);
        assert_eq!(report.symbols.len(), 2);
        assert!(report.final_equity.is_finite());
        assert!(report.max_concurrent_positions <= 1);
        assert!(!report.equity_curve.is_empty());
        assert!(report.holdout.is_some(), "debe calcular holdout");
        assert!(report.avg_exposure_pct >= 0.0 && report.avg_exposure_pct <= 100.0);
        // El holdout no puede operar antes de su punto de corte.
        let holdout = report.holdout.as_ref().unwrap();
        assert!(holdout.equity_curve.iter().all(|p| p.open_positions <= 1));
    }

    #[test]
    fn single_symbol_holdout_starts_after_split() {
        let cfg = RuntimeConfig {
            min_score: 0.0,
            min_rsi: 0.0,
            max_rsi: 100.0,
            min_volume_ratio: 0.0,
            min_atr_pct: 0.01,
            max_atr_pct: 50.0,
            require_uptrend: false,
            ..Default::default()
        };
        let candles = sample_candles(160);
        let report = run_backtest_with_options(
            "TEST-USDC",
            "1h",
            &candles,
            &cfg,
            0.05,
            0.05,
            0.1,
            30.0,
            1000.0,
        );
        let holdout = report.holdout.expect("holdout");
        assert!(holdout.candles == candles.len());
        assert!(holdout.trades <= report.trades || report.trades == 0);
        assert!(holdout.holdout.is_none());
        // «Mantener» del holdout se calcula solo sobre el tramo final reservado.
        let (_, expected_hold_return) = buy_and_hold(
            &candles[112..],
            holdout.fee_pct,
            holdout.slippage_pct + holdout.spread_pct / 2.0,
            holdout.starting_balance,
        );
        assert!((holdout.hold_return_pct - expected_hold_return).abs() < 1e-9);
        assert!((holdout.hold_return_pct - report.hold_return_pct).abs() > 1e-6);
    }
}
