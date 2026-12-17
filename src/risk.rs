use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::domain::Position;
use crate::exchange::MarketData;

/// Pausa automática por riesgo. Se guarda para sobrevivir a reinicios.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoPause {
    pub kind: String,
    pub reason: String,
    pub at: DateTime<Utc>,
}

/// Instantánea de la cartera calculada por el agente de riesgo independiente.
/// Se usa para los límites de exposición, concentración y correlación antes de comprar.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PortfolioSnapshot {
    pub equity_quote: f64,
    pub cash_quote: f64,
    pub positions_value_quote: f64,
    pub total_exposure_quote: f64,
    pub exposure_by_base: BTreeMap<String, f64>,
    pub exposure_by_quote: BTreeMap<String, f64>,
    /// Cotización -> tasa a la moneda de valoración.
    pub fx_rates: BTreeMap<String, f64>,
    pub valuation_quote: String,
    /// `false` si alguna cotización con saldo o posición no tiene tipo de cambio válido.
    /// Una cartera incompleta no sirve para valorar ni para comprobar límites.
    #[serde(default)]
    pub valuation_complete: bool,
    /// Cotizaciones sin tipo de cambio; nunca se sustituyen por 1,0.
    #[serde(default)]
    pub missing_fx_quotes: Vec<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Estado persistente de riesgo y métricas base: capital inicial real, inicio de día,
/// pico de capital operativo, drawdown máximo y enfriamientos por símbolo.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RiskState {
    #[serde(default)]
    pub initial_capital: Option<f64>,
    #[serde(default)]
    pub day: Option<String>,
    #[serde(default)]
    pub day_start_trading_equity: Option<f64>,
    #[serde(default)]
    pub peak_trading_equity: Option<f64>,
    #[serde(default)]
    pub max_drawdown_pct: f64,
    #[serde(default)]
    pub cooldowns: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    pub auto_pause: Option<AutoPause>,
    /// Moneda de valoración en la que están expresados los importes de capital.
    #[serde(default)]
    pub valuation_quote: Option<String>,
    /// PnL realizado acumulado por cotización (sin depósitos ni retiradas).
    /// `None` en archivos antiguos para inicializarlo desde el histórico una sola vez.
    #[serde(default)]
    pub realized_pnl_by_quote: Option<BTreeMap<String, f64>>,
}

#[derive(Debug, Clone, Default)]
pub struct RiskObservation {
    pub drawdown_pct: f64,
    pub daily_loss_pct: f64,
    pub newly_paused: Option<AutoPause>,
}

#[derive(Clone)]
pub struct RiskHandle {
    inner: Arc<RwLock<RiskState>>,
    path: PathBuf,
    io_lock: Arc<Mutex<()>>,
    dirty: Arc<AtomicBool>,
    portfolio: Arc<RwLock<PortfolioSnapshot>>,
}

