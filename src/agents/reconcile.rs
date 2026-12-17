use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::watch;

use crate::config::{Config, SharedConfig};
use crate::domain::Position;
use crate::events::{Agent, Event, EventBus, EventLevel};
use crate::exchange::{AssetBalance, Broker, ExchangeError, ExchangeInfo, OpenOrder, SymbolRules};
use crate::store::PositionStore;

/// Espera antes de confirmar un descuadre, para no avisar por una orden en curso.
const RECHECK_DELAY: Duration = Duration::from_secs(1);

/// Estado visible de la reconciliación live. `blocked` bloquea solo compras nuevas.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ReconciliationSnapshot {
    pub enabled: bool,
    pub blocked: bool,
    pub checked_at: Option<DateTime<Utc>>,
    pub issues: Vec<String>,
    pub local_positions: usize,
    pub exchange_assets: usize,
    pub open_orders: usize,
}

#[derive(Clone, Default)]
pub struct ReconciliationHandle {
    inner: Arc<RwLock<ReconciliationSnapshot>>,
}

impl ReconciliationHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Estado inicial de live: bloquea compras hasta que termine la primera comprobación.
    pub fn pending_live() -> Self {
        let handle = Self::default();
        handle.set(ReconciliationSnapshot {
            enabled: true,
            blocked: true,
            issues: vec!["Reconciliación inicial con Bitvavo pendiente".to_string()],
            ..Default::default()
        });
        handle
    }

    pub fn snapshot(&self) -> ReconciliationSnapshot {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Motivo por el que se bloquean las compras, o `None` si no hay bloqueo.
    pub fn block_reason(&self) -> Option<String> {
        let snapshot = self.snapshot();
        if !snapshot.blocked {
            return None;
        }
        Some(match snapshot.issues.as_slice() {
            [] => "descuadre entre las posiciones locales y la cuenta de Bitvavo".to_string(),
            [only] => only.clone(),
            [first, rest @ ..] => format!("{first} (+{} motivos más)", rest.len()),
        })
    }

    pub(crate) fn set(&self, snapshot: ReconciliationSnapshot) {
        *self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
    }
}

