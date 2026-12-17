use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::config::Config;
use crate::domain::{Fill, OrderSide};

use super::{
    check_buy_limits, walk_book, Broker, BuyLimits, ExchangeError, ExchangeInfo, MarketData,
};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PaperWalletFile {
    balances: BTreeMap<String, f64>,
    /// Capital inicial aportado a cada cotización, en unidades de esa cotización.
    #[serde(default)]
    funded_quotes: BTreeMap<String, f64>,
    /// Valor del capital aportado en la moneda de valoración indicada por `valuation_quote`.
    #[serde(default)]
    funded_value: Option<f64>,
    #[serde(default)]
    valuation_quote: Option<String>,
}

#[derive(Debug)]
struct PaperInner {
    balances: BTreeMap<String, f64>,
    funded_quotes: BTreeMap<String, f64>,
    funded_value: f64,
    valuation_quote: String,
    fee_pct: f64,
}

/// Control en caliente de la cartera simulada (cambio de capital y comisión).
#[derive(Clone)]
pub struct PaperHandle {
    inner: Arc<Mutex<PaperInner>>,
    wallet_path: PathBuf,
}

impl PaperHandle {
    pub async fn funded_value(&self) -> f64 {
        self.inner.lock().await.funded_value
    }

    pub async fn fee_pct(&self) -> f64 {
        self.inner.lock().await.fee_pct
    }

    pub async fn balances(&self) -> BTreeMap<String, f64> {
        self.inner.lock().await.balances.clone()
    }

    pub async fn set_fee_pct(&self, fee_pct: f64) {
        self.inner.lock().await.fee_pct = fee_pct;
    }

    /// Reinicia la cartera papel con un saldo por cotización (por ejemplo EUR y USDC).
    /// Devuelve los saldos guardados y el capital aportado en la moneda de valoración.
    pub async fn reset_balances(
        &self,
        amounts: &BTreeMap<String, f64>,
        valuation: &str,
        fx_rates: &HashMap<String, f64>,
    ) -> Result<(BTreeMap<String, f64>, f64), ExchangeError> {
        let valuation = valuation.trim().to_uppercase();
        if valuation.is_empty() {
            return Err(ExchangeError::State(
                "Falta la moneda de valoración para la cartera.".to_string(),
            ));
        }
        let mut balances = BTreeMap::new();
        let mut funded_quotes = BTreeMap::new();
        let mut funded_value = 0.0;
        let mut any_positive = false;
        for (raw_quote, raw_amount) in amounts {
            let quote = raw_quote.trim().to_uppercase();
            if quote.is_empty() || !raw_amount.is_finite() || *raw_amount < 0.0 {
                return Err(ExchangeError::State(format!(
                    "Saldo inválido para la cotización '{raw_quote}'."
                )));
            }
            if *raw_amount > 0.0 {
                any_positive = true;
            }
            let rate = if *raw_amount == 0.0 || quote == valuation {
                1.0
            } else {
                fx_rates
                    .get(&quote)
                    .copied()
                    .filter(|rate| rate.is_finite() && *rate > 0.0)
                    .ok_or_else(|| {
                        ExchangeError::State(format!(
                            "Falta la tasa FX {quote}/{valuation} para valorar la cartera papel."
                        ))
                    })?
            };
            balances.insert(quote.clone(), *raw_amount);
            funded_quotes.insert(quote, *raw_amount);
            funded_value += *raw_amount * rate;
        }
        if !any_positive || !funded_value.is_finite() || funded_value <= 0.0 {
            return Err(ExchangeError::State(
                "Al menos una cotización debe tener un saldo mayor que 0.".to_string(),
            ));
        }
        let file = PaperWalletFile {
            balances: balances.clone(),
            funded_quotes: funded_quotes.clone(),
            funded_value: Some(funded_value),
            valuation_quote: Some(valuation.clone()),
        };
        let mut inner = self.inner.lock().await;
        persist_wallet(&self.wallet_path, &file).await?;
        inner.balances = balances.clone();
        inner.funded_quotes = funded_quotes;
        inner.funded_value = funded_value;
        inner.valuation_quote = valuation;
        Ok((balances, funded_value))
    }

