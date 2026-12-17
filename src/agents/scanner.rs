use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};

use crate::config::{Config, SharedConfig};
use crate::control::BotControl;
use crate::domain::{Ticker24h, TickerCandidate};
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::{ExchangeError, ExchangeInfo, MarketData, SymbolRules};

/// Tras un fallo de red se reintenta antes que esperar el intervalo completo de escaneo.
const SCAN_ERROR_RETRY_SECS: u64 = 15;

/// Agente 1: busca monedas con volumen y liquidez suficientes y las envía al analizador.
pub struct ScannerAgent {
    cfg: SharedConfig,
    market: Arc<dyn MarketData>,
    rules: Arc<ExchangeInfo>,
    bus: EventBus,
    control: BotControl,
}

impl ScannerAgent {
    pub fn new(
        cfg: SharedConfig,
        market: Arc<dyn MarketData>,
        rules: Arc<ExchangeInfo>,
        bus: EventBus,
        control: BotControl,
    ) -> Self {
        Self {
            cfg,
            market,
            rules,
            bus,
            control,
        }
    }

    pub async fn run(
        self,
        tx: mpsc::Sender<Vec<TickerCandidate>>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let mut ticker_clock = tokio::time::interval(Duration::from_secs(1));
        ticker_clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut next_scan: Option<Instant> = None;
        let mut seen_resume_seq = self.control.resume_seq();

        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = ticker_clock.tick() => {
                    if self.control.is_paused() {
                        continue;
                    }
                    // Al reanudar se fuerza un escaneo inmediato aunque el intervalo no haya vencido.
                    let resume_seq = self.control.resume_seq();
                    if resume_seq != seen_resume_seq {
                        seen_resume_seq = resume_seq;
                        next_scan = None;
                    }
                    let cfg = self.cfg.read().await.clone();
                    let due = next_scan.is_none_or(|at| Instant::now() >= at);
                    if !due {
                        continue;
                    }
                    // Durante un bloqueo de API no se pide nada; al expirar se escanea de inmediato.
                    if self.market.rate_limit_remaining().is_some() {
                        continue;
                    }
                    match self.scan(&cfg).await {
                        Ok(candidates) => {
                            next_scan = Some(
                                Instant::now() + Duration::from_secs(cfg.scan_interval_secs),
                            );
                            if tx.send(candidates).await.is_err() {
                                if !*shutdown.borrow() {
                                    self.bus.emit(
                                        Agent::Scanner,
                                        EventLevel::Error,
                                        Event::AgentError {
                                            context: "scanner: enviar candidatos".to_string(),
                                            error: "el canal hacia el analizador está cerrado".to_string(),
                                        },
                                    );
                                }
                                break;
                            }
                        }
                        Err(error) => {
                            next_scan = Some(
                                Instant::now()
                                    + Duration::from_secs(
                                        cfg.scan_interval_secs.min(SCAN_ERROR_RETRY_SECS),
                                    ),
                            );
                            self.bus.emit(
                                Agent::Scanner,
                                EventLevel::Error,
                                Event::ScanFailed {
                                    error: error.to_string(),
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    async fn scan(&self, cfg: &Config) -> Result<Vec<TickerCandidate>, ExchangeError> {
        let tickers = self.market.tickers_24h().await?;
        let tickers_received = tickers.len();
        let mut ranked: Vec<TickerCandidate> = Vec::new();

        for ticker in tickers {
            if let Some(candidate) = self.to_candidate(cfg, ticker) {
                ranked.push(candidate);
            }
        }

        let eligible = ranked.len();
        ranked.sort_by(|a, b| {
            b.rank_score
                .partial_cmp(&a.rank_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    b.quote_volume_24h
                        .partial_cmp(&a.quote_volume_24h)
                        .unwrap_or(Ordering::Equal)
                })
                .then_with(|| {
                    a.spread_pct
                        .partial_cmp(&b.spread_pct)
                        .unwrap_or(Ordering::Equal)
                })
                .then_with(|| a.symbol.cmp(&b.symbol))
        });
        ranked.truncate(cfg.max_candidates);

        let symbols: Vec<String> = ranked.iter().map(|c| c.symbol.clone()).collect();
        self.bus.emit(
            Agent::Scanner,
            EventLevel::Info,
            Event::ScanCompleted {
                tickers_received,
                eligible,
                candidates: ranked.len(),
                symbols,
            },
        );
        for candidate in &ranked {
            self.bus.emit(
                Agent::Scanner,
                EventLevel::Info,
                Event::CandidateSelected {
                    symbol: candidate.symbol.clone(),
                    base_asset: candidate.base_asset.clone(),
                    price: candidate.last_price,
                    change_24h_pct: candidate.price_change_24h_pct,
                    quote_volume_24h: candidate.quote_volume_24h,
                    base_volume_24h: candidate.base_volume_24h,
                    high_24h: candidate.high_24h,
                    low_24h: candidate.low_24h,
                    bid: candidate.bid,
                    ask: candidate.ask,
                    spread_pct: candidate.spread_pct,
                    rank_score: candidate.rank_score,
                },
            );
        }

        Ok(ranked)
    }

    fn to_candidate(&self, cfg: &Config, ticker: Ticker24h) -> Option<TickerCandidate> {
        let rule = self.rules.get(&ticker.symbol)?;
        build_candidate(cfg, rule, ticker)
    }
}

fn build_candidate(cfg: &Config, rule: &SymbolRules, ticker: Ticker24h) -> Option<TickerCandidate> {
    if !rule.is_trading() || !cfg.is_market_enabled(rule) {
        return None;
    }
    if !is_clean_symbol(&rule.symbol) || !is_clean_asset(&rule.base_asset) {
        return None;
    }
    if ticker.symbol != rule.symbol {
        return None;
    }
    if !ticker.last_price.is_finite()
        || ticker.last_price <= 0.0
        || !ticker.quote_volume.is_finite()
        || ticker.quote_volume < 0.0
        || !ticker.base_volume.is_finite()
        || ticker.base_volume < 0.0
        || !ticker.price_change_percent.is_finite()
        || !ticker.high_price.is_finite()
        || ticker.high_price < 0.0
        || !ticker.low_price.is_finite()
        || ticker.low_price < 0.0
    {
        return None;
    }
    if ticker.quote_volume < cfg.min_quote_volume {
        return None;
    }
    // Sin bid/ask válidos no se puede medir el coste de entrar; no se acepta como spread 0.
    if !ticker.bid.is_finite()
        || !ticker.ask.is_finite()
        || ticker.bid <= 0.0
        || ticker.ask <= 0.0
        || ticker.ask < ticker.bid
    {
        return None;
    }
    let mid = (ticker.bid + ticker.ask) / 2.0;
    if !mid.is_finite() || mid <= 0.0 {
        return None;
    }
    let spread_pct = (ticker.ask - ticker.bid) / mid * 100.0;
    if !spread_pct.is_finite() || spread_pct < 0.0 {
        return None;
    }

    // Ranking de liquidez: volumen 24 h (60 %) y calidad del spread actual (40 %).
    // El cambio de precio de 24 h se conserva como dato informativo, pero no puntúa.
    let rank_score = liquidity_rank_score(ticker.quote_volume, cfg.min_quote_volume, spread_pct);

    Some(TickerCandidate {
        symbol: ticker.symbol,
        base_asset: rule.base_asset.clone(),
        last_price: ticker.last_price,
        price_change_24h_pct: ticker.price_change_percent,
        quote_volume_24h: ticker.quote_volume,
        base_volume_24h: ticker.base_volume,
        high_24h: ticker.high_price,
        low_24h: ticker.low_price,
        bid: ticker.bid,
        ask: ticker.ask,
        spread_pct,
        rank_score,
    })
}

fn liquidity_rank_score(quote_volume: f64, min_quote_volume: f64, spread_pct: f64) -> f64 {
    let volume_component = if min_quote_volume > 0.0 {
        ((quote_volume / min_quote_volume).max(1.0).log10() / 2.0).clamp(0.0, 1.0)
    } else {
        0.5
    };
    // Spread 0 % puntúa 1; spread ≥ 1 % puntúa 0. Es una medida de coste inmediato.
    let spread_component = (1.0 - spread_pct).clamp(0.0, 1.0);
    0.60 * volume_component + 0.40 * spread_component
}

fn is_clean_asset(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn is_clean_symbol(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> SymbolRules {
        SymbolRules {
            symbol: "ADA-USDC".to_string(),
            base_asset: "ADA".to_string(),
            quote_asset: "USDC".to_string(),
            status: "TRADING".to_string(),
            tick_size: "0.00001".to_string(),
            step_size: "0.00000001".to_string(),
            min_qty: 1.0,
            max_qty: 1_000_000.0,
            min_notional: 5.0,
            max_notional: None,
        }
    }

    fn ticker(change_24h: f64) -> Ticker24h {
        Ticker24h {
            symbol: "ADA-USDC".to_string(),
            last_price: 0.12,
            price_change_percent: change_24h,
            quote_volume: 20_000.0,
            high_price: 0.13,
            low_price: 0.11,
            base_volume: 166_666.67,
            bid: 0.11995,
            ask: 0.12005,
        }
    }

    fn enabled_cfg() -> Config {
        let mut cfg = Config::default();
        cfg.exchange_markets.quotes.insert(
            "USDC".to_string(),
            crate::config::QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        cfg.quote_assets = vec!["USDC".to_string()];
        cfg
    }

    #[test]
    fn candidate_rank_does_not_depend_on_24h_change() {
        let cfg = enabled_cfg();
        let rule = rules();
        let up = build_candidate(&cfg, &rule, ticker(25.0)).expect("candidato válido");
        let down = build_candidate(&cfg, &rule, ticker(-25.0)).expect("candidato válido");
        assert!((up.rank_score - down.rank_score).abs() < 1e-12);
        assert_eq!(up.spread_pct, down.spread_pct);
        assert_eq!(up.price_change_24h_pct, 25.0);
        assert_eq!(down.price_change_24h_pct, -25.0);
    }

    #[test]
    fn candidate_rejects_missing_or_crossed_quotes() {
        let cfg = enabled_cfg();
        let rule = rules();
        let mut no_bid = ticker(-1.0);
        no_bid.bid = 0.0;
        assert!(build_candidate(&cfg, &rule, no_bid).is_none());

        let mut crossed = ticker(-1.0);
        crossed.bid = 0.1201;
        crossed.ask = 0.1200;
        assert!(build_candidate(&cfg, &rule, crossed).is_none());

        let mut zero_ask = ticker(-1.0);
        zero_ask.ask = 0.0;
        assert!(build_candidate(&cfg, &rule, zero_ask).is_none());
    }

    #[test]
    fn liquidity_rank_rewards_volume_and_tight_spread() {
        let base = liquidity_rank_score(20_000.0, 10_000.0, 0.10);
        let more_volume = liquidity_rank_score(100_000.0, 10_000.0, 0.10);
        let wider_spread = liquidity_rank_score(20_000.0, 10_000.0, 0.80);
        assert!(more_volume > base);
        assert!(base > wider_spread);
        assert!((liquidity_rank_score(10_000.0, 10_000.0, 1.0) - 0.0).abs() < 1e-12);
    }
}
