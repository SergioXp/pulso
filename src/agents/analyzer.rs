use std::cmp::Ordering;
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use tokio::sync::{mpsc, watch};

use crate::config::{Config, SharedConfig, MAX_ANALYSIS_CANDLES};
use crate::control::BotControl;
use crate::domain::{Candle, CoinAnalysis, TickerCandidate, Trend};
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::MarketData;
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
const CONCURRENCY: usize = 4;

/// Agente 2: calcula indicadores técnicos y una puntuación para cada candidata.
pub struct AnalyzerAgent {
    cfg: SharedConfig,
    market: Arc<dyn MarketData>,
    bus: EventBus,
    control: BotControl,
}

impl AnalyzerAgent {
    pub fn new(
        cfg: SharedConfig,
        market: Arc<dyn MarketData>,
        bus: EventBus,
        control: BotControl,
    ) -> Self {
        Self {
            cfg,
            market,
            bus,
            control,
        }
    }

    pub async fn run(
        self,
        mut rx: mpsc::Receiver<Vec<TickerCandidate>>,
        mut shutdown: watch::Receiver<bool>,
        tx: mpsc::Sender<Vec<CoinAnalysis>>,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                msg = rx.recv() => {
                    let Some(candidates) = msg else { break; };
                    if self.control.is_paused() {
                        continue;
                    }
                    let cfg = self.cfg.read().await.clone();
                    let analyses = self.analyze_batch(candidates, &cfg).await;
                    if tx.send(analyses).await.is_err() {
                        if !*shutdown.borrow() {
                            self.bus.emit(
                                Agent::Analyzer,
                                EventLevel::Error,
                                Event::AgentError {
                                    context: "analizador: enviar análisis".to_string(),
                                    error: "el canal hacia el filtro está cerrado".to_string(),
                                },
                            );
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn analyze_batch(
        &self,
        candidates: Vec<TickerCandidate>,
        cfg: &Config,
    ) -> Vec<CoinAnalysis> {
        let mut analyses: Vec<CoinAnalysis> = stream::iter(
            candidates
                .into_iter()
                .map(|candidate| self.analyze_one(candidate, cfg)),
        )
        .buffer_unordered(CONCURRENCY)
        .filter_map(|analysis| async move { analysis })
        .collect()
        .await;

        analyses.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    b.volume_ratio
                        .partial_cmp(&a.volume_ratio)
                        .unwrap_or(Ordering::Equal)
                })
        });
        analyses
    }