    /// Añade saldo simulado a las cotizaciones habilitadas que aún no tenían saldo.
    /// Devuelve el nuevo capital aportado si hubo cambios.
    pub async fn ensure_funded(
        &self,
        quotes: &[String],
        amounts: &BTreeMap<String, f64>,
        default_amount: f64,
        valuation: &str,
        fx_rates: &HashMap<String, f64>,
    ) -> Result<Option<f64>, ExchangeError> {
        let valuation = valuation.trim().to_uppercase();
        let mut guard = self.inner.lock().await;
        let mut planned: Vec<(String, f64, f64)> = Vec::new();
        for raw in quotes {
            let quote = raw.trim().to_uppercase();
            if quote.is_empty()
                || guard.balances.contains_key(&quote)
                || planned.iter().any(|(existing, _, _)| existing == &quote)
            {
                continue;
            }
            let amount = amounts.get(&quote).copied().unwrap_or(default_amount);
            if !amount.is_finite() || amount < 0.0 {
                continue;
            }
            let rate = if amount == 0.0 || quote == valuation {
                1.0
            } else {
                fx_rates
                    .get(&quote)
                    .copied()
                    .filter(|rate| rate.is_finite() && *rate > 0.0)
                    .ok_or_else(|| {
                        ExchangeError::State(format!(
                            "Falta la tasa FX {quote}/{valuation} para valorar la cartera papel."
                        ))
                    })?
            };
            planned.push((quote, amount, rate));
        }
        if planned.is_empty() {
            return Ok(None);
        }
        let mut balances = guard.balances.clone();
        let mut funded_quotes = guard.funded_quotes.clone();
        let mut added_value = 0.0;
        for (quote, amount, rate) in planned {
            balances.insert(quote.clone(), amount);
            funded_quotes.insert(quote, amount);
            added_value += amount * rate;
        }
        let funded_value = guard.funded_value + added_value;
        let file = PaperWalletFile {
            balances: balances.clone(),
            funded_quotes: funded_quotes.clone(),
            funded_value: Some(funded_value),
            valuation_quote: Some(guard.valuation_quote.clone()),
        };
        persist_wallet(&self.wallet_path, &file).await?;
        guard.balances = balances;
        guard.funded_quotes = funded_quotes;
        guard.funded_value = funded_value;
        Ok(Some(funded_value))
    }

    /// Cambia la moneda de valoración de la cartera sin tocar los saldos.
    pub async fn rebase_valuation(
        &self,
        new_valuation: &str,
        rate_old_to_new: f64,
    ) -> Result<Option<f64>, ExchangeError> {
        let new_valuation = new_valuation.trim().to_uppercase();
        if new_valuation.is_empty() {
            return Ok(None);
        }
        let mut guard = self.inner.lock().await;
        if guard.valuation_quote.eq_ignore_ascii_case(&new_valuation) {
            return Ok(None);
        }
        if !rate_old_to_new.is_finite() || rate_old_to_new <= 0.0 {
            return Err(ExchangeError::State(format!(
                "Tasa de conversión inválida para cambiar la valoración de la cartera papel a {new_valuation}."
            )));
        }
        let funded_value = guard.funded_value * rate_old_to_new;
        let file = PaperWalletFile {
            balances: guard.balances.clone(),
            funded_quotes: guard.funded_quotes.clone(),
            funded_value: Some(funded_value),
            valuation_quote: Some(new_valuation.clone()),
        };
        persist_wallet(&self.wallet_path, &file).await?;
        guard.funded_value = funded_value;
        guard.valuation_quote = new_valuation;
        Ok(Some(funded_value))
    }
}

/// Wallet y ejecución simuladas. Usa precios reales del exchange y ejecuta las órdenes a
/// mercado contra el libro real, aplicando la comisión configurada por lado.
pub struct PaperBroker {
    market: Arc<dyn MarketData>,
    rules: Arc<ExchangeInfo>,
    wallet_path: PathBuf,
    inner: Arc<Mutex<PaperInner>>,
}

