pub mod bitvavo;
pub mod catalog;
pub mod live;
pub mod paper;
pub mod public;

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::header::HeaderMap;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use thiserror::Error;

use crate::domain::{Candle, Fill, Ticker24h};

#[derive(Debug, Error)]
pub enum ExchangeError {
    #[error("error de red: {0}")]
    Http(String),
    #[error("error de API (HTTP {status}, código {code}): {message}")]
    Api {
        status: u16,
        code: i64,
        message: String,
    },
    #[error("respuesta inválida del exchange: {0}")]
    Parse(String),
    #[error("la orden no se ejecutó: {0}")]
    OrderNotFilled(String),
    #[error("saldo insuficiente: {0}")]
    InsufficientFunds(String),
    #[error("liquidez insuficiente en el libro: {0}")]
    InsufficientLiquidity(String),
    #[error("límite de ejecución superado: {0}")]
    ExecutionLimit(String),
    #[error("error de estado local: {0}")]
    State(String),
}

/// Reglas de un par: precisión de precio, cantidad y mínimos.
#[derive(Debug, Clone)]
pub struct SymbolRules {
    pub symbol: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub status: String,
    pub tick_size: String,
    pub step_size: String,
    pub min_qty: f64,
    pub max_qty: f64,
    pub min_notional: f64,
    pub max_notional: Option<f64>,
}

impl SymbolRules {
    pub fn is_trading(&self) -> bool {
        self.status.eq_ignore_ascii_case("TRADING")
    }

    fn step_decimal(&self) -> Decimal {
        Decimal::from_str(&self.step_size)
            .ok()
            .map(|d| d.normalize())
            .filter(|d| !d.is_zero())
            .unwrap_or(Decimal::ONE)
    }

    fn tick_decimal(&self) -> Decimal {
        Decimal::from_str(&self.tick_size)
            .ok()
            .map(|d| d.normalize())
            .filter(|d| !d.is_zero())
            .unwrap_or_else(|| Decimal::from_str("0.00000001").unwrap_or(Decimal::ONE))
    }

    /// Redondea una cantidad hacia abajo al múltiplo de stepSize.
    pub fn round_qty_down(&self, qty: f64) -> f64 {
        if !qty.is_finite() || qty <= 0.0 {
            return 0.0;
        }
        let step = self.step_decimal();
        let value = f64_to_decimal(qty);
        // El epsilon corrige el error de representación de f64 justo por debajo del múltiplo.
        let epsilon = Decimal::new(1, 9);
        let units = (value / step + epsilon).floor().max(Decimal::ZERO);
        (units * step).to_f64().unwrap_or(0.0)
    }

    /// Formatea una cantidad para enviarla al exchange (múltiplo exacto de stepSize, sin ceros sobrantes).
    pub fn format_qty(&self, qty: f64) -> String {
        let step = self.step_decimal();
        let value = f64_to_decimal(qty);
        let epsilon = Decimal::new(1, 9);
        let units = (value / step + epsilon).floor().max(Decimal::ZERO);
        (units * step).normalize().to_string()
    }

    /// Redondea un precio al tickSize más cercano.
    pub fn round_price(&self, price: f64) -> f64 {
        if !price.is_finite() || price <= 0.0 {
            return 0.0;
        }
        let tick = self.tick_decimal();
        let value = f64_to_decimal(price);
        let units = (value / tick).round().max(Decimal::ZERO);
        (units * tick).to_f64().unwrap_or(price)
    }

    /// Formatea un precio como múltiplo exacto de tickSize, sin notación científica.
    pub fn format_price(&self, price: f64) -> String {
        if !price.is_finite() || price <= 0.0 {
            return "0".to_string();
        }
        let tick = self.tick_decimal();
        let value = f64_to_decimal(price);
        let units = (value / tick).round().max(Decimal::ZERO);
        (units * tick).normalize().to_string()
    }
}

fn f64_to_decimal(value: f64) -> Decimal {
    if !value.is_finite() || value <= 0.0 {
        return Decimal::ZERO;
    }
    Decimal::from_str(&format!("{value:.12}")).unwrap_or(Decimal::ZERO)
}