impl RiskHandle {
    pub fn load(path: PathBuf) -> Self {
        let mut state = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(raw) if !raw.trim().is_empty() => serde_json::from_str::<RiskState>(&raw)
                    .unwrap_or_else(|error| {
                        tracing::warn!(
                            "risk.json inválido ({}): {error}; se empieza de cero",
                            path.display()
                        );
                        RiskState::default()
                    }),
                Ok(_) => RiskState::default(),
                Err(error) => {
                    tracing::warn!(
                        "no se pudo leer {}: {error}; se empieza de cero",
                        path.display()
                    );
                    RiskState::default()
                }
            }
        } else {
            RiskState::default()
        };
        let now = Utc::now();
        state.cooldowns.retain(|_, until| *until > now);
        Self {
            inner: Arc::new(RwLock::new(state)),
            path,
            io_lock: Arc::new(Mutex::new(())),
            dirty: Arc::new(AtomicBool::new(false)),
            portfolio: Arc::new(RwLock::new(PortfolioSnapshot::default())),
        }
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(RwLock::new(RiskState::default())),
            path: PathBuf::new(),
            io_lock: Arc::new(Mutex::new(())),
            dirty: Arc::new(AtomicBool::new(false)),
            portfolio: Arc::new(RwLock::new(PortfolioSnapshot::default())),
        }
    }

    pub fn set_portfolio(&self, snapshot: PortfolioSnapshot) {
        *self
            .portfolio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
    }

    pub fn portfolio_snapshot(&self) -> PortfolioSnapshot {
        self.portfolio
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn snapshot(&self) -> RiskState {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Inicializa el PnL realizado por cotización solo si aún no estaba persistido.
    pub fn ensure_realized_pnl(&self, initial: BTreeMap<String, f64>) -> BTreeMap<String, f64> {
        let (result, changed) = {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = state.realized_pnl_by_quote.clone() {
                (existing, false)
            } else {
                let mut map = BTreeMap::new();
                for (quote, amount) in initial {
                    if amount.is_finite() {
                        map.insert(quote.to_uppercase(), amount);
                    }
                }
                state.realized_pnl_by_quote = Some(map.clone());
                (map, true)
            }
        };
        if changed {
            self.persist();
        }
        result
    }

    /// Suma PnL realizado de una operación cerrada o reducida en su cotización.
    pub fn add_realized_pnl(&self, quote: &str, amount: f64) {
        if !amount.is_finite() || amount == 0.0 {
            return;
        }
        let quote = quote.trim().to_uppercase();
        if quote.is_empty() {
            return;
        }
        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let map = state
                .realized_pnl_by_quote
                .get_or_insert_with(BTreeMap::new);
            *map.entry(quote).or_insert(0.0) += amount;
        }
        self.persist();
    }

    /// Fija el capital inicial real solo la primera vez y lo devuelve en arranques posteriores.
    pub fn ensure_initial_capital(&self, fallback: f64) -> f64 {
        let fallback = if fallback.is_finite() && fallback > 0.0 {
            fallback
        } else {
            0.0
        };
        let (value, changed) = {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.initial_capital.filter(|v| v.is_finite() && *v > 0.0) {
                Some(existing) => (existing, false),
                None => {
                    state.initial_capital = Some(fallback);
                    (fallback, true)
                }
            }
        };
        if changed {
            self.persist();
        }
        value
    }

    /// Convierte los importes de capital a una nueva moneda de valoración.
    /// `rate_old_to_new` es cuántas unidades de la nueva moneda vale una de la antigua.
    pub fn rebase_valuation(&self, new_valuation: &str, rate_old_to_new: f64) -> bool {
        let new_valuation = new_valuation.trim().to_uppercase();
        if new_valuation.is_empty() {
            return false;
        }
        let mut changed = false;
        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.valuation_quote.as_deref() {
                Some(old) if old.eq_ignore_ascii_case(&new_valuation) => {}
                Some(_) => {
                    if rate_old_to_new.is_finite() && rate_old_to_new > 0.0 {
                        if let Some(value) = state.initial_capital.as_mut() {
                            *value *= rate_old_to_new;
                        }
                        if let Some(value) = state.peak_trading_equity.as_mut() {
                            *value *= rate_old_to_new;
                        }
                        if let Some(value) = state.day_start_trading_equity.as_mut() {
                            *value *= rate_old_to_new;
                        }
                    }
                    state.valuation_quote = Some(new_valuation);
                    changed = true;
                }
                None => {
                    state.valuation_quote = Some(new_valuation);
                    changed = true;
                }
            }
        }
        if changed {
            self.persist();
        }
        changed
    }

    /// Convierte los importes de capital desde una moneda conocida a otra, aunque el estado
    /// aún no tuviera registrada la moneda antigua (migración de risk.json antiguos).
    pub fn rebase_valuation_from(
        &self,
        old_valuation: &str,
        new_valuation: &str,
        rate_old_to_new: f64,
    ) -> bool {
        let old_valuation = old_valuation.trim().to_uppercase();
        let new_valuation = new_valuation.trim().to_uppercase();
        if new_valuation.is_empty() || old_valuation.eq_ignore_ascii_case(&new_valuation) {
            return false;
        }
        let mut changed = false;
        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let already_new = state
                .valuation_quote
                .as_deref()
                .map(|value| value.eq_ignore_ascii_case(&new_valuation))
                .unwrap_or(false);
            if !already_new {
                if rate_old_to_new.is_finite() && rate_old_to_new > 0.0 {
                    if let Some(value) = state.initial_capital.as_mut() {
                        *value *= rate_old_to_new;
                    }
                    if let Some(value) = state.peak_trading_equity.as_mut() {
                        *value *= rate_old_to_new;
                    }
                    if let Some(value) = state.day_start_trading_equity.as_mut() {
                        *value *= rate_old_to_new;
                    }
                }
                state.valuation_quote = Some(new_valuation);
                changed = true;
            }
        }
        if changed {
            self.persist();
        }
        changed
    }

    /// Fija la moneda de valoración si aún no estaba registrada.
    pub fn ensure_valuation_quote(&self, valuation: &str) {
        let valuation = valuation.trim().to_uppercase();
        if valuation.is_empty() {
            return;
        }
        let changed = {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.valuation_quote.is_none() {
                state.valuation_quote = Some(valuation);
                true
            } else {
                false
            }
        };
        if changed {
            self.persist();
        }
    }

    /// Ajusta el capital inicial al capital realmente aportado en papel.
    /// El delta se traslada también al pico y al inicio del día para no falsear el drawdown.
    pub fn reconcile_initial_capital(&self, target: f64, valuation: &str) -> f64 {
        let valuation = valuation.trim().to_uppercase();
        let mut changed = false;
        let result = {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let old = state
                .initial_capital
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(0.0);
            let target = if target.is_finite() && target > 0.0 {
                target
            } else {
                old
            };
            if target > 0.0 {
                let delta = target - old;
                if (delta).abs() > 1e-9 || state.initial_capital != Some(target) {
                    state.initial_capital = Some(target);
                    if delta.abs() > 1e-9 {
                        if let Some(value) = state.peak_trading_equity.as_mut() {
                            *value = (*value + delta).max(0.0);
                        }
                        if let Some(value) = state.day_start_trading_equity.as_mut() {
                            *value = (*value + delta).max(0.0);
                        }
                    }
                    changed = true;
                }
            }
            if !valuation.is_empty() && state.valuation_quote.as_deref() != Some(valuation.as_str())
            {
                state.valuation_quote = Some(valuation);
                changed = true;
            }
            target
        };
        if changed {
            self.persist();
        }
        result
    }

    /// Reinicia el estado de riesgo para una cuenta de papel con capital `amount`.
    pub fn reset_account(&self, amount: f64, valuation: &str) {
        if !amount.is_finite() || amount <= 0.0 {
            return;
        }
        let valuation = valuation.trim().to_uppercase();
        let today = Utc::now().format("%Y-%m-%d").to_string();
        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *state = RiskState {
                initial_capital: Some(amount),
                day: Some(today),
                day_start_trading_equity: Some(amount),
                peak_trading_equity: Some(amount),
                max_drawdown_pct: 0.0,
                cooldowns: BTreeMap::new(),
                auto_pause: None,
                valuation_quote: if valuation.is_empty() {
                    None
                } else {
                    Some(valuation)
                },
                realized_pnl_by_quote: Some(BTreeMap::new()),
            };
        }
        self.persist();
    }

    pub fn cooldown_until(&self, symbol: &str) -> Option<DateTime<Utc>> {
        let key = symbol.to_uppercase();
        let state = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .cooldowns
            .get(&key)
            .copied()
            .filter(|until| *until > Utc::now())
    }

    pub fn active_cooldowns(&self) -> BTreeMap<String, DateTime<Utc>> {
        let now = Utc::now();
        self.snapshot()
            .cooldowns
            .into_iter()
            .filter(|(_, until)| *until > now)
            .collect()
    }

    pub fn record_stop_loss(&self, symbol: &str, minutes: u32) -> Option<DateTime<Utc>> {
        if minutes == 0 {
            return None;
        }
        let now = Utc::now();
        let until = now + chrono::Duration::minutes(minutes as i64);
        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.cooldowns.retain(|_, expiry| *expiry > now);
            state.cooldowns.insert(symbol.to_uppercase(), until);
        }
        self.persist();
        Some(until)
    }

    pub fn buy_block_reason(&self) -> Option<String> {
        self.snapshot().auto_pause.map(|pause| pause.reason)
    }

    pub fn clear_auto_pause(&self) {
        let changed = {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.auto_pause.take().is_some()
        };
        if changed {
            self.persist();
        }
    }

    /// Bloqueo de emergencia: no se deshace solo al recuperarse el capital; requiere
    /// reanudación manual desde el panel.
    pub fn engage_emergency(&self, reason: &str) -> AutoPause {
        let pause = AutoPause {
            kind: "emergency".to_string(),
            reason: reason.to_string(),
            at: Utc::now(),
        };
        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.auto_pause = Some(pause.clone());
        }
        self.persist();
        pause
    }

    /// Actualiza la curva operativa (sin depósitos ni retiradas) y decide si hay que pausar.
    pub fn observe_equity(
        &self,
        trading_equity: f64,
        max_daily_loss_pct: f64,
        max_drawdown_pct: f64,
        now: DateTime<Utc>,
    ) -> RiskObservation {
        if !trading_equity.is_finite() {
            return RiskObservation::default();
        }
        let today = now.format("%Y-%m-%d").to_string();
        let mut critical = false;
        let mut dirty = false;
        let mut observation = RiskObservation::default();

        {
            let mut state = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state
                .initial_capital
                .filter(|v| v.is_finite() && *v > 0.0)
                .is_none()
            {
                state.initial_capital = Some(trading_equity.max(0.0));
                critical = true;
            }
            let initial = state.initial_capital.unwrap_or(trading_equity).max(0.0);
            if state.day.as_deref() != Some(today.as_str())
                || state.day_start_trading_equity.is_none()
            {
                state.day = Some(today);
                state.day_start_trading_equity = Some(trading_equity);
                critical = true;
            }
            let previous_peak = state
                .peak_trading_equity
                .filter(|v| v.is_finite())
                .unwrap_or(initial);
            let peak = previous_peak.max(initial).max(trading_equity);
            if state.peak_trading_equity != Some(peak) {
                state.peak_trading_equity = Some(peak);
                dirty = true;
            }
            let drawdown_pct = if peak > 0.0 {
                ((peak - trading_equity).max(0.0) / peak * 100.0).max(0.0)
            } else {
                0.0
            };
            if drawdown_pct > state.max_drawdown_pct + 1e-12 {
                state.max_drawdown_pct = drawdown_pct;
                dirty = true;
            }
            let day_start = state.day_start_trading_equity.unwrap_or(trading_equity);
            let daily_loss_pct = if day_start > 0.0 {
                ((day_start - trading_equity).max(0.0) / day_start * 100.0).max(0.0)
            } else {
                0.0
            };

            let trigger = if max_drawdown_pct > 0.0 && drawdown_pct > max_drawdown_pct {
                Some((
                    "drawdown",
                    format!(
                        "drawdown actual {drawdown_pct:.2}% supera el máximo {max_drawdown_pct:.2}%"
                    ),
                ))
            } else if max_daily_loss_pct > 0.0 && daily_loss_pct > max_daily_loss_pct {
                Some((
                    "daily_loss",
                    format!(
                        "pérdida diaria {daily_loss_pct:.2}% supera el máximo {max_daily_loss_pct:.2}%"
                    ),
                ))
            } else {
                None
            };

            match trigger {
                Some((kind, reason)) => {
                    let emergency = state
                        .auto_pause
                        .as_ref()
                        .is_some_and(|pause| pause.kind == "emergency");
                    if !emergency {
                        let notify = state
                            .auto_pause
                            .as_ref()
                            .is_none_or(|pause| pause.kind != kind);
                        if notify {
                            let pause = AutoPause {
                                kind: kind.to_string(),
                                reason,
                                at: now,
                            };
                            state.auto_pause = Some(pause.clone());
                            observation.newly_paused = Some(pause);
                            critical = true;
                        } else if let Some(pause) = state.auto_pause.as_mut() {
                            if pause.reason != reason {
                                pause.reason = reason;
                                dirty = true;
                            }
                        }
                    }
                }
                None => {
                    let removable = state
                        .auto_pause
                        .as_ref()
                        .is_some_and(|pause| pause.kind != "emergency");
                    if removable && state.auto_pause.take().is_some() {
                        critical = true;
                    }
                }
            }
            observation.drawdown_pct = drawdown_pct;
            observation.daily_loss_pct = daily_loss_pct;
        }

        if critical || dirty {
            self.dirty.store(true, Ordering::SeqCst);
        }
        if critical {
            self.persist();
        }
        observation
    }

    pub fn checkpoint(&self) {
        if self.dirty.load(Ordering::SeqCst) {
            self.persist();
        }
    }

    fn persist(&self) {
        if self.path.as_os_str().is_empty() {
            self.dirty.store(false, Ordering::SeqCst);
            return;
        }
        let Ok(_guard) = self.io_lock.lock() else {
            return;
        };
        self.dirty.store(false, Ordering::SeqCst);
        let state = self.snapshot();
        match save_state(&self.path, &state) {
            Ok(()) => {}
            Err(error) => {
                self.dirty.store(true, Ordering::SeqCst);
                tracing::warn!("no se pudo guardar {}: {error}", self.path.display());
            }
        }
    }
}