impl PaperBroker {
    pub async fn load(
        market: Arc<dyn MarketData>,
        rules: Arc<ExchangeInfo>,
        cfg: &Config,
        fx_rates: &HashMap<String, f64>,
    ) -> Result<Self, ExchangeError> {
        let dir = cfg.state_dir.join("paper");
        tokio::fs::create_dir_all(&dir).await.map_err(|e| {
            ExchangeError::State(format!("no se pudo crear {}: {e}", dir.display()))
        })?;
        let wallet_path = dir.join("paper_wallet.json");
        let valuation = cfg.quote_asset.to_uppercase();
        let rate_for = |quote: &str| -> Result<f64, ExchangeError> {
            let quote = quote.to_uppercase();
            if quote == valuation {
                Ok(1.0)
            } else {
                fx_rates
                    .get(&quote)
                    .copied()
                    .filter(|rate| rate.is_finite() && *rate > 0.0)
                    .ok_or_else(|| {
                        ExchangeError::State(format!(
                            "Falta la tasa FX {quote}/{valuation}; no se puede valorar la cartera papel."
                        ))
                    })
            }
        };
        let rate_for_amount = |quote: &str, amount: f64| -> Result<f64, ExchangeError> {
            if amount == 0.0 {
                Ok(1.0)
            } else {
                rate_for(quote)
            }
        };
        let (mut balances, mut funded_quotes, funded_value, old_valuation) = if wallet_path.exists()
        {
            let data = tokio::fs::read_to_string(&wallet_path).await.map_err(|e| {
                ExchangeError::State(format!("no se pudo leer paper_wallet.json: {e}"))
            })?;
            let file: PaperWalletFile = serde_json::from_str(&data)
                .map_err(|e| ExchangeError::State(format!("paper_wallet.json inválido: {e}")))?;
            (
                file.balances,
                file.funded_quotes,
                file.funded_value,
                file.valuation_quote,
            )
        } else {
            (BTreeMap::new(), BTreeMap::new(), None, None)
        };
        let mut enabled_quotes = cfg.quote_assets.clone();
        if enabled_quotes.is_empty() {
            enabled_quotes.push(cfg.quote_asset.clone());
        }

        // Cotizaciones conocidas: las del exchange, las habilitadas y las ya financiadas.
        let mut quote_assets: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for rule in rules.rules.values() {
            if rule.is_trading() {
                quote_assets.insert(rule.quote_asset.to_uppercase());
            }
        }
        for quote in &enabled_quotes {
            quote_assets.insert(quote.to_uppercase());
        }
        quote_assets.insert(valuation.clone());
        for quote in funded_quotes.keys() {
            quote_assets.insert(quote.to_uppercase());
        }

        let funding_for = |quote: &str| -> f64 {
            cfg.paper_starting_quotes
                .get(&quote.to_uppercase())
                .copied()
                .unwrap_or(cfg.paper_starting_quote)
        };

        // Migración de wallets antiguas: si hay saldo de una cotización sin registro de
        // aportación, se asume que se financió con su saldo inicial configurado.
        let mut added_funding_value = 0.0;
        for quote in &quote_assets {
            if balances.contains_key(quote) && !funded_quotes.contains_key(quote) {
                let amount = funding_for(quote);
                added_funding_value += amount * rate_for_amount(quote, amount)?;
                funded_quotes.insert(quote.clone(), amount);
            }
        }

        // Solo se aporta saldo a una cotización habilitada que nunca tuvo saldo.
        // Se guarda también el 0 para que no se vuelva a financiar en el próximo arranque.
        for quote in &enabled_quotes {
            let quote = quote.to_uppercase();
            if !balances.contains_key(&quote) {
                let amount = funding_for(&quote);
                added_funding_value += amount * rate_for_amount(&quote, amount)?;
                balances.insert(quote.clone(), amount);
                funded_quotes.insert(quote.clone(), amount);
            }
        }

        let funded_value = match funded_value {
            Some(value) if value.is_finite() && value > 0.0 => {
                let mut value = value;
                if let Some(old) = old_valuation.as_deref() {
                    if !old.eq_ignore_ascii_case(&valuation) {
                        value *= rate_for(old)?;
                    }
                }
                value + added_funding_value
            }
            _ => {
                let mut total = 0.0;
                for (quote, amount) in &funded_quotes {
                    total += amount * rate_for_amount(quote, *amount)?;
                }
                total
            }
        };

        Self::validate_wallet_balances(&balances)?;
        let inner = PaperInner {
            balances,
            funded_quotes,
            funded_value,
            valuation_quote: valuation,
            fee_pct: cfg.paper_fee_pct,
        };
        let file = Self::wallet_file(&inner);
        persist_wallet(&wallet_path, &file).await?;
        Ok(Self {
            market,
            rules,
            wallet_path,
            inner: Arc::new(Mutex::new(inner)),
        })
    }