#[derive(Debug, Clone, Default)]
pub struct ExchangeInfo {
    pub rules: HashMap<String, SymbolRules>,
}

impl ExchangeInfo {
    pub fn get(&self, symbol: &str) -> Option<&SymbolRules> {
        self.rules.get(symbol)
    }

    /// Busca un par directo o inverso para convertir `from_quote` a `to_quote`.
    /// Devuelve el símbolo y si el precio debe invertirse.
    pub fn conversion_symbol(&self, from_quote: &str, to_quote: &str) -> Option<(String, bool)> {
        if from_quote.eq_ignore_ascii_case(to_quote) {
            return None;
        }
        let mut candidates: Vec<&SymbolRules> = self
            .rules
            .values()
            .filter(|rule| rule.is_trading())
            .collect();
        candidates.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        for rule in candidates {
            if rule.base_asset.eq_ignore_ascii_case(from_quote)
                && rule.quote_asset.eq_ignore_ascii_case(to_quote)
            {
                return Some((rule.symbol.clone(), false));
            }
            if rule.base_asset.eq_ignore_ascii_case(to_quote)
                && rule.quote_asset.eq_ignore_ascii_case(from_quote)
            {
                return Some((rule.symbol.clone(), true));
            }
        }
        None
    }
}

/// Todas las cotizaciones relevantes del exchange: las de sus mercados, las habilitadas
/// y la moneda de valoración. Sirve para no perder efectivo de cotizaciones desactivadas.
pub fn all_quote_assets(rules: &ExchangeInfo, extra: &[String], valuation: &str) -> Vec<String> {
    let mut quotes = std::collections::BTreeSet::new();
    for rule in rules.rules.values() {
        if rule.is_trading() {
            quotes.insert(rule.quote_asset.to_uppercase());
        }
    }
    for quote in extra {
        quotes.insert(quote.to_uppercase());
    }
    if !valuation.is_empty() {
        quotes.insert(valuation.to_uppercase());
    }
    quotes.into_iter().collect()
}

/// Valor del efectivo en todas las cotizaciones indicadas, convertido a la moneda de valoración.
pub fn quote_cash_value(
    balances: &BTreeMap<String, f64>,
    quote_assets: &[String],
    fx_rates: &HashMap<String, f64>,
    valuation: &str,
) -> f64 {
    let valuation = valuation.to_uppercase();
    let mut seen = std::collections::BTreeSet::new();
    let mut total = 0.0;
    for quote in quote_assets {
        let quote = quote.to_uppercase();
        if !seen.insert(quote.clone()) {
            continue;
        }
        let amount = balances.get(&quote).copied().unwrap_or(0.0);
        if !amount.is_finite() {
            continue;
        }
        let rate = if quote == valuation {
            1.0
        } else {
            fx_rates
                .get(&quote)
                .copied()
                .filter(|rate| rate.is_finite() && *rate > 0.0)
                .unwrap_or_else(|| {
                    if amount != 0.0 {
                        tracing::warn!(
                            "falta la tasa FX {quote}/{valuation}; se usa 1.0 para valorar {amount} {quote}"
                        );
                    }
                    1.0
                })
        };
        total += amount * rate;
    }
    total
}

#[derive(Debug, Clone, Copy)]
pub struct BookLevel {
    pub price: f64,
    pub size: f64,
}

/// Instantánea del libro de órdenes. `bids` viene de mayor a menor precio y `asks` de menor a mayor.
#[derive(Debug, Clone)]
pub struct OrderBook {
    pub bids: Vec<BookLevel>,
    pub asks: Vec<BookLevel>,
}

/// Cotización actual de un par. `bid` es el precio al que se puede vender y `ask` el precio al que se puede comprar.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarketQuote {
    pub bid: f64,
    pub ask: f64,
    pub last: f64,
}

/// Límites de coste inmediato que debe respetar una compra a mercado.
#[derive(Debug, Clone, Copy)]
pub struct BuyLimits {
    pub max_spread_pct: f64,
    pub max_slippage_pct: f64,
}