    async fn analyze_one(&self, candidate: TickerCandidate, cfg: &Config) -> Option<CoinAnalysis> {
        let symbol = candidate.symbol.clone();
        let limit = (cfg.analysis_candles.min(MAX_ANALYSIS_CANDLES) + 1).min(1000);
        let mut candles = match self
            .market
            .klines(&symbol, &cfg.analysis_interval, limit)
            .await
        {
            Ok(candles) => candles,
            Err(error) => {
                self.reject(&symbol, &format!("no se pudieron obtener velas: {error}"));
                return None;
            }
        };

        // La última vela puede estar en formación: se descarta para no analizar datos incompletos.
        if candles.len() > 1 {
            candles.pop();
        }
        if candles.len() < MIN_CANDLES {
            self.reject(
                &symbol,
                &format!(
                    "velas cerradas insuficientes ({}, mínimo {MIN_CANDLES})",
                    candles.len()
                ),
            );
            return None;
        }

        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        if closes
            .iter()
            .any(|close| !close.is_finite() || *close <= 0.0)
        {
            self.reject(&symbol, "la serie de precios contiene valores inválidos");
            return None;
        }

        let ema_fast_series = ema(&closes, EMA_FAST);
        let ema_slow_series = ema(&closes, EMA_SLOW);
        let ema_trend_series = ema(&closes, EMA_TREND);
        if ema_fast_series.len() <= MOMENTUM_LOOKBACK
            || ema_slow_series.is_empty()
            || ema_trend_series.is_empty()
        {
            self.reject(
                &symbol,
                "no hay suficientes medias móviles para evaluar la tendencia",
            );
            return None;
        }

        let Some(&ema_fast) = ema_fast_series.last() else {
            self.reject(&symbol, "no hay EMA rápida disponible");
            return None;
        };
        let Some(&ema_fast_prev) = ema_fast_series.get(ema_fast_series.len() - 1 - 5) else {
            self.reject(&symbol, "no hay EMA rápida previa suficiente");
            return None;
        };
        let Some(&ema_slow) = ema_slow_series.last() else {
            self.reject(&symbol, "no hay EMA lenta disponible");
            return None;
        };
        let Some(&ema_trend) = ema_trend_series.last() else {
            self.reject(&symbol, "no hay EMA de tendencia disponible");
            return None;
        };

        let Some(rsi_value) = rsi(&closes, RSI_PERIOD) else {
            self.reject(&symbol, "no hay velas suficientes para calcular el RSI");
            return None;
        };
        let ohlc: Vec<CandleOhlc> = candles
            .iter()
            .map(|c| CandleOhlc {
                high: c.high,
                low: c.low,
                close: c.close,
            })
            .collect();
        let Some(atr_value) = atr(&ohlc, ATR_PERIOD) else {
            self.reject(&symbol, "no hay velas suficientes para calcular el ATR");
            return None;
        };

        // Los indicadores usan velas cerradas; el tamaño de la orden usa el precio actual
        // del ticker para que el presupuesto y el stop reflejen el mercado real.
        let Some(&last_close) = closes.last() else {
            self.reject(&symbol, "no hay cierres disponibles");
            return None;
        };
        let market_price = candidate.last_price;
        if !market_price.is_finite() || market_price <= 0.0 {
            self.reject(&symbol, "precio actual inválido");
            return None;
        }
        let atr_pct = atr_value / market_price * 100.0;

        let volume_ratio = volume_ratio(&candles);
        let momentum_pct =
            (last_close / closes[closes.len() - 1 - MOMENTUM_LOOKBACK] - 1.0) * 100.0;

        let metrics = [
            ema_fast,
            ema_slow,
            ema_trend,
            rsi_value,
            atr_pct,
            volume_ratio,
            momentum_pct,
            market_price,
        ];
        if metrics.iter().any(|v| !v.is_finite()) {
            self.reject(&symbol, "los indicadores produjeron valores no finitos");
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
            volume_ratio,
            momentum_pct,
        });

        let trend = if scored.bullish_trend {
            Trend::Bullish
        } else if ema_fast < ema_slow && ema_slow < ema_trend {
            Trend::Bearish
        } else {
            Trend::Neutral
        };

        let candles_used = candles.len();
        self.bus.emit(
            Agent::Analyzer,
            EventLevel::Info,
            Event::AnalysisCompleted {
                symbol: symbol.clone(),
                price: market_price,
                score: scored.score,
                trend,
                ema_fast,
                ema_slow,
                ema_trend,
                rsi: rsi_value,
                atr: atr_value,
                atr_pct,
                volume_ratio,
                momentum_pct,
                change_24h_pct: candidate.price_change_24h_pct,
                spread_pct: candidate.spread_pct,
                candles_used,
                reasons: scored.reasons.clone(),
            },
        );

        Some(CoinAnalysis {
            symbol,
            price: market_price,
            score: scored.score,
            trend,
            rsi: rsi_value,
            atr_pct,
            volume_ratio,
            spread_pct: candidate.spread_pct,
            reasons: scored.reasons,
        })
    }

    fn reject(&self, symbol: &str, reason: &str) {
        self.bus.emit(
            Agent::Analyzer,
            EventLevel::Warn,
            Event::AnalysisRejected {
                symbol: symbol.to_string(),
                reason: reason.to_string(),
            },
        );
    }
}

fn volume_ratio(candles: &[Candle]) -> f64 {
    if candles.len() < VOLUME_RECENT + VOLUME_BASE {
        return 0.0;
    }
    let recent_start = candles.len() - VOLUME_RECENT;
    let base_start = recent_start - VOLUME_BASE;
    let recent = mean(
        &candles[recent_start..]
            .iter()
            .map(|c| c.volume)
            .collect::<Vec<_>>(),
    )
    .unwrap_or(0.0);
    let base = mean(
        &candles[base_start..recent_start]
            .iter()
            .map(|c| c.volume)
            .collect::<Vec<_>>(),
    )
    .unwrap_or(0.0);
    if base <= 0.0 {
        0.0
    } else {
        recent / base
    }
}
