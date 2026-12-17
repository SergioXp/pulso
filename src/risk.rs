use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Pausa automática por riesgo. Se guarda para sobrevivir a reinicios.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoPause {
    pub kind: String,
    pub reason: String,
    pub at: DateTime<Utc>,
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
        }
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(RwLock::new(RiskState::default())),
            path: PathBuf::new(),
            io_lock: Arc::new(Mutex::new(())),
            dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> RiskState {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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
                None => {
                    if state.auto_pause.take().is_some() {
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