    pub fn handle(&self) -> PaperHandle {
        PaperHandle {
            inner: self.inner.clone(),
            wallet_path: self.wallet_path.clone(),
        }
    }

    fn wallet_file(inner: &PaperInner) -> PaperWalletFile {
        PaperWalletFile {
            balances: inner.balances.clone(),
            funded_quotes: inner.funded_quotes.clone(),
            funded_value: Some(inner.funded_value),
            valuation_quote: Some(inner.valuation_quote.clone()),
        }
    }

    fn validate_wallet_balances(balances: &BTreeMap<String, f64>) -> Result<(), ExchangeError> {
        for (asset, amount) in balances {
            if asset.trim().is_empty() || !amount.is_finite() || *amount < 0.0 {
                return Err(ExchangeError::State(format!(
                    "paper_wallet.json inválido: saldo {amount} para el activo '{asset}'"
                )));
            }
        }
        Ok(())
    }

    fn base_asset_from_symbol(&self, symbol: &str) -> Result<String, ExchangeError> {
        if let Some(rule) = self.rules.get(symbol) {
            return Ok(rule.base_asset.clone());
        }
        symbol
            .split_once('-')
            .map(|(base, _)| base.to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ExchangeError::State(format!("no se pudo deducir el activo base de {symbol}"))
            })
    }

    async fn execute_market(
        &self,
        symbol: &str,
        quantity: f64,
        side: OrderSide,
        client_order_id: &str,
        buy_limits: Option<BuyLimits>,
    ) -> Result<Fill, ExchangeError> {
        if let Some(rule) = self.rules.get(symbol) {
            if !rule.is_trading() {
                return Err(ExchangeError::OrderNotFilled(format!(
                    "el mercado {symbol} no está en estado TRADING"
                )));
            }
        }
        let book = self.market.order_book(symbol, 100).await?;
        let best_bid = book.bids.first().map(|l| l.price).unwrap_or(0.0);
        let best_ask = book.asks.first().map(|l| l.price).unwrap_or(0.0);
        if best_bid <= 0.0 || best_ask <= 0.0 || best_ask < best_bid {
            return Err(ExchangeError::OrderNotFilled(format!(
                "libro sin bid/ask válidos para {symbol} (bid={best_bid}, ask={best_ask})"
            )));
        }
        let mid = (best_bid + best_ask) / 2.0;
        let spread_pct = (best_ask - best_bid) / mid * 100.0;
        let levels = match side {
            OrderSide::Buy => &book.asks,
            OrderSide::Sell => &book.bids,
        };
        let Some((gross_quote, levels_used)) = walk_book(levels, quantity) else {
            return Err(ExchangeError::InsufficientLiquidity(format!(
                "no hay profundidad suficiente en {symbol} para {quantity} (niveles={})",
                levels.len()
            )));
        };
        let avg_price = gross_quote / quantity;
        let slippage_pct = match side {
            OrderSide::Buy => (avg_price - mid) / mid * 100.0,
            OrderSide::Sell => (mid - avg_price) / mid * 100.0,
        };
        if let Some(limits) = buy_limits {
            check_buy_limits(limits, spread_pct, slippage_pct)?;
        }
        let base_asset = self.base_asset_from_symbol(symbol)?;
        let quote_asset = self
            .rules
            .get(symbol)
            .map(|rule| rule.quote_asset.clone())
            .or_else(|| {
                symbol
                    .split_once('-')
                    .map(|(_, quote)| quote.to_string())
                    .filter(|quote| !quote.is_empty())
            })
            .ok_or_else(|| {
                ExchangeError::State(format!("no se pudo deducir la cotización de {symbol}"))
            })?;

        let mut guard = self.inner.lock().await;
        let fee_pct = guard.fee_pct;
        let fee_quote = gross_quote * fee_pct / 100.0;
        let mut next = guard.balances.clone();
        match side {
            OrderSide::Buy => {
                let total_cost = gross_quote + fee_quote;
                let available = next.get(&quote_asset).copied().unwrap_or(0.0);
                if available + 1e-9 < total_cost {
                    return Err(ExchangeError::InsufficientFunds(format!(
                        "se necesitan {total_cost:.6} {quote_asset} (nocional {gross_quote:.6} + comisión {fee_quote:.6}) y hay {available:.6}"
                    )));
                }
                next.insert(quote_asset.clone(), available - total_cost);
                *next.entry(base_asset.clone()).or_insert(0.0) += quantity;
            }
            OrderSide::Sell => {
                let available = next.get(&base_asset).copied().unwrap_or(0.0);
                if available + 1e-12 < quantity {
                    return Err(ExchangeError::InsufficientFunds(format!(
                        "se necesitan {quantity} {base_asset} y hay {available}"
                    )));
                }
                let remaining = available - quantity;
                if remaining <= 1e-12 {
                    next.remove(&base_asset);
                } else {
                    next.insert(base_asset.clone(), remaining);
                }
                let proceeds = gross_quote - fee_quote;
                let quote_available = next.get(&quote_asset).copied().unwrap_or(0.0);
                next.insert(quote_asset.clone(), quote_available + proceeds);
            }
        }
        let file = PaperWalletFile {
            balances: next.clone(),
            funded_quotes: guard.funded_quotes.clone(),
            funded_value: Some(guard.funded_value),
            valuation_quote: Some(guard.valuation_quote.clone()),
        };
        persist_wallet(&self.wallet_path, &file).await?;
        guard.balances = next;
        drop(guard);

        Ok(Fill {
            order_id: format!("paper-{}", Uuid::new_v4().simple()),
            client_order_id: client_order_id.to_string(),
            symbol: symbol.to_string(),
            side,
            executed_qty: quantity,
            quote_qty: gross_quote,
            avg_price,
            status: "FILLED".to_string(),
            fee_quote,
            fee_paid_quote: fee_quote,
            fee_pct,
            reference_price: mid,
            best_bid,
            best_ask,
            spread_pct,
            slippage_pct,
            book_levels_used: levels_used,
        })
    }
}