/// Comprueba los límites inmediatos de una compra contra el libro real.
pub(crate) fn check_buy_limits(
    limits: BuyLimits,
    spread_pct: f64,
    slippage_pct: f64,
) -> Result<(), ExchangeError> {
    if spread_pct > limits.max_spread_pct {
        return Err(ExchangeError::ExecutionLimit(format!(
            "spread {spread_pct:.3}% supera el máximo {:.3}%",
            limits.max_spread_pct
        )));
    }
    if slippage_pct > limits.max_slippage_pct {
        return Err(ExchangeError::ExecutionLimit(format!(
            "deslizamiento {slippage_pct:.3}% supera el máximo {:.3}%",
            limits.max_slippage_pct
        )));
    }
    Ok(())
}

/// Recorre los niveles del libro en orden de ejecución y devuelve (nocional bruto, niveles usados).
/// Para comprar se pasan los asks de menor a mayor precio; para vender los bids de mayor a menor.
pub(crate) fn walk_book(levels: &[BookLevel], quantity: f64) -> Option<(f64, usize)> {
    if !quantity.is_finite() || quantity <= 0.0 {
        return None;
    }
    let mut remaining = quantity;
    let mut notional = 0.0;
    let mut levels_used = 0usize;
    for level in levels {
        if remaining <= 1e-12 {
            break;
        }
        if !level.price.is_finite()
            || level.price <= 0.0
            || !level.size.is_finite()
            || level.size <= 0.0
        {
            continue;
        }
        let take = remaining.min(level.size);
        notional += take * level.price;
        remaining -= take;
        levels_used += 1;
    }
    let tolerance = (quantity * 1e-9).max(1e-12);
    if remaining > tolerance {
        return None;
    }
    Some((notional, levels_used))
}

/// Saldo de un activo en el exchange: disponible y bloqueado en órdenes abiertas.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AssetBalance {
    pub available: f64,
    pub in_order: f64,
}

impl AssetBalance {
    pub fn total(self) -> f64 {
        self.available + self.in_order
    }
}

/// Orden de protección nativa colocada en el exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionOrder {
    pub order_id: String,
    pub status: String,
}

/// Estado de la orden stopLoss nativa consultada en el exchange.
#[derive(Debug, Clone)]
pub enum ProtectionStatus {
    /// Sigue abierta esperando el disparador.
    Open,
    /// Ya se ejecutó (total o parcialmente) y devuelve el fill real.
    Filled(Fill),
    /// Se canceló, expiró o rechazó sin ejecución.
    Inactive,
}

/// Orden abierta en el exchange, resumida para la reconciliación.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenOrder {
    pub order_id: String,
    pub symbol: String,
    pub side: String,
    pub status: String,
    pub amount_remaining: Option<f64>,
    pub amount_quote_remaining: Option<f64>,
}

/// Tiempo de espera por defecto tras un HTTP 429 sin cabeceras útiles.
const RATE_LIMIT_DEFAULT_BACKOFF: Duration = Duration::from_secs(60);
/// Tope de seguridad para no dejar el bot bloqueado por una cabecera anómala.
const RATE_LIMIT_MAX_BLOCK: Duration = Duration::from_secs(30 * 60);
const RATE_LIMIT_MIN_BLOCK: Duration = Duration::from_secs(1);

/// Cabeceras de límite de peticiones de Bitvavo (`resetat` en milisegundos).
#[derive(Debug, Default, Clone, Copy)]
pub struct RateLimitHeaders {
    pub remaining: Option<i64>,
    pub limit: Option<i64>,
    pub reset_at: Option<i64>,
    pub retry_after: Option<i64>,
}

impl RateLimitHeaders {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let parse = |name: &str| -> Option<i64> {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<i64>().ok())
        };
        Self {
            remaining: parse("bitvavo-ratelimit-remaining"),
            limit: parse("bitvavo-ratelimit-limit"),
            reset_at: parse("bitvavo-ratelimit-resetat"),
            retry_after: parse("retry-after"),
        }
    }
}