/// Compara las posiciones locales con los saldos (disponible + en órdenes) y las órdenes
/// abiertas de Bitvavo. Devuelve una lista de problemas; vacía significa que coinciden.
pub fn compare_live_account(
    positions: &[Position],
    balances: &BTreeMap<String, AssetBalance>,
    open_orders: &[OpenOrder],
    cfg: &Config,
    rules: &ExchangeInfo,
) -> Vec<String> {
    let balances_upper: BTreeMap<String, AssetBalance> = balances
        .iter()
        .map(|(asset, balance)| (asset.to_uppercase(), *balance))
        .collect();
    let mut issues = Vec::new();

    let mut local_by_base: BTreeMap<String, (f64, Vec<String>)> = BTreeMap::new();
    for position in positions {
        let base = position.base_asset.to_uppercase();
        let entry = local_by_base.entry(base).or_insert((0.0, Vec::new()));
        entry.0 += position.quantity;
        entry.1.push(position.symbol.clone());
    }

    // Cada posición local debe tener su cantidad total (disponible + bloqueada) en Bitvavo.
    for (asset, (local_qty, symbols)) in &local_by_base {
        let balance = balances_upper.get(asset).copied().unwrap_or_default();
        let total = balance.total();
        let tolerance = (local_qty.abs().max(total.abs()) * 1e-6).max(1e-8);
        if (total - local_qty).abs() > tolerance {
            issues.push(format!(
                "Posición local de {} ({}) = {} {}, pero en Bitvavo hay {} {} (disponible {}, en órdenes abiertas {})",
                asset,
                symbols.join(", "),
                fmt_qty(*local_qty),
                asset,
                fmt_qty(total),
                asset,
                fmt_qty(balance.available),
                fmt_qty(balance.in_order)
            ));
        }
    }

    // Cualquier saldo de un activo que el bot negocia en las cotizaciones habilitadas sin posición local.
    for (asset, balance) in &balances_upper {
        if cfg
            .quote_assets
            .iter()
            .any(|quote| quote.eq_ignore_ascii_case(asset))
            || cfg.quote_asset.eq_ignore_ascii_case(asset)
        {
            continue;
        }
        let total = balance.total();
        if total <= 0.0 || local_by_base.contains_key(asset) {
            continue;
        }
        let Some(rule) = tracked_rule(rules, asset, cfg) else {
            continue;
        };
        let dust_limit = if rule.min_qty.is_finite() {
            rule.min_qty.max(0.0)
        } else {
            0.0
        };
        if total > dust_limit {
            issues.push(format!(
                "Saldo sin posición local en {}: {} {} (disponible {}, en órdenes abiertas {})",
                asset,
                fmt_qty(total),
                asset,
                fmt_qty(balance.available),
                fmt_qty(balance.in_order)
            ));
        }
    }

    // Las órdenes stopLoss nativas que el propio bot colocó para una posición local son esperadas.
    let unexpected_orders: Vec<&OpenOrder> = open_orders
        .iter()
        .filter(|order| !is_registered_protection_order(order, positions))
        .collect();

    // Fondos bloqueados que Bitvavo dice tener pero que no aparecen como orden abierta.
    if unexpected_orders.is_empty() && open_orders.is_empty() {
        for (asset, balance) in &balances_upper {
            if balance.in_order > 0.0 {
                issues.push(format!(
                    "Bitvavo tiene {} {} bloqueados en órdenes, pero no devuelve ninguna orden abierta",
                    fmt_qty(balance.in_order),
                    asset
                ));
            }
        }
    }

    for order in unexpected_orders {
        let side = match order.side.as_str() {
            "buy" => "compra",
            "sell" => "venta",
            other => other,
        };
        let order_quote = order
            .symbol
            .split_once('-')
            .map(|(_, quote)| quote)
            .unwrap_or(cfg.quote_asset.as_str());
        let remaining = order
            .amount_remaining
            .map(|value| format!("{} restante", fmt_qty(value)))
            .or_else(|| {
                order
                    .amount_quote_remaining
                    .map(|value| format!("{} {} restantes", fmt_qty(value), order_quote))
            })
            .unwrap_or_else(|| "cantidad restante no informada".to_string());
        let local_note = if positions
            .iter()
            .any(|position| position.symbol.eq_ignore_ascii_case(&order.symbol))
        {
            " · afecta a una posición local"
        } else {
            ""
        };
        issues.push(format!(
            "Orden abierta en Bitvavo: {} de {} ({}, estado {}{}) · id {}",
            side, order.symbol, remaining, order.status, local_note, order.order_id
        ));
    }

    issues
}

fn is_registered_protection_order(order: &OpenOrder, positions: &[Position]) -> bool {
    order.side.eq_ignore_ascii_case("sell")
        && positions.iter().any(|position| {
            position.symbol.eq_ignore_ascii_case(&order.symbol)
                && position.protection_order_id.as_deref() == Some(order.order_id.as_str())
        })
}

fn tracked_rule<'a>(rules: &'a ExchangeInfo, asset: &str, cfg: &Config) -> Option<&'a SymbolRules> {
    rules
        .rules
        .values()
        .find(|rule| cfg.is_market_enabled(rule) && rule.base_asset.eq_ignore_ascii_case(asset))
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

pub struct ReconciliationAgent {
    cfg: SharedConfig,
    broker: Arc<dyn Broker>,
    store: Arc<PositionStore>,
    rules: Arc<ExchangeInfo>,
    bus: EventBus,
    handle: ReconciliationHandle,
}