async fn persist_wallet(path: &Path, file: &PaperWalletFile) -> Result<(), ExchangeError> {
    let tmp_path = path.with_extension("json.tmp");
    let data = serde_json::to_string_pretty(file)
        .map_err(|e| ExchangeError::State(format!("no se pudo serializar la wallet papel: {e}")))?;
    tokio::fs::write(&tmp_path, data)
        .await
        .map_err(|e| ExchangeError::State(format!("no se pudo escribir la wallet papel: {e}")))?;
    tokio::fs::rename(&tmp_path, path)
        .await
        .map_err(|e| ExchangeError::State(format!("no se pudo guardar la wallet papel: {e}")))?;
    Ok(())
}

#[async_trait]
impl Broker for PaperBroker {
    async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
        Ok(self.inner.lock().await.balances.clone())
    }

    async fn free_balance(&self, asset: &str) -> Result<f64, ExchangeError> {
        let target = asset.to_uppercase();
        Ok(self
            .inner
            .lock()
            .await
            .balances
            .get(&target)
            .copied()
            .unwrap_or(0.0))
    }

    async fn buy_market(
        &self,
        symbol: &str,
        quantity: &str,
        client_order_id: &str,
        limits: BuyLimits,
    ) -> Result<Fill, ExchangeError> {
        let qty = parse_positive_qty(quantity)?;
        self.execute_market(symbol, qty, OrderSide::Buy, client_order_id, Some(limits))
            .await
    }

    async fn sell_market(
        &self,
        symbol: &str,
        quantity: &str,
        client_order_id: &str,
    ) -> Result<Fill, ExchangeError> {
        let qty = parse_positive_qty(quantity)?;
        self.execute_market(symbol, qty, OrderSide::Sell, client_order_id, None)
            .await
    }
}