/// Bloqueo compartido entre el cliente público y el broker live ante el límite de API.
#[derive(Debug, Clone, Default)]
pub struct RateLimitGate {
    blocked_until: Arc<Mutex<Option<Instant>>>,
}

impl RateLimitGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tiempo restante de bloqueo; `None` si no hay espera activa.
    pub fn remaining(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut guard = self
            .blocked_until
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match *guard {
            Some(until) if until > now => Some(until - now),
            Some(_) => {
                *guard = None;
                None
            }
            None => None,
        }
    }

    /// Bloquea las peticiones el tiempo indicado; nunca acorta un bloqueo más largo.
    pub fn block_for(&self, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let until = Instant::now() + duration;
        let mut guard = self
            .blocked_until
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none_or(|current| current < until) {
            *guard = Some(until);
        }
    }
}

/// Extrae la marca `ban expires at <ms>` que devuelve Bitvavo en sus bloqueos.
pub fn parse_ban_expires_at(message: &str) -> Option<i64> {
    let lower = message.to_ascii_lowercase();
    let marker = "ban expires at";
    let start = lower.find(marker)? + marker.len();
    let digits: String = message[start..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<i64>().ok()
}

fn is_rate_limit_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("banned")
        || lower.contains("ban expires")
}

fn clamp_rate_limit_block(duration: Duration) -> Duration {
    duration.clamp(RATE_LIMIT_MIN_BLOCK, RATE_LIMIT_MAX_BLOCK)
}

/// Bloqueo preventivo cuando la respuesta agota el cupo y trae una hora de reinicio futura.
pub fn quota_reset_block(headers: &RateLimitHeaders, now_ms: i64) -> Option<Duration> {
    if headers.remaining.is_none_or(|remaining| remaining > 0) {
        return None;
    }
    let reset_at = headers.reset_at?;
    let wait_ms = reset_at.saturating_sub(now_ms);
    (wait_ms > 0).then(|| clamp_rate_limit_block(Duration::from_millis(wait_ms as u64)))
}

/// Espera que corresponde tras una respuesta: 429/código 105/bloqueo o cupo agotado.
pub fn rate_limit_block(
    status: u16,
    code: i64,
    message: &str,
    headers: &RateLimitHeaders,
    now_ms: i64,
) -> Duration {
    let limited = status == 429 || code == 105 || is_rate_limit_message(message);
    if !limited {
        return quota_reset_block(headers, now_ms).unwrap_or(Duration::ZERO);
    }
    if let Some(ban_ms) = parse_ban_expires_at(message) {
        let wait_ms = ban_ms.saturating_sub(now_ms);
        if wait_ms > 0 {
            return clamp_rate_limit_block(Duration::from_millis(wait_ms as u64));
        }
    }
    if let Some(retry_after) = headers.retry_after.filter(|seconds| *seconds > 0) {
        return clamp_rate_limit_block(Duration::from_secs(retry_after as u64));
    }
    if let Some(reset_at) = headers.reset_at {
        let wait_ms = reset_at.saturating_sub(now_ms);
        if wait_ms > 0 {
            return clamp_rate_limit_block(Duration::from_millis(wait_ms as u64));
        }
    }
    RATE_LIMIT_DEFAULT_BACKOFF
}