impl ReconciliationAgent {
    pub fn new(
        cfg: SharedConfig,
        broker: Arc<dyn Broker>,
        store: Arc<PositionStore>,
        rules: Arc<ExchangeInfo>,
        bus: EventBus,
        handle: ReconciliationHandle,
    ) -> Self {
        Self {
            cfg,
            broker,
            store,
            rules,
            bus,
            handle,
        }
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut last_signature: Option<String> = None;
        loop {
            let cfg = self.cfg.read().await.clone();
            if cfg.trading_mode.is_live() {
                self.check_and_publish(&cfg, &mut last_signature).await;
            }
            let interval_secs = self.cfg.read().await.reconcile_interval_secs;
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
            }
        }
    }

    async fn check_account(
        &self,
        cfg: &Config,
    ) -> Result<
        (
            Vec<Position>,
            Vec<String>,
            BTreeMap<String, AssetBalance>,
            Vec<OpenOrder>,
        ),
        ExchangeError,
    > {
        let balances = self.broker.account_balances().await?;
        let orders = self.broker.open_orders().await?;
        let positions = self.store.snapshot().await;
        let issues = compare_live_account(&positions, &balances, &orders, cfg, &self.rules);
        Ok((positions, issues, balances, orders))
    }

    async fn check_and_publish(&self, cfg: &Config, last_signature: &mut Option<String>) {
        let mut checked = self.check_account(cfg).await;
        if matches!(&checked, Ok((_, issues, _, _)) if !issues.is_empty()) {
            // Una orden recién ejecutada puede tardar en reflejarse: confirma antes de avisar.
            tokio::time::sleep(RECHECK_DELAY).await;
            checked = self.check_account(cfg).await;
        }
        let now = Utc::now();

        let (snapshot, signature, level) = match checked {
            Ok((positions, issues, balances, orders)) => {
                let blocked = !issues.is_empty();
                let signature = format!("blocked={blocked}|{}", issues.join("|"));
                let level = if blocked {
                    EventLevel::Warn
                } else {
                    EventLevel::Info
                };
                (
                    ReconciliationSnapshot {
                        enabled: true,
                        blocked,
                        checked_at: Some(now),
                        issues,
                        local_positions: positions.len(),
                        exchange_assets: balances.values().filter(|b| b.total() > 0.0).count(),
                        open_orders: orders.len(),
                    },
                    signature,
                    level,
                )
            }
            Err(error) => {
                let issue = format!("No se pudo verificar la cuenta en Bitvavo: {error}");
                (
                    ReconciliationSnapshot {
                        enabled: true,
                        blocked: true,
                        checked_at: Some(now),
                        issues: vec![issue.clone()],
                        local_positions: self.store.len().await,
                        exchange_assets: 0,
                        open_orders: 0,
                    },
                    format!("error|{issue}"),
                    EventLevel::Error,
                )
            }
        };

        let changed = last_signature.as_deref() != Some(signature.as_str());
        self.handle.set(snapshot.clone());
        if changed {
            self.bus.emit(
                Agent::Reconcile,
                level,
                Event::ReconciliationChecked {
                    blocked: snapshot.blocked,
                    issues: snapshot.issues,
                    local_positions: snapshot.local_positions,
                    exchange_assets: snapshot.exchange_assets,
                    open_orders: snapshot.open_orders,
                },
            );
            *last_signature = Some(signature);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::{OpenOrder, SymbolRules};
    use chrono::Utc;

    fn rules() -> ExchangeInfo {
        let mut rules = std::collections::HashMap::new();
        rules.insert(
            "ADA-USDC".to_string(),
            SymbolRules {
                symbol: "ADA-USDC".to_string(),
                base_asset: "ADA".to_string(),
                quote_asset: "USDC".to_string(),
                status: "TRADING".to_string(),
                tick_size: "0.00001".to_string(),
                step_size: "0.01".to_string(),
                min_qty: 39.0,
                max_qty: 1_000_000.0,
                min_notional: 5.0,
                max_notional: None,
            },
        );
        ExchangeInfo { rules }
    }

    fn ada_position(quantity: f64) -> Position {
        Position {
            id: "pos-1".to_string(),
            symbol: "ADA-USDC".to_string(),
            base_asset: "ADA".to_string(),
            quantity,
            entry_price: 0.12,
            initial_stop_loss: 0.118,
            stop_loss: 0.118,
            take_profit: 0.124,
            highest_price: 0.12,
            stop_loss_pct: 1.5,
            take_profit_pct: 3.0,
            trailing_stop_pct: 2.0,
            breakeven_at_r: 1.0,
            opened_at: Utc::now(),
            score: 70.0,
            entry_order_id: "order-1".to_string(),
            entry_client_order_id: "client-1".to_string(),
            quote_invested: 120.0,
            reasons: Vec::new(),
            entry_fee_quote: 0.06,
            entry_slippage_pct: 0.0,
            entry_spread_pct: 0.0,
            entry_reference_price: 0.12,
            protection_order_id: None,
            protection_price: None,
        }
    }

    fn balances(entries: &[(&str, f64, f64)]) -> BTreeMap<String, AssetBalance> {
        entries
            .iter()
            .map(|(asset, available, in_order)| {
                (
                    asset.to_string(),
                    AssetBalance {
                        available: *available,
                        in_order: *in_order,
                    },
                )
            })
            .collect()
    }

    fn open_order(market: &str, side: &str, remaining: f64) -> OpenOrder {
        OpenOrder {
            order_id: "order-open".to_string(),
            symbol: market.to_string(),
            side: side.to_string(),
            status: "new".to_string(),
            amount_remaining: Some(remaining),
            amount_quote_remaining: None,
        }
    }

    fn cfg() -> Config {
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

    fn sol_rule(status: &str) -> SymbolRules {
        SymbolRules {
            symbol: "SOL-USDC".to_string(),
            base_asset: "SOL".to_string(),
            quote_asset: "USDC".to_string(),
            status: status.to_string(),
            tick_size: "0.01".to_string(),
            step_size: "0.01".to_string(),
            min_qty: 1.0,
            max_qty: 1_000_000.0,
            min_notional: 5.0,
            max_notional: None,
        }
    }

    #[test]
    fn matching_local_position_without_open_orders_is_clean() {
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("USDC", 500.0, 0.0), ("ADA", 1000.0, 0.0)]),
            &[],
            &cfg(),
            &rules(),
        );
        assert!(issues.is_empty(), "issues={issues:?}");
    }

    #[test]
    fn registered_native_protection_order_is_not_treated_as_a_discrepancy() {
        let mut position = ada_position(1000.0);
        position.protection_order_id = Some("order-open".to_string());
        position.protection_price = Some(0.118);
        let issues = compare_live_account(
            &[position],
            &balances(&[("USDC", 500.0, 0.0), ("ADA", 800.0, 200.0)]),
            &[open_order("ADA-USDC", "sell", 200.0)],
            &cfg(),
            &rules(),
        );
        assert!(issues.is_empty(), "issues={issues:?}");
    }

    #[test]
    fn locked_balance_counts_for_local_position_but_open_order_still_blocks() {
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("USDC", 500.0, 0.0), ("ADA", 800.0, 200.0)]),
            &[open_order("ADA-USDC", "sell", 200.0)],
            &cfg(),
            &rules(),
        );
        assert_eq!(issues.len(), 1, "issues={issues:?}");
        assert!(issues[0].contains("Orden abierta en Bitvavo"));
        assert!(!issues
            .iter()
            .any(|issue| issue.contains("Posición local de ADA")));
    }

    #[test]
    fn mismatched_balance_blocks_and_explains_both_amounts() {
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("ADA", 700.0, 0.0)]),
            &[],
            &cfg(),
            &rules(),
        );
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("Posición local de ADA"));
        assert!(issues[0].contains("1000"));
        assert!(issues[0].contains("700"));
    }

    #[test]
    fn extra_balance_with_market_rule_blocks_but_dust_and_quote_are_ignored() {
        let clean = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[
                ("USDC", 500.0, 0.0),
                ("ADA", 1000.0, 0.0),
                ("SOL", 5.0, 0.0), // sin regla para USDC: no es una posición del bot
            ]),
            &[],
            &cfg(),
            &rules(),
        );
        assert!(clean.is_empty(), "issues={clean:?}");

        let mut rules_with_extra = rules();
        rules_with_extra
            .rules
            .insert("SOL-USDC".to_string(), sol_rule("TRADING"));
        let dust = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("ADA", 1000.0, 0.0), ("SOL", 0.5, 0.0)]),
            &[],
            &cfg(),
            &rules_with_extra,
        );
        assert!(dust.is_empty(), "dust={dust:?}");

        let untracked = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("ADA", 1000.0, 0.0), ("SOL", 2.0, 0.0)]),
            &[],
            &cfg(),
            &rules_with_extra,
        );
        assert_eq!(untracked.len(), 1);
        assert!(untracked[0].contains("Saldo sin posición local en SOL"));
    }

    #[test]
    fn extra_balance_ignores_excluded_and_non_trading_markets() {
        let mut rules_with_sol = rules();
        rules_with_sol
            .rules
            .insert("SOL-USDC".to_string(), sol_rule("TRADING"));
        let balances = balances(&[("ADA", 1000.0, 0.0), ("SOL", 2.0, 0.0)]);

        let mut only_ada = cfg();
        only_ada.exchange_markets.quotes.insert(
            "USDC".to_string(),
            crate::config::QuoteGroupSelection {
                all: false,
                bases: vec!["ADA".to_string()],
            },
        );
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances,
            &[],
            &only_ada,
            &rules_with_sol,
        );
        assert!(issues.is_empty(), "issues={issues:?}");

        rules_with_sol
            .rules
            .insert("SOL-USDC".to_string(), sol_rule("HALTED"));
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances,
            &[],
            &cfg(),
            &rules_with_sol,
        );
        assert!(issues.is_empty(), "issues={issues:?}");
    }

    #[test]
    fn any_open_order_blocks_even_when_balance_matches() {
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("ADA", 800.0, 200.0)]),
            &[open_order("ADA-USDC", "sell", 200.0)],
            &cfg(),
            &rules(),
        );
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("Orden abierta en Bitvavo"));
        assert!(issues[0].contains("venta de ADA-USDC"));
        assert!(issues[0].contains("afecta a una posición local"));
    }

    #[test]
    fn locked_balance_without_open_orders_blocks() {
        let issues = compare_live_account(
            &[ada_position(1000.0)],
            &balances(&[("ADA", 800.0, 200.0)]),
            &[],
            &cfg(),
            &rules(),
        );
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("bloqueados en órdenes"));
    }

    #[test]
    fn pending_live_blocks_until_updated_and_clears_on_recovery() {
        let handle = ReconciliationHandle::pending_live();
        let pending = handle.snapshot();
        assert!(pending.enabled);
        assert!(pending.blocked);
        assert!(pending.checked_at.is_none());
        assert!(handle.block_reason().is_some());

        handle.set(ReconciliationSnapshot {
            enabled: true,
            blocked: true,
            checked_at: Some(Utc::now()),
            issues: vec!["descuadre".to_string()],
            ..Default::default()
        });
        assert!(handle.block_reason().unwrap().contains("descuadre"));

        handle.set(ReconciliationSnapshot {
            enabled: true,
            blocked: false,
            checked_at: Some(Utc::now()),
            issues: Vec::new(),
            ..Default::default()
        });
        assert!(!handle.snapshot().blocked);
        assert!(handle.block_reason().is_none());
    }

    #[test]
    fn paper_handle_is_disabled_and_does_not_block() {
        let handle = ReconciliationHandle::new();
        assert!(!handle.snapshot().enabled);
        assert!(handle.block_reason().is_none());
    }

    struct FakeBroker {
        balances: std::sync::Mutex<BTreeMap<String, AssetBalance>>,
        orders: std::sync::Mutex<Vec<OpenOrder>>,
        fail: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl Broker for FakeBroker {
        async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
            Ok(self
                .balances
                .lock()
                .unwrap()
                .iter()
                .map(|(asset, balance)| (asset.clone(), balance.available))
                .collect())
        }

        async fn free_balance(&self, _asset: &str) -> Result<f64, ExchangeError> {
            Ok(0.0)
        }

        async fn account_balances(&self) -> Result<BTreeMap<String, AssetBalance>, ExchangeError> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(ExchangeError::State("fallo simulado".to_string()));
            }
            Ok(self.balances.lock().unwrap().clone())
        }

        async fn open_orders(&self) -> Result<Vec<OpenOrder>, ExchangeError> {
            Ok(self.orders.lock().unwrap().clone())
        }

        async fn buy_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
            _limits: crate::exchange::BuyLimits,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State("no usar".to_string()))
        }

        async fn sell_market(
            &self,
            _symbol: &str,
            _quantity: &str,
            _client_order_id: &str,
        ) -> Result<crate::domain::Fill, ExchangeError> {
            Err(ExchangeError::State("no usar".to_string()))
        }
    }

    #[tokio::test]
    async fn agent_blocks_on_mismatch_and_recovers_when_account_matches() {
        let cfg: SharedConfig = Arc::new(tokio::sync::RwLock::new(Config {
            trading_mode: crate::domain::TradingMode::Live,
            ..Config::default()
        }));
        let rules = Arc::new(rules());
        let broker = Arc::new(FakeBroker {
            balances: std::sync::Mutex::new(balances(&[("ADA", 800.0, 200.0)])),
            orders: std::sync::Mutex::new(vec![open_order("ADA-USDC", "sell", 200.0)]),
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let dir = std::env::temp_dir().join(format!("pulso-reconcile-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store temporal"),
        );
        store
            .insert(ada_position(1000.0))
            .await
            .expect("posición temporal");
        let (bus, mut rx) = EventBus::new(16);
        let handle = ReconciliationHandle::pending_live();
        let agent = ReconciliationAgent::new(
            cfg.clone(),
            broker.clone(),
            store,
            rules,
            bus,
            handle.clone(),
        );
        let cfg_snapshot = cfg.read().await.clone();
        let mut signature = None;

        agent.check_and_publish(&cfg_snapshot, &mut signature).await;
        assert!(handle.snapshot().blocked);
        let blocked_event = rx.try_recv().expect("evento de bloqueo");
        assert_eq!(blocked_event.level, EventLevel::Warn);
        assert!(blocked_event.summary().contains("COMPRAS BLOQUEADAS"));

        // Misma cantidad, sin órdenes abiertas: se desbloquea y avisa una sola vez.
        *broker.balances.lock().unwrap() = balances(&[("ADA", 1000.0, 0.0)]);
        broker.orders.lock().unwrap().clear();
        agent.check_and_publish(&cfg_snapshot, &mut signature).await;
        assert!(!handle.snapshot().blocked);
        let ok_event = rx.try_recv().expect("evento de recuperación");
        assert_eq!(ok_event.level, EventLevel::Info);
        assert!(ok_event.summary().contains("Reconciliación live correcta"));

        agent.check_and_publish(&cfg_snapshot, &mut signature).await;
        assert!(
            rx.try_recv().is_err(),
            "sin cambios no debe repetir el aviso"
        );

        broker.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        agent.check_and_publish(&cfg_snapshot, &mut signature).await;
        assert!(handle.snapshot().blocked);
        let error_event = rx.try_recv().expect("evento de error");
        assert_eq!(error_event.level, EventLevel::Error);
        assert!(error_event.summary().contains("No se pudo verificar"));
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn transient_mismatch_is_rechecked_before_alerting() {
        let cfg: SharedConfig = Arc::new(tokio::sync::RwLock::new(Config {
            trading_mode: crate::domain::TradingMode::Live,
            ..Config::default()
        }));
        let broker = Arc::new(FakeBroker {
            balances: std::sync::Mutex::new(balances(&[("ADA", 1000.0, 0.0)])),
            orders: std::sync::Mutex::new(Vec::new()),
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let dir = std::env::temp_dir().join(format!("pulso-reconcile-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            PositionStore::load(dir.join("positions.json"))
                .await
                .expect("store temporal"),
        );
        let (bus, mut rx) = EventBus::new(16);
        let handle = ReconciliationHandle::pending_live();
        let agent = ReconciliationAgent::new(
            cfg.clone(),
            broker,
            store.clone(),
            Arc::new(rules()),
            bus,
            handle.clone(),
        );
        let cfg_snapshot = cfg.read().await.clone();
        let mut signature = None;

        // La posición local se guarda mientras se confirma el primer descuadre.
        let store_for_trade = store.clone();
        let trade = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            store_for_trade
                .insert(ada_position(1000.0))
                .await
                .expect("posición temporal");
        });
        agent.check_and_publish(&cfg_snapshot, &mut signature).await;
        trade.await.expect("tarea de posición");

        assert!(!handle.snapshot().blocked);
        let event = rx.try_recv().expect("evento correcto");
        assert_eq!(event.level, EventLevel::Info);
        assert!(event.summary().contains("Reconciliación live correcta"));
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
