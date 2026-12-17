use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use tokio::sync::{mpsc, watch};

use crate::config::{Config, SharedConfig};
use crate::control::BotControl;
use crate::domain::{CoinAnalysis, TradeProposal, Trend};
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::{Broker, ExchangeInfo, SymbolRules};
use crate::risk::RiskHandle;
use crate::store::PositionStore;

/// Agente 3: aplica umbrales de calidad, gestiona el riesgo y crea propuestas de compra.
pub struct FilterAgent {
    cfg: SharedConfig,
    broker: Arc<dyn Broker>,
    store: Arc<PositionStore>,
    rules: Arc<ExchangeInfo>,
    bus: EventBus,
    control: BotControl,
    risk: RiskHandle,
}

impl FilterAgent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: SharedConfig,
        broker: Arc<dyn Broker>,
        store: Arc<PositionStore>,
        rules: Arc<ExchangeInfo>,
        bus: EventBus,
        control: BotControl,
        risk: RiskHandle,
    ) -> Self {
        Self {
            cfg,
            broker,
            store,
            rules,
            bus,
            control,
            risk,
        }
    }

    pub async fn run(
        self,
        mut rx: mpsc::Receiver<Vec<CoinAnalysis>>,
        mut shutdown: watch::Receiver<bool>,
        tx: mpsc::Sender<Vec<TradeProposal>>,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                msg = rx.recv() => {
                    let Some(analyses) = msg else { break; };
                    if self.control.is_paused() {
                        continue;
                    }
                    let proposals = self.process(analyses).await;
                    if proposals.is_empty() {
                        continue;
                    }
                    if tx.send(proposals).await.is_err() {
                        if !*shutdown.borrow() {
                            self.bus.emit(
                                Agent::Filter,
                                EventLevel::Error,
                                Event::AgentError {
                                    context: "filtro: enviar propuestas".to_string(),
                                    error: "el canal hacia el comprador está cerrado".to_string(),
                                },
                            );
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn process(&self, analyses: Vec<CoinAnalysis>) -> Vec<TradeProposal> {
        if self.control.is_paused() {
            return Vec::new();
        }
        let cfg = self.cfg.read().await.clone();
        let analyzed = analyses.len();
        let open_positions = self.store.len().await;
        let held: HashSet<String> = self
            .store
            .snapshot()
            .await
            .into_iter()
            .map(|p| p.symbol)
            .collect();

        if analyses.is_empty() {
            self.bus.emit(
                Agent::Filter,
                EventLevel::Info,
                Event::FilterCompleted {
                    analyzed: 0,
                    accepted: 0,
                    open_positions,
                    symbols: Vec::new(),
                },
            );
            return Vec::new();
        }

        let slots = cfg
            .max_open_positions
            .saturating_sub(open_positions)
            .min(cfg.max_new_positions_per_scan);
        if slots == 0 {
            self.bus.emit(
                Agent::Filter,
                EventLevel::Info,
                Event::FilterCompleted {
                    analyzed,
                    accepted: 0,
                    open_positions,
                    symbols: Vec::new(),
                },
            );
            return Vec::new();
        }

        let balances = match self.broker.balances().await {
            Ok(balances) => balances,
            Err(error) => {
                self.bus.emit(
                    Agent::Filter,
                    EventLevel::Error,
                    Event::AgentError {
                        context: "filtro: consultar saldos".to_string(),
                        error: error.to_string(),
                    },
                );
                self.bus.emit(
                    Agent::Filter,
                    EventLevel::Info,
                    Event::FilterCompleted {
                        analyzed,
                        accepted: 0,
                        open_positions,
                        symbols: Vec::new(),
                    },
                );
                return Vec::new();
            }
        };

        let mut sorted = analyses;
        sorted.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    b.volume_ratio
                        .partial_cmp(&a.volume_ratio)
                        .unwrap_or(Ordering::Equal)
                })
        });

        let mut proposals: Vec<TradeProposal> = Vec::new();
        for analysis in sorted {
            if proposals.len() >= slots {
                break;
            }
            match self.evaluate(&cfg, &analysis, &balances, &held) {
                Ok(proposal) => {
                    self.bus.emit(
                        Agent::Filter,
                        EventLevel::Info,
                        Event::FilterAccepted {
                            symbol: proposal.symbol.clone(),
                            score: proposal.score,
                            entry_price: proposal.price,
                            stop_loss: proposal.stop_loss,
                            take_profit: proposal.take_profit,
                            quantity: proposal.quantity,
                            notional_quote: proposal.notional_quote,
                            risk_quote: proposal.risk_quote,
                            stop_loss_pct: proposal.stop_loss_pct,
                            take_profit_pct: proposal.take_profit_pct,
                        },
                    );
                    proposals.push(proposal);
                }
                Err(reasons) => {
                    self.bus.emit(
                        Agent::Filter,
                        EventLevel::Info,
                        Event::FilterRejected {
                            symbol: analysis.symbol,
                            score: analysis.score,
                            reasons,
                        },
                    );
                }
            }
        }

        let symbols: Vec<String> = proposals.iter().map(|p| p.symbol.clone()).collect();
        self.bus.emit(
            Agent::Filter,
            EventLevel::Info,
            Event::FilterCompleted {
                analyzed,
                accepted: proposals.len(),
                open_positions,
                symbols,
            },
        );
        proposals
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &self,
        cfg: &Config,
        analysis: &CoinAnalysis,
        balances: &BTreeMap<String, f64>,
        held: &HashSet<String>,
    ) -> Result<TradeProposal, Vec<String>> {
        let mut invalid: Vec<String> = Vec::new();
        if !analysis.score.is_finite() {
            invalid.push("score inválido".to_string());
        }
        if !analysis.rsi.is_finite() {
            invalid.push("RSI inválido".to_string());
        }
        if !analysis.volume_ratio.is_finite() {
            invalid.push("volumen relativo inválido".to_string());
        }
        if !analysis.atr_pct.is_finite() {
            invalid.push("ATR inválido".to_string());
        }
        if !invalid.is_empty() {
            return Err(invalid);
        }

        let mut reasons: Vec<String> = Vec::new();

        if analysis.score < cfg.min_score {
            reasons.push(format!(
                "score {:.1} < mínimo {:.1}",
                analysis.score, cfg.min_score
            ));
        }
        if analysis.rsi < cfg.min_rsi {
            reasons.push(format!(
                "RSI {:.1} < mínimo {:.1}",
                analysis.rsi, cfg.min_rsi
            ));
        }
        if analysis.rsi > cfg.max_rsi {
            reasons.push(format!(
                "RSI {:.1} > máximo {:.1}",
                analysis.rsi, cfg.max_rsi
            ));
        }
        if analysis.volume_ratio < cfg.min_volume_ratio {
            reasons.push(format!(
                "volumen x{:.2} < mínimo x{:.2}",
                analysis.volume_ratio, cfg.min_volume_ratio
            ));
        }
        if analysis.atr_pct < cfg.min_atr_pct {
            reasons.push(format!(
                "ATR {:.2}% < mínimo {:.2}%",
                analysis.atr_pct, cfg.min_atr_pct
            ));
        }
        if analysis.atr_pct > cfg.max_atr_pct {
            reasons.push(format!(
                "ATR {:.2}% > máximo {:.2}%",
                analysis.atr_pct, cfg.max_atr_pct
            ));
        }
        if let Some(reason) = spread_rejection(cfg, analysis.spread_pct) {
            reasons.push(reason);
        }
        if let Some(reason) = trend_rejection(cfg, analysis.trend) {
            reasons.push(reason);
        }
        if held.contains(&analysis.symbol) {
            reasons.push("ya hay una posición abierta en este símbolo".to_string());
        }
        if let Some(until) = self.risk.cooldown_until(&analysis.symbol) {
            reasons.push(format!(
                "enfriamiento tras stop loss hasta {}",
                until.format("%Y-%m-%d %H:%M UTC")
            ));
        }
        if !reasons.is_empty() {
            return Err(reasons);
        }

        let Some(rule) = self.rules.get(&analysis.symbol) else {
            return Err(vec!["sin reglas de mercado para el símbolo".to_string()]);
        };
        if let Some(reason) = market_rejection(cfg, rule) {
            return Err(vec![reason]);
        }
        if !analysis.price.is_finite() || analysis.price <= 0.0 {
            return Err(vec!["precio de entrada inválido".to_string()]);
        }

        // Distancia al stop: ATR * multiplicador, acotada entre MIN_STOP_PCT y MAX_STOP_PCT.
        let stop_pct =
            (analysis.atr_pct * cfg.stop_atr_multiplier).clamp(cfg.min_stop_pct, cfg.max_stop_pct);
        let take_pct = stop_pct * cfg.risk_reward_ratio;
        let price = analysis.price;
        let stop_loss = rule.round_price(price * (1.0 - stop_pct / 100.0));
        let take_profit = rule.round_price(price * (1.0 + take_pct / 100.0));
        if stop_loss <= 0.0 || stop_loss >= price || take_profit <= price {
            return Err(vec![
                "no se pudieron calcular niveles de stop/take válidos".to_string()
            ]);
        }

        let actual_stop_pct = (price - stop_loss) / price * 100.0;
        let actual_tp_pct = (take_profit - price) / price * 100.0;
        let risk_per_unit = price - stop_loss;
        if risk_per_unit <= 0.0 {
            return Err(vec!["distancia al stop inválida".to_string()]);
        }

        let quote = rule.quote_asset.to_uppercase();
        let balance = balances.get(&quote).copied().unwrap_or(0.0);
        // El riesgo nominal se alinea con el tope de posición: el presupuesto efectivo
        // nunca supera el tope × la distancia al stop.
        let risk_budget = risk_budget_quote(balance, cfg, stop_pct);
        let qty_by_risk = risk_budget / risk_per_unit;
        // Reserva margen para comisión de compra, deslizamiento y buffer configurado.
        let cost_buffer_pct = cfg.buy_buffer_pct + cfg.effective_fee_pct();
        let position_budget =
            (balance * cfg.max_position_pct / 100.0).min(balance / (1.0 + cost_buffer_pct / 100.0));
        if !position_budget.is_finite() || position_budget <= 0.0 {
            return Err(vec![format!(
                "saldo disponible insuficiente en {quote} para operar"
            )]);
        }
        let mut raw_qty = qty_by_risk.min(position_budget / price);
        if rule.max_qty > 0.0 {
            raw_qty = raw_qty.min(rule.max_qty);
        }
        let quantity = rule.round_qty_down(raw_qty);
        if quantity <= 0.0 {
            return Err(vec![format!(
                "la cantidad calculada es 0 tras redondear al stepSize {}",
                rule.step_size
            )]);
        }
        if rule.min_qty > 0.0 && quantity < rule.min_qty {
            return Err(vec![format!(
                "cantidad {quantity} menor que el mínimo del par {}",
                rule.min_qty
            )]);
        }

        let notional_quote = quantity * price;
        let min_notional = rule.min_notional.max(cfg.min_order_quote);
        if notional_quote < min_notional {
            return Err(vec![format!(
                "nocional {notional_quote:.2} menor que el mínimo {min_notional:.2}",
            )]);
        }
        if let Some(max_notional) = rule.max_notional {
            if notional_quote > max_notional {
                return Err(vec![format!(
                    "nocional {notional_quote:.2} supera el máximo del par {max_notional:.2}"
                )]);
            }
        }

        Ok(TradeProposal {
            symbol: analysis.symbol.clone(),
            price,
            quantity,
            notional_quote,
            stop_loss,
            take_profit,
            stop_loss_pct: actual_stop_pct,
            take_profit_pct: actual_tp_pct,
            risk_quote: quantity * risk_per_unit,
            score: analysis.score,
            reasons: analysis.reasons.clone(),
        })
    }
}