/// Comprueba los límites de cartera antes de abrir una compra. Devuelve el motivo del
/// rechazo o `None` si la operación cabe en los límites configurados.
pub fn portfolio_limit_violation(
    cfg: &Config,
    snapshot: &PortfolioSnapshot,
    base_asset: &str,
    quote_asset: &str,
    notional_quote: f64,
) -> Option<String> {
    if snapshot.updated_at.is_none()
        || !snapshot.valuation_complete
        || !snapshot.equity_quote.is_finite()
        || snapshot.equity_quote <= 0.0
    {
        let reason = if !snapshot.missing_fx_quotes.is_empty() {
            format!(
                "no se pudo verificar la cartera: falta el tipo de cambio de {} a {}",
                snapshot.missing_fx_quotes.join(", "),
                snapshot.valuation_quote
            )
        } else if snapshot.updated_at.is_some() && !snapshot.valuation_complete {
            "no se pudo verificar la cartera: la cartera no se puede valorar".to_string()
        } else {
            "no se pudo verificar la cartera: snapshot de cartera no disponible".to_string()
        };
        return Some(reason);
    }
    if !notional_quote.is_finite() || notional_quote <= 0.0 {
        return None;
    }
    let equity = snapshot.equity_quote;
    let quote_upper = quote_asset.to_uppercase();
    let rate = if quote_upper.eq_ignore_ascii_case(&snapshot.valuation_quote)
        || snapshot.valuation_quote.is_empty()
    {
        1.0
    } else {
        match snapshot
            .fx_rates
            .get(&quote_upper)
            .copied()
            .filter(|rate| rate.is_finite() && *rate > 0.0)
        {
            Some(rate) => rate,
            None => {
                return Some(format!(
                    "no se pudo verificar la cartera: falta el tipo de cambio de {quote_upper} a {}",
                    snapshot.valuation_quote
                ));
            }
        }
    };
    let notional = notional_quote * rate;
    if !notional.is_finite() || notional <= 0.0 {
        return None;
    }
    let tolerance = equity * 1e-9;
    let limit_value = |pct: f64| equity * pct / 100.0;

    if cfg.max_portfolio_exposure_pct > 0.0 {
        let after = snapshot.total_exposure_quote + notional;
        if after > limit_value(cfg.max_portfolio_exposure_pct) + tolerance {
            return Some(format!(
                "exposición total {:.2} % superaría el máximo {:.2} %",
                after / equity * 100.0,
                cfg.max_portfolio_exposure_pct
            ));
        }
    }
    let base_upper = base_asset.to_uppercase();
    if cfg.max_base_concentration_pct > 0.0 {
        let current = snapshot
            .exposure_by_base
            .get(&base_upper)
            .copied()
            .unwrap_or(0.0);
        let after = current + notional;
        if after > limit_value(cfg.max_base_concentration_pct) + tolerance {
            return Some(format!(
                "concentración en {base_upper} {:.2} % superaría el máximo {:.2} %",
                after / equity * 100.0,
                cfg.max_base_concentration_pct
            ));
        }
    }
    if cfg.max_quote_concentration_pct > 0.0 {
        let current = snapshot
            .exposure_by_quote
            .get(&quote_upper)
            .copied()
            .unwrap_or(0.0);
        let after = current + notional;
        if after > limit_value(cfg.max_quote_concentration_pct) + tolerance {
            return Some(format!(
                "concentración en cotización {quote_upper} {:.2} % superaría el máximo {:.2} %",
                after / equity * 100.0,
                cfg.max_quote_concentration_pct
            ));
        }
    }
    None
}