fn parse_positive_qty(quantity: &str) -> Result<f64, ExchangeError> {
    let qty = quantity
        .parse::<f64>()
        .map_err(|e| ExchangeError::Parse(format!("cantidad inválida '{quantity}': {e}")))?;
    if !qty.is_finite() || qty <= 0.0 {
        return Err(ExchangeError::OrderNotFilled(format!(
            "cantidad inválida: {quantity}"
        )));
    }
    Ok(qty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::BookLevel;

    fn level(price: f64, size: f64) -> BookLevel {
        BookLevel { price, size }
    }

    #[tokio::test]
    async fn paper_handle_reset_sets_capital_and_persists() {
        let path = std::env::temp_dir().join(format!(
            "pulso-paper-test-{}.json",
            uuid::Uuid::new_v4().simple()
        ));
        let inner = PaperInner {
            balances: BTreeMap::from([("USDC".to_string(), 1000.0)]),
            funded_quotes: BTreeMap::from([("USDC".to_string(), 1000.0)]),
            funded_value: 1000.0,
            valuation_quote: "USDC".to_string(),
            fee_pct: 0.05,
        };
        let handle = PaperHandle {
            inner: Arc::new(Mutex::new(inner)),
            wallet_path: path.clone(),
        };
        let fx = HashMap::from([("EUR".to_string(), 1.08)]);
        let amounts = BTreeMap::from([("EUR".to_string(), 125.0), ("USDC".to_string(), 40.0)]);
        let (balances, funded) = handle
            .reset_balances(&amounts, "USDC", &fx)
            .await
            .expect("reset");
        assert!((funded - (125.0 * 1.08 + 40.0)).abs() < 1e-9);
        assert_eq!(handle.funded_value().await, funded);
        assert_eq!(balances.get("EUR").copied(), Some(125.0));
        assert_eq!(balances.get("USDC").copied(), Some(40.0));
        let raw = tokio::fs::read_to_string(&path)
            .await
            .expect("wallet escrito");
        let file: PaperWalletFile = serde_json::from_str(&raw).expect("json");
        assert_eq!(file.funded_value, Some(funded));
        assert_eq!(file.valuation_quote.as_deref(), Some("USDC"));

        // Una cotización nueva sin saldo recibe el importe configurado al activarla.
        let added = handle
            .ensure_funded(
                &["EUR".to_string(), "GBP".to_string()],
                &BTreeMap::new(),
                30.0,
                "USDC",
                &HashMap::from([("GBP".to_string(), 1.25)]),
            )
            .await
            .expect("ensure_funded");
        assert!(added.is_some());
        let balances = handle.balances().await;
        assert_eq!(balances.get("EUR").copied(), Some(125.0));
        assert_eq!(balances.get("GBP").copied(), Some(30.0));
        let expected = funded + 30.0 * 1.25;
        assert!((handle.funded_value().await - expected).abs() < 1e-9);
        let _ = tokio::fs::remove_file(&path).await;
    }

    #[test]
    fn validates_loaded_wallet_balances() {
        let mut balances = BTreeMap::new();
        balances.insert("USDC".to_string(), 1000.0);
        assert!(PaperBroker::validate_wallet_balances(&balances).is_ok());

        balances.insert("BTC".to_string(), -1.0);
        assert!(PaperBroker::validate_wallet_balances(&balances).is_err());

        balances.insert("BTC".to_string(), f64::NAN);
        assert!(PaperBroker::validate_wallet_balances(&balances).is_err());
    }

    #[test]
    fn level_helper_is_used() {
        let l = level(100.0, 1.0);
        assert_eq!(l.price, 100.0);
    }
}