/// Datos públicos de mercado.
#[async_trait]
pub trait MarketData: Send + Sync {
    async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError>;
    async fn tickers_24h(&self) -> Result<Vec<Ticker24h>, ExchangeError>;
    async fn klines(
        &self,
        symbol: &str,
        interval: &str,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError>;
    async fn prices(&self, symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError>;
    /// Cotizaciones con bid, ask y último precio. Por defecto usa `prices` para brokers simulados.
    async fn quotes(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, MarketQuote>, ExchangeError> {
        let prices = self.prices(symbols).await?;
        Ok(prices
            .into_iter()
            .map(|(symbol, last)| {
                (
                    symbol,
                    MarketQuote {
                        bid: last,
                        ask: last,
                        last,
                    },
                )
            })
            .collect())
    }
    /// Tiempo restante de bloqueo por límite de API; `None` si se puede consultar.
    fn rate_limit_remaining(&self) -> Option<Duration> {
        None
    }
    async fn order_book(&self, symbol: &str, depth: usize) -> Result<OrderBook, ExchangeError>;
}

/// Ejecución de órdenes y consulta de saldos (wallet).
#[async_trait]
pub trait Broker: Send + Sync {
    /// Saldos disponibles por activo.
    async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError>;

    /// Saldo disponible (no bloqueado) del activo indicado.
    async fn free_balance(&self, asset: &str) -> Result<f64, ExchangeError>;

    /// Saldos por activo con disponible y bloqueado en órdenes abiertas.
    /// Por defecto no hay fondos bloqueados (modo papel y brokers simulados).
    async fn account_balances(&self) -> Result<BTreeMap<String, AssetBalance>, ExchangeError> {
        let balances = self.balances().await?;
        Ok(balances
            .into_iter()
            .map(|(asset, available)| {
                (
                    asset,
                    AssetBalance {
                        available,
                        in_order: 0.0,
                    },
                )
            })
            .collect())
    }

    /// Órdenes abiertas actuales del exchange. En modo papel no hay órdenes abiertas.
    async fn open_orders(&self) -> Result<Vec<OpenOrder>, ExchangeError> {
        Ok(Vec::new())
    }

    /// Coloca una orden nativa de stop loss (venta a mercado al cruzar `stop_price`).
    /// Solo los brokers live la implementan; en papel no se usa.
    async fn place_stop_loss(
        &self,
        _symbol: &str,
        _quantity: &str,
        _stop_price: &str,
        _client_order_id: &str,
    ) -> Result<ProtectionOrder, ExchangeError> {
        Err(ExchangeError::State(
            "protección nativa no disponible en este broker".to_string(),
        ))
    }

    /// Cancela una orden nativa de protección por su id.
    async fn cancel_stop_loss(&self, _symbol: &str, _order_id: &str) -> Result<(), ExchangeError> {
        Err(ExchangeError::State(
            "protección nativa no disponible en este broker".to_string(),
        ))
    }

    /// Consulta una orden nativa de protección para saber si sigue abierta o ya se ejecutó.
    async fn protection_status(
        &self,
        _symbol: &str,
        _order_id: &str,
        _reference_price: f64,
    ) -> Result<ProtectionStatus, ExchangeError> {
        Err(ExchangeError::State(
            "consulta de protección nativa no disponible en este broker".to_string(),
        ))
    }

    /// Compra a mercado. `quantity` ya debe estar formateada con el stepSize del par.
    /// El broker debe rechazar la orden antes de tocar la wallet si el libro real supera
    /// los límites de spread o deslizamiento de compra.
    async fn buy_market(
        &self,
        symbol: &str,
        quantity: &str,
        client_order_id: &str,
        limits: BuyLimits,
    ) -> Result<Fill, ExchangeError>;

    /// Venta a mercado. `quantity` ya debe estar formateada con el stepSize del par.
    async fn sell_market(
        &self,
        symbol: &str,
        quantity: &str,
        client_order_id: &str,
    ) -> Result<Fill, ExchangeError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn btc_rules() -> SymbolRules {
        SymbolRules {
            symbol: "BTC-USDC".to_string(),
            base_asset: "BTC".to_string(),
            quote_asset: "USDC".to_string(),
            status: "TRADING".to_string(),
            tick_size: "1.00".to_string(),
            step_size: "0.00000001".to_string(),
            min_qty: 0.00011042,
            max_qty: 22083.71242146,
            min_notional: 5.0,
            max_notional: Some(1_000_000_000.0),
        }
    }

    #[test]
    fn qty_rounds_down_to_bitvavo_step_and_formats_exactly() {
        let rules = btc_rules();
        let rounded = rules.round_qty_down(0.001239999);
        assert!((rounded - 0.00123999).abs() < 1e-12, "rounded={rounded}");
        assert_eq!(rules.format_qty(rounded), "0.00123999");
        assert_eq!(rules.format_qty(0.00123), "0.00123");
        assert_eq!(rules.format_qty(0.00123000), "0.00123");
        assert_eq!(rules.round_qty_down(0.000000001), 0.0);
    }

    #[test]
    fn price_rounds_to_bitvavo_tick() {
        let rules = btc_rules();
        let rounded = rules.round_price(45345.426);
        assert!((rounded - 45345.0).abs() < 1e-9, "rounded={rounded}");
        let mut cents = btc_rules();
        cents.tick_size = "0.01".to_string();
        let rounded = cents.round_price(45345.426);
        assert!((rounded - 45345.43).abs() < 1e-9, "rounded={rounded}");
    }

    #[test]
    fn zero_decimal_market_uses_whole_units() {
        let mut rules = btc_rules();
        rules.symbol = "PEPE-USDC".to_string();
        rules.base_asset = "PEPE".to_string();
        rules.tick_size = "0.00000000010".to_string();
        rules.step_size = "1".to_string();
        assert_eq!(rules.format_qty(1425011.9), "1425011");
        assert_eq!(rules.round_qty_down(1425011.9), 1425011.0);
        let price = rules.round_price(0.00000352215);
        assert!((price - 0.0000035222).abs() < 1e-15, "price={price}");
        assert_eq!(rules.format_price(0.00000352215), "0.0000035222");
        assert_eq!(rules.format_price(45345.426), "45345.426");
    }

    #[test]
    fn ban_message_and_rate_limit_delay_are_parsed() {
        assert_eq!(
            parse_ban_expires_at("Too many requests. Ban expires at 1765877160000."),
            Some(1_765_877_160_000)
        );
        assert_eq!(parse_ban_expires_at("sin ban"), None);
        let now = 1_000_000;
        let headers = RateLimitHeaders {
            remaining: Some(0),
            limit: Some(1000),
            reset_at: Some(now + 5_000),
            retry_after: Some(30),
        };
        let block = rate_limit_block(
            429,
            105,
            "Too many requests. Ban expires at 1009000.",
            &headers,
            now,
        );
        assert_eq!(block, Duration::from_millis(9_000));
        let block = rate_limit_block(429, 105, "Too many requests", &headers, now);
        assert_eq!(block, Duration::from_secs(30));
        let block = rate_limit_block(429, 0, "límite", &headers, now);
        assert_eq!(block, Duration::from_secs(30));
        let block = rate_limit_block(429, 0, "límite", &RateLimitHeaders::default(), now);
        assert_eq!(block, RATE_LIMIT_DEFAULT_BACKOFF);
        let not_limited = RateLimitHeaders {
            remaining: Some(900),
            ..headers
        };
        assert_eq!(
            rate_limit_block(400, 205, "market inválido", &not_limited, now),
            Duration::ZERO
        );
        let exhausted = RateLimitHeaders {
            remaining: Some(0),
            reset_at: Some(now + 4_000),
            ..RateLimitHeaders::default()
        };
        assert_eq!(
            quota_reset_block(&exhausted, now),
            Some(Duration::from_secs(4))
        );
    }

    #[test]
    fn rate_limit_gate_blocks_and_never_shortens() {
        let gate = RateLimitGate::new();
        assert!(gate.remaining().is_none());
        gate.block_for(Duration::from_secs(5));
        let remaining = gate.remaining().expect("bloqueo activo");
        assert!(remaining <= Duration::from_secs(5) && remaining > Duration::from_secs(4));
        gate.block_for(Duration::from_secs(1));
        let remaining = gate.remaining().expect("bloqueo activo");
        assert!(remaining > Duration::from_secs(4));
    }

    #[test]
    fn status_is_case_insensitive() {
        let mut rules = btc_rules();
        rules.status = "trading".to_string();
        assert!(rules.is_trading());
        rules.status = "halted".to_string();
        assert!(!rules.is_trading());
    }
}