/// Correlación de Pearson entre dos series de rentabilidades, alineadas por el final.
pub fn pearson_correlation(a: &[f64], b: &[f64]) -> Option<f64> {
    let len = a.len().min(b.len());
    if len < 3 {
        return None;
    }
    let a = &a[a.len() - len..];
    let b = &b[b.len() - len..];
    let mean_a = a.iter().sum::<f64>() / len as f64;
    let mean_b = b.iter().sum::<f64>() / len as f64;
    let mut cov = 0.0;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    for (x, y) in a.iter().zip(b.iter()) {
        let dx = x - mean_a;
        let dy = y - mean_b;
        cov += dx * dy;
        var_a += dx * dx;
        var_b += dy * dy;
    }
    let denom = (var_a * var_b).sqrt();
    if !denom.is_finite() || denom <= 1e-18 {
        return None;
    }
    let corr = cov / denom;
    corr.is_finite().then_some(corr)
}

async fn price_returns(
    market: &std::sync::Arc<dyn MarketData>,
    symbol: &str,
    interval: &str,
) -> Result<Vec<f64>, String> {
    let candles = market
        .klines(symbol, interval, 60)
        .await
        .map_err(|error| error.to_string())?;
    let closes: Vec<f64> = candles
        .iter()
        .map(|candle| candle.close)
        .filter(|close| close.is_finite() && *close > 0.0)
        .collect();
    Ok(closes
        .windows(2)
        .filter_map(|pair| {
            let ret = pair[1] / pair[0] - 1.0;
            ret.is_finite().then_some(ret)
        })
        .collect())
}

