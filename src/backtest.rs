//! Backtest histórico de la estrategia con comisiones y deslizamiento.
//!
//! Usa la misma lógica de indicadores, score, filtros y cálculo de stop/objetivo/trailing
//! que el bot, pero simula velas cerradas (una posición por símbolo a la vez).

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

/// Ejecuta el backtest sobre velas ordenadas cronológicamente.
pub fn run_backtest(
    symbol: &str,
    interval: &str,
    candles: &[Candle],
    cfg: &RuntimeConfig,
    fee_pct: f64,
    slippage_pct: f64,
    starting_balance: f64,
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
    let (hold_final_equity, hold_return_pct) =
        buy_and_hold(candles, fee_pct, slippage_pct, starting_balance);

    let mut report = BacktestReport {
        symbol: symbol.to_string(),
        interval: interval.to_string(),
        candles: candles.len(),
        from,
        to,
        starting_balance,
        fee_pct,
        slippage_pct,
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
    };
    if candles.len() < MIN_CANDLES + 2 || starting_balance <= 0.0 {
        report.final_equity = starting_balance;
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
    let start_index = MIN_CANDLES - 1;

    for i in 1..candles.len() {
        let candle = &candles[i];

        // 1. Entrada pendiente al open de esta vela (la señal se calculó con la vela anterior).
        if position.is_none() {
            if let Some(pending) = pending_entry.take() {
                let entry_price = candle.open * (1.0 + slippage_pct / 100.0);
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
                Some((trigger * (1.0 - slippage_pct / 100.0), ExitReason::StopLoss))
            } else if candle.high >= pos.take_profit {
                let trigger = if candle.open >= pos.take_profit {
                    candle.open
                } else {
                    pos.take_profit
                };
                Some((
                    trigger * (1.0 - slippage_pct / 100.0),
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
        let last_close = candles.last().map(|c| c.close).unwrap_or(pos.entry_price);
        let exit_price = last_close * (1.0 - slippage_pct / 100.0);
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
    println!(
        "Backtest — intervalo {interval}, comisión {fee_pct:.3}% por lado, deslizamiento {slippage_pct:.3}%"
    );
    println!(
        "{:<12} {:>7} {:>11} {:>11} {:>11} {:>7} {:>6} {:>8} {:>8}",
        "Símbolo",
        "Velas",
        "Estrategia",
        "Mantener",
        "Diferencia",
        "Trades",
        "Acierto",
        "Drawdown",
        "PF"
    );
    for r in reports {
        let pf = match r.profit_factor {
            Some(v) if v.is_finite() => format!("{v:.2}"),
            _ if r.wins > 0 => "∞".to_string(),
            _ => "—".to_string(),
        };
        println!(
            "{:<12} {:>7} {:>10.2}% {:>10.2}% {:>+10.2}% {:>7} {:>5.1}% {:>7.2}% {:>8}",
            r.symbol,
            r.candles,
            r.strategy_return_pct,
            r.hold_return_pct,
            r.outperformance_pct,
            r.trades,
            r.win_rate_pct,
            r.max_drawdown_pct,
            pf
        );
    }
    println!(
        "Detalle: comisiones pagadas por la estrategia y comisiones/deslizamiento incluidos en «Mantener». «Diferencia» = Estrategia − Mantener. La estrategia simula una posición por símbolo, stops/objetivos/trailing por vela y enfriamiento tras stop; no simula la pausa diaria por drawdown."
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
}