fn market_rejection(cfg: &Config, rule: &SymbolRules) -> Option<String> {
    if !rule.is_trading() {
        Some("el símbolo no está en estado TRADING".to_string())
    } else if !cfg.is_market_enabled(rule) {
        Some("el mercado no está habilitado en la selección actual".to_string())
    } else {
        None
    }
}

fn trend_rejection(cfg: &Config, trend: Trend) -> Option<String> {
    if trend == Trend::Bearish {
        Some("tendencia bajista (bloqueada en todos los perfiles)".to_string())
    } else if cfg.require_uptrend && trend != Trend::Bullish {
        Some(format!("tendencia {} (se exige alcista)", trend.as_str()))
    } else {
        None
    }
}

fn spread_rejection(cfg: &Config, spread_pct: f64) -> Option<String> {
    if !spread_pct.is_finite() || spread_pct < 0.0 {
        Some("spread inválido".to_string())
    } else if spread_pct > cfg.max_spread_pct {
        Some(format!(
            "spread {:.3}% > máximo {:.3}%",
            spread_pct, cfg.max_spread_pct
        ))
    } else {
        None
    }
}

fn risk_budget_quote(balance: f64, cfg: &Config, stop_pct: f64) -> f64 {
    let nominal = balance * cfg.risk_per_trade_pct / 100.0;
    let capped_by_position = balance * cfg.max_position_pct / 100.0 * stop_pct / 100.0;
    nominal.min(capped_by_position).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigPreset, RuntimeConfig};

    #[test]
    fn disabled_or_halted_market_is_rejected() {
        use crate::config::{ExchangeMarketsConfig, QuoteGroupSelection};
        use crate::exchange::SymbolRules;

        let rule = SymbolRules {
            symbol: "ADA-USDC".to_string(),
            base_asset: "ADA".to_string(),
            quote_asset: "USDC".to_string(),
            status: "TRADING".to_string(),
            tick_size: "0.01".to_string(),
            step_size: "1".to_string(),
            min_qty: 1.0,
            max_qty: 1000.0,
            min_notional: 1.0,
            max_notional: None,
        };
        let mut cfg = Config::default();
        assert!(market_rejection(&cfg, &rule).is_some());

        cfg.exchange_markets = ExchangeMarketsConfig {
            quotes: BTreeMap::from([(
                "USDC".to_string(),
                QuoteGroupSelection {
                    all: false,
                    bases: vec!["ADA".to_string()],
                },
            )]),
        };
        assert!(market_rejection(&cfg, &rule).is_none());

        let mut halted = rule.clone();
        halted.status = "HALTED".to_string();
        let reason = market_rejection(&cfg, &halted).expect("halted debe rechazarse");
        assert!(reason.contains("TRADING"), "motivo inesperado: {reason}");
    }

    #[test]
    fn bearish_trend_is_blocked_even_when_uptrend_is_optional() {
        let cfg = Config {
            require_uptrend: false,
            ..Config::default()
        };
        let reason = trend_rejection(&cfg, Trend::Bearish).expect("bajista debe bloquearse");
        assert!(reason.contains("bajista"), "motivo inesperado: {reason}");
        assert!(trend_rejection(&cfg, Trend::Neutral).is_none());
        assert!(trend_rejection(&cfg, Trend::Bullish).is_none());

        let cfg = Config {
            require_uptrend: true,
            ..Config::default()
        };
        assert!(trend_rejection(&cfg, Trend::Bearish).is_some());
        assert!(trend_rejection(&cfg, Trend::Neutral).is_some());
        assert!(trend_rejection(&cfg, Trend::Bullish).is_none());
    }

    #[test]
    fn high_risk_profile_keeps_optional_uptrend_but_blocks_bearish() {
        let mut cfg = Config::default();
        RuntimeConfig::preset(ConfigPreset::HighRisk).apply_to(&mut cfg);
        assert!(!cfg.require_uptrend);
        assert!(trend_rejection(&cfg, Trend::Bearish).is_some());
        assert!(trend_rejection(&cfg, Trend::Neutral).is_none());
        assert!(trend_rejection(&cfg, Trend::Bullish).is_none());
    }

    #[test]
    fn spread_limit_rejects_wide_and_invalid_values() {
        let cfg = Config {
            max_spread_pct: 0.50,
            ..Config::default()
        };
        assert!(spread_rejection(&cfg, 0.50).is_none());
        assert!(spread_rejection(&cfg, 0.20).is_none());
        let reason = spread_rejection(&cfg, 0.51).expect("spread alto debe rechazarse");
        assert!(reason.contains("spread"), "motivo inesperado: {reason}");
        assert!(spread_rejection(&cfg, -0.1).is_some());
        assert!(spread_rejection(&cfg, f64::NAN).is_some());
    }

    #[test]
    fn risk_budget_is_capped_by_position_size_and_stop() {
        let mut cfg = Config::default();
        // Por defecto: 1000 USDC, riesgo nominal 10 USDC; con stop 1,5 % y tope 25 %, el tope da 3,75 USDC.
        assert!((risk_budget_quote(1000.0, &cfg, 1.5) - 3.75).abs() < 1e-9);
        // Con stop 6 % el tope da 15 USDC y manda el riesgo nominal de 10 USDC.
        assert!((risk_budget_quote(1000.0, &cfg, 6.0) - 10.0).abs() < 1e-9);

        RuntimeConfig::preset(ConfigPreset::LowRisk).apply_to(&mut cfg);
        // Mínimo riesgo: nominal 4 USDC; tope 10 % × stop 4 % = 4 USDC, alineados.
        assert!((risk_budget_quote(1000.0, &cfg, 4.0) - 4.0).abs() < 1e-9);
        assert!((risk_budget_quote(1000.0, &cfg, 1.5) - 1.5).abs() < 1e-9);
    }
}