/// Rechaza una compra si su correlación de rentabilidades con alguna posición abierta
/// supera `cfg.max_correlation`. Necesita al menos 20 rentabilidades comunes.
pub async fn correlation_rejection(
    market: &std::sync::Arc<dyn MarketData>,
    cfg: &Config,
    positions: &[Position],
    candidate_symbol: &str,
    _candidate_quote: &str,
) -> Option<String> {
    if cfg.max_correlation <= 0.0 || positions.is_empty() {
        return None;
    }
    let candidate_returns =
        match price_returns(market, candidate_symbol, &cfg.analysis_interval).await {
            Ok(returns) => returns,
            Err(error) => {
                return Some(format!(
                    "no se pudo comprobar la correlación de {candidate_symbol}: {error}"
                ))
            }
        };
    if candidate_returns.len() < 20 {
        return Some(format!(
            "no se pudo comprobar la correlación de {candidate_symbol}: solo {} retornos disponibles (mínimo 20)",
            candidate_returns.len()
        ));
    }
    for position in positions {
        if position.symbol.eq_ignore_ascii_case(candidate_symbol) {
            continue;
        }
        let other_returns =
            match price_returns(market, &position.symbol, &cfg.analysis_interval).await {
                Ok(returns) => returns,
                Err(error) => {
                    return Some(format!(
                        "no se pudo comprobar la correlación con {}: {error}",
                        position.symbol
                    ))
                }
            };
        if other_returns.len() < 20 {
            return Some(format!(
                "no se pudo comprobar la correlación con {}: solo {} retornos disponibles (mínimo 20)",
                position.symbol,
                other_returns.len()
            ));
        }
        let Some(corr) = pearson_correlation(&candidate_returns, &other_returns) else {
            return Some(format!(
                "no se pudo calcular la correlación con {}: serie sin variación suficiente",
                position.symbol
            ));
        };
        if corr > cfg.max_correlation {
            return Some(format!(
                "correlación {:.2} con {} supera el máximo {:.2}",
                corr, position.symbol, cfg.max_correlation
            ));
        }
    }
    None
}

fn save_state(path: &Path, state: &RiskState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("no se pudo crear {}: {error}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(state).map_err(|error| error.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|error| format!("no se pudo escribir {}: {error}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|error| format!("no se pudo reemplazar {}: {error}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> PathBuf {
        std::env::temp_dir().join(format!("pulso-risk-{}/risk.json", uuid::Uuid::new_v4()))
    }

    #[test]
    fn initial_capital_persists_across_loads() {
        let path = temp_path();
        let first = RiskHandle::load(path.clone());
        assert_eq!(first.ensure_initial_capital(1000.0), 1000.0);
        let second = RiskHandle::load(path.clone());
        assert_eq!(second.ensure_initial_capital(9999.0), 1000.0);
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn legacy_risk_state_rebases_known_old_valuation() {
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        risk.observe_equity(1100.0, 5.0, 10.0, Utc::now());
        assert!(risk.rebase_valuation_from("USDC", "EUR", 1.0 / 1.08));
        let state = risk.snapshot();
        assert_eq!(state.valuation_quote.as_deref(), Some("EUR"));
        assert!((state.initial_capital.unwrap_or(0.0) - 1000.0 / 1.08).abs() < 1e-9);
        assert!((state.peak_trading_equity.unwrap_or(0.0) - 1100.0 / 1.08).abs() < 1e-9);
        assert!((state.day_start_trading_equity.unwrap_or(0.0) - 1100.0 / 1.08).abs() < 1e-9);
    }

    #[test]
    fn stop_loss_cooldown_is_recorded_and_zero_disables_it() {
        let risk = RiskHandle::in_memory();
        assert!(risk.cooldown_until("ADA-USDC").is_none());
        let until = risk.record_stop_loss("ada-usdc", 60).expect("cooldown");
        assert!(until > Utc::now());
        assert!(risk.cooldown_until("ADA-USDC").is_some());
        assert!(risk.record_stop_loss("SOL-USDC", 0).is_none());
        assert!(risk.cooldown_until("SOL-USDC").is_none());
    }

    #[test]
    fn daily_loss_triggers_pause_once_and_clears_on_recovery() {
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        let now = Utc::now();
        let ok = risk.observe_equity(1000.0, 3.0, 10.0, now);
        assert!(ok.newly_paused.is_none());
        let lost = risk.observe_equity(960.0, 3.0, 10.0, now);
        let pause = lost.newly_paused.expect("debe pausar por pérdida diaria");
        assert_eq!(pause.kind, "daily_loss");
        assert!(lost.daily_loss_pct > 3.9);
        let repeated = risk.observe_equity(960.0, 3.0, 10.0, now);
        assert!(repeated.newly_paused.is_none(), "no debe repetir el aviso");
        assert!(risk.buy_block_reason().is_some());
        let recovered = risk.observe_equity(1000.0, 3.0, 10.0, now);
        assert!(recovered.newly_paused.is_none());
        assert!(risk.buy_block_reason().is_none());
    }

    #[test]
    fn drawdown_is_measured_from_initial_capital_and_peak() {
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        let now = Utc::now();
        let loss = risk.observe_equity(950.0, 0.0, 4.0, now);
        let pause = loss.newly_paused.expect("debe pausar por drawdown");
        assert_eq!(pause.kind, "drawdown");
        assert!(loss.drawdown_pct > 4.9);
        assert!(risk.snapshot().max_drawdown_pct >= loss.drawdown_pct);

        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        risk.observe_equity(1100.0, 0.0, 10.0, now);
        let drop = risk.observe_equity(990.0, 0.0, 10.0, now);
        assert!(
            drop.newly_paused.is_none(),
            "caída de 10.0% desde 1100 no supera el máximo"
        );
        let deeper = risk.observe_equity(980.0, 0.0, 10.0, now);
        assert_eq!(deeper.newly_paused.expect("drawdown").kind, "drawdown");
    }

    #[test]
    fn emergency_pause_is_not_cleared_automatically_by_equity_recovery() {
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        let now = Utc::now();
        risk.observe_equity(1000.0, 3.0, 10.0, now);
        let pause = risk.engage_emergency("botón de emergencia");
        assert_eq!(pause.kind, "emergency");
        assert!(risk.buy_block_reason().is_some());
        let obs = risk.observe_equity(1000.0, 3.0, 10.0, now);
        assert!(obs.newly_paused.is_none());
        assert!(
            risk.buy_block_reason().is_some(),
            "la emergencia no debe caducar sola"
        );
        risk.clear_auto_pause();
        assert!(risk.buy_block_reason().is_none());
    }

    #[test]
    fn portfolio_limits_reject_missing_fx_rate_instead_of_treating_it_as_one() {
        let cfg = Config::default();
        let snapshot = PortfolioSnapshot {
            equity_quote: 1000.0,
            cash_quote: 1000.0,
            positions_value_quote: 0.0,
            total_exposure_quote: 0.0,
            exposure_by_base: BTreeMap::new(),
            exposure_by_quote: BTreeMap::new(),
            fx_rates: BTreeMap::new(),
            valuation_quote: "EUR".to_string(),
            valuation_complete: false,
            missing_fx_quotes: vec!["USDC".to_string()],
            updated_at: Some(Utc::now()),
        };
        let rejection = portfolio_limit_violation(&cfg, &snapshot, "ETH", "USDC", 100.0)
            .expect("sin tipo de cambio debe rechazar");
        assert!(rejection.contains("tipo de cambio"), "{rejection}");
    }

    #[test]
    fn portfolio_limits_reject_exposure_base_and_quote_concentration() {
        let cfg = Config::default();
        let snapshot = PortfolioSnapshot {
            equity_quote: 1000.0,
            cash_quote: 500.0,
            positions_value_quote: 500.0,
            total_exposure_quote: 500.0,
            exposure_by_base: BTreeMap::from([("BTC".to_string(), 450.0)]),
            exposure_by_quote: BTreeMap::from([("USDC".to_string(), 500.0)]),
            fx_rates: BTreeMap::from([("USDC".to_string(), 1.0), ("EUR".to_string(), 1.08)]),
            valuation_quote: "USDC".to_string(),
            valuation_complete: true,
            missing_fx_quotes: Vec::new(),
            updated_at: Some(Utc::now()),
        };
        // Exposición total: 500 + 350 = 850 > 80 % de 1000.
        let rejection = portfolio_limit_violation(&cfg, &snapshot, "ETH", "USDC", 350.0)
            .expect("debe rechazar por exposición total");
        assert!(rejection.contains("exposición total"), "{rejection}");
        // Base: BTC 450 + 100 = 550 > 40 % de 1000 (con 100 cabría en total y cotización).
        let rejection = portfolio_limit_violation(&cfg, &snapshot, "BTC", "EUR", 100.0)
            .expect("debe rechazar por concentración de BTC");
        assert!(rejection.contains("concentración en BTC"), "{rejection}");
        // Cotización: USDC 500 + 350 = 850; con límite de cotización 75 % debe rechazar.
        let mut tight_quote = cfg.clone();
        tight_quote.max_quote_concentration_pct = 75.0;
        let rejection = portfolio_limit_violation(&tight_quote, &snapshot, "ETH", "USDC", 300.0)
            .expect("debe rechazar por concentración de cotización");
        assert!(rejection.contains("cotización USDC"), "{rejection}");
        // Una compra pequeña que cabe en todos los límites se acepta.
        assert!(portfolio_limit_violation(&cfg, &snapshot, "ETH", "USDC", 100.0).is_none());
        // Sin snapshot de cartera no se puede verificar: se rechaza la compra.
        let empty = PortfolioSnapshot::default();
        let rejection = portfolio_limit_violation(&cfg, &empty, "ETH", "USDC", 100.0)
            .expect("debe rechazar sin snapshot");
        assert!(rejection.contains("snapshot"), "{rejection}");
    }

    struct EmptyKlinesMarket;

    #[async_trait::async_trait]
    impl MarketData for EmptyKlinesMarket {
        async fn exchange_info(
            &self,
        ) -> Result<crate::exchange::ExchangeInfo, crate::exchange::ExchangeError> {
            Ok(Default::default())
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
            _symbols: &[String],
        ) -> Result<std::collections::HashMap<String, f64>, crate::exchange::ExchangeError>
        {
            Ok(Default::default())
        }
        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<crate::exchange::OrderBook, crate::exchange::ExchangeError> {
            Ok(crate::exchange::OrderBook {
                bids: Vec::new(),
                asks: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn correlation_rejects_when_returns_cannot_be_verified() {
        let market: std::sync::Arc<dyn MarketData> = std::sync::Arc::new(EmptyKlinesMarket);
        let cfg = Config::default();
        let opened = Utc::now();
        let position = Position {
            id: "pos-1".to_string(),
            symbol: "ETH-USDC".to_string(),
            base_asset: "ETH".to_string(),
            quantity: 1.0,
            entry_price: 100.0,
            initial_stop_loss: 95.0,
            stop_loss: 95.0,
            take_profit: 110.0,
            highest_price: 100.0,
            stop_loss_pct: 5.0,
            take_profit_pct: 10.0,
            trailing_stop_pct: 2.0,
            breakeven_at_r: 1.0,
            opened_at: opened,
            score: 70.0,
            entry_order_id: "o-1".to_string(),
            entry_client_order_id: "c-1".to_string(),
            quote_invested: 100.05,
            reasons: vec![],
            entry_fee_quote: 0.05,
            entry_slippage_pct: 0.0,
            entry_spread_pct: 0.0,
            entry_reference_price: 100.0,
            protection_order_id: None,
            protection_price: None,
        };
        let rejection = correlation_rejection(&market, &cfg, &[position], "BTC-USDC", "USDC")
            .await
            .expect("debe rechazar sin datos de correlación");
        assert!(rejection.contains("correlación"), "{rejection}");
    }

    #[test]
    fn pearson_correlation_detects_identical_and_inverse_series() {
        let a = [0.01, -0.02, 0.03, 0.01, -0.01, 0.02];
        let same = pearson_correlation(&a, &a).expect("correlación");
        assert!((same - 1.0).abs() < 1e-9);
        let inverse: Vec<f64> = a.iter().map(|value| -value).collect();
        let inv = pearson_correlation(&a, &inverse).expect("correlación inversa");
        assert!((inv + 1.0).abs() < 1e-9);
        assert!(pearson_correlation(&a, &[0.0, 0.0, 0.0]).is_none());
    }

    #[test]
    fn day_baseline_resets_on_new_day_without_resetting_capital() {
        let risk = RiskHandle::in_memory();
        risk.ensure_initial_capital(1000.0);
        let day1 = Utc::now();
        risk.observe_equity(1000.0, 0.0, 0.0, day1);
        risk.observe_equity(980.0, 0.0, 0.0, day1);
        assert_eq!(risk.snapshot().day_start_trading_equity, Some(1000.0));
        let day2 = day1 + chrono::Duration::days(1);
        risk.observe_equity(980.0, 0.0, 0.0, day2);
        assert_eq!(risk.snapshot().day_start_trading_equity, Some(980.0));
        assert_eq!(risk.snapshot().initial_capital, Some(1000.0));
    }
}
