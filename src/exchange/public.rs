use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use tokio::sync::RwLock;

use crate::domain::{Candle, Ticker24h};
use crate::metrics::{duration_ms, ApiCallRecord, ApiMetrics};

use super::{
    BookLevel, ExchangeError, ExchangeInfo, MarketData, MarketQuote, OrderBook, SymbolRules,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicKind {
    Binance,
    Kraken,
    Okx,
    KuCoin,
    Bybit,
    Bitstamp,
}

impl PublicKind {
    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_lowercase().as_str() {
            "binance" => Some(Self::Binance),
            "kraken" => Some(Self::Kraken),
            "okx" => Some(Self::Okx),
            "kucoin" => Some(Self::KuCoin),
            "bybit" => Some(Self::Bybit),
            "bitstamp" => Some(Self::Bitstamp),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Binance => "binance",
            Self::Kraken => "kraken",
            Self::Okx => "okx",
            Self::KuCoin => "kucoin",
            Self::Bybit => "bybit",
            Self::Bitstamp => "bitstamp",
        }
    }

    fn base_url(self) -> &'static str {
        match self {
            Self::Binance => "https://api.binance.com",
            Self::Kraken => "https://api.kraken.com/0/public",
            Self::Okx => "https://www.okx.com",
            Self::KuCoin => "https://api.kucoin.com",
            Self::Bybit => "https://api.bybit.com",
            Self::Bitstamp => "https://www.bitstamp.net/api/v2",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Binance => "Binance",
            Self::Kraken => "Kraken",
            Self::Okx => "OKX",
            Self::KuCoin => "KuCoin",
            Self::Bybit => "Bybit",
            Self::Bitstamp => "Bitstamp",
        }
    }
}

#[derive(Debug, Default)]
struct SymbolMaps {
    to_native: HashMap<String, String>,
    to_internal: HashMap<String, String>,
}

/// Cliente de datos públicos (velas, tickers, libro) para exchanges distintos de Bitvavo.
/// Todos los símbolos internos usan el formato BASE-QUOTE y se traducen al símbolo nativo.
#[derive(Clone)]
pub struct PublicExchangeClient {
    kind: PublicKind,
    http: Client,
    base_url: String,
    metrics: ApiMetrics,
    maps: Arc<RwLock<SymbolMaps>>,
}

impl PublicExchangeClient {
    pub fn new(kind: PublicKind, metrics: ApiMetrics) -> Result<Self, ExchangeError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent("trading-crypto-bot/0.3 (paper; public market data)")
            .build()
            .map_err(|e| ExchangeError::Http(e.without_url().to_string()))?;
        Ok(Self {
            kind,
            http,
            base_url: kind.base_url().to_string(),
            metrics,
            maps: Arc::new(RwLock::new(SymbolMaps::default())),
        })
    }

    async fn get_json(
        &self,
        endpoint: &str,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Value, ExchangeError> {
        let url = format!("{}{}", self.base_url, path);
        let started_at: DateTime<Utc> = Utc::now();
        let started = Instant::now();
        let response = match self.http.get(&url).query(query).send().await {
            Ok(response) => response,
            Err(error) => {
                let message = error.without_url().to_string();
                self.record(
                    started_at,
                    endpoint,
                    started.elapsed(),
                    None,
                    false,
                    0,
                    Some(message.clone()),
                );
                return Err(ExchangeError::Http(message));
            }
        };
        let status = response.status();
        let bytes = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                let message = error.without_url().to_string();
                self.record(
                    started_at,
                    endpoint,
                    started.elapsed(),
                    Some(status.as_u16()),
                    false,
                    0,
                    Some(message.clone()),
                );
                return Err(ExchangeError::Http(message));
            }
        };
        let latency = started.elapsed();
        let size = bytes.len();
        if !status.is_success() {
            let text = truncate(&String::from_utf8_lossy(&bytes), 300);
            let message = format!("HTTP {} ({})", status.as_u16(), text);
            let parsed = serde_json::from_slice::<Value>(&bytes).ok();
            let api_message = parsed
                .as_ref()
                .and_then(api_error_message)
                .unwrap_or(message.clone());
            self.record(
                started_at,
                endpoint,
                latency,
                Some(status.as_u16()),
                false,
                size,
                Some(api_message.clone()),
            );
            return Err(ExchangeError::Api {
                status: status.as_u16(),
                code: 0,
                message: api_message,
            });
        }
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => {
                self.record(
                    started_at,
                    endpoint,
                    latency,
                    Some(status.as_u16()),
                    true,
                    size,
                    None,
                );
                Ok(value)
            }
            Err(error) => {
                let message = format!(
                    "{error} | respuesta: {}",
                    truncate(&String::from_utf8_lossy(&bytes), 200)
                );
                self.record(
                    started_at,
                    endpoint,
                    latency,
                    Some(status.as_u16()),
                    false,
                    size,
                    Some(message.clone()),
                );
                Err(ExchangeError::Parse(message))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        ts: DateTime<Utc>,
        endpoint: &str,
        elapsed: Duration,
        http_status: Option<u16>,
        ok: bool,
        bytes: usize,
        error: Option<String>,
    ) {
        self.metrics.record(ApiCallRecord {
            ts,
            endpoint: endpoint.to_string(),
            resource: Some(format!("{} (público)", self.kind.name())),
            latency_ms: duration_ms(elapsed),
            http_status,
            ok,
            bytes,
            error,
            rate_limit_remaining: None,
            rate_limit_limit: None,
            rate_limit_reset_at: None,
        });
    }

    async fn maps(&self) -> SymbolMaps {
        if self.maps.read().await.to_native.is_empty() {
            let _ = self.exchange_info().await;
        }
        let guard = self.maps.read().await;
        SymbolMaps {
            to_native: guard.to_native.clone(),
            to_internal: guard.to_internal.clone(),
        }
    }

    async fn native_symbol(&self, symbol: &str) -> String {
        let symbol = symbol.trim().to_uppercase();
        let maps = self.maps().await;
        if let Some(native) = maps.to_native.get(&symbol) {
            return native.clone();
        }
        match self.kind {
            PublicKind::Binance | PublicKind::Bybit => symbol.replace('-', ""),
            PublicKind::Bitstamp => symbol.replace('-', "").to_lowercase(),
            PublicKind::Okx | PublicKind::KuCoin => symbol,
            PublicKind::Kraken => symbol.replace('-', ""),
        }
    }

    fn canonical(base: &str, quote: &str) -> String {
        format!(
            "{}-{}",
            base.trim().to_uppercase(),
            quote.trim().to_uppercase()
        )
    }

    async fn store_maps(
        &self,
        to_native: HashMap<String, String>,
        to_internal: HashMap<String, String>,
    ) {
        let mut guard = self.maps.write().await;
        guard.to_native = to_native;
        guard.to_internal = to_internal;
    }

    async fn refresh_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        match self.kind {
            PublicKind::Binance => self.binance_exchange_info().await,
            PublicKind::Kraken => self.kraken_exchange_info().await,
            PublicKind::Okx => self.okx_exchange_info().await,
            PublicKind::KuCoin => self.kucoin_exchange_info().await,
            PublicKind::Bybit => self.bybit_exchange_info().await,
            PublicKind::Bitstamp => self.bitstamp_exchange_info().await,
        }
    }

    async fn binance_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let raw = self
            .get_json("GET /api/v3/exchangeInfo", "/api/v3/exchangeInfo", &[])
            .await?;
        let mut rules = HashMap::new();
        let mut to_native = HashMap::new();
        let mut to_internal = HashMap::new();
        for item in arr(&raw, "symbols") {
            let native = str_field(item, "symbol");
            let base = str_field(item, "baseAsset");
            let quote = str_field(item, "quoteAsset");
            if native.is_empty() || base.is_empty() || quote.is_empty() {
                continue;
            }
            let internal = Self::canonical(&base, &quote);
            let status = str_field(item, "status");
            let filter = |kind: &str| -> Option<&Value> {
                item.get("filters")
                    .and_then(Value::as_array)
                    .and_then(|list| {
                        list.iter()
                            .find(|f| f.get("filterType").and_then(Value::as_str) == Some(kind))
                    })
            };
            let price = filter("PRICE_FILTER");
            let lot = filter("LOT_SIZE");
            let market_lot = filter("MARKET_LOT_SIZE");
            let notional = filter("NOTIONAL").or_else(|| filter("MIN_NOTIONAL"));
            let tick_size = price
                .and_then(|f| str_opt(f, "tickSize"))
                .filter(|s| positive_decimal(s))
                .unwrap_or_else(|| "0.00000001".to_string());
            let step_size = lot
                .and_then(|f| str_opt(f, "stepSize"))
                .filter(|s| positive_decimal(s))
                .unwrap_or_else(|| "0.00000001".to_string());
            let min_qty = lot.and_then(|f| f64_field(f, "minQty")).unwrap_or(0.0);
            let mut max_qty = lot.and_then(|f| f64_field(f, "maxQty")).unwrap_or(0.0);
            if let Some(value) = market_lot.and_then(|f| f64_field(f, "maxQty")) {
                if value > 0.0 && (max_qty <= 0.0 || value < max_qty) {
                    max_qty = value;
                }
            }
            let min_notional = notional
                .and_then(|f| f64_field(f, "minNotional"))
                .unwrap_or(0.0);
            let max_notional = notional
                .and_then(|f| f64_field(f, "maxNotional"))
                .filter(|v| *v > 0.0);
            rules.insert(
                internal.clone(),
                SymbolRules {
                    symbol: internal.clone(),
                    base_asset: base.to_uppercase(),
                    quote_asset: quote.to_uppercase(),
                    status: status.to_uppercase(),
                    tick_size,
                    step_size,
                    min_qty,
                    max_qty,
                    min_notional,
                    max_notional,
                },
            );
            to_native.insert(internal.clone(), native.clone());
            to_internal.insert(native, internal);
        }
        self.store_maps(to_native, to_internal).await;
        Ok(ExchangeInfo { rules })
    }

    async fn kraken_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let raw = self.get_json("GET /AssetPairs", "/AssetPairs", &[]).await?;
        check_kraken_error(&raw)?;
        let result = raw
            .get("result")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut rules = HashMap::new();
        let mut to_native = HashMap::new();
        let mut to_internal = HashMap::new();
        for (key, item) in result {
            let wsname = str_field(&item, "wsname");
            let (base, quote) = match wsname.split_once('/') {
                Some((base, quote)) => {
                    (normalize_kraken_asset(base), normalize_kraken_asset(quote))
                }
                None => (
                    normalize_kraken_asset(&str_field(&item, "base")),
                    normalize_kraken_asset(&str_field(&item, "quote")),
                ),
            };
            if base.is_empty() || quote.is_empty() {
                continue;
            }
            let internal = Self::canonical(&base, &quote);
            if rules.contains_key(&internal) {
                to_internal.insert(key, internal);
                continue;
            }
            let status = str_field(&item, "status");
            let trading = status.is_empty() || status.eq_ignore_ascii_case("online");
            let lot_decimals = item
                .get("lot_decimals")
                .and_then(Value::as_u64)
                .unwrap_or(8)
                .min(18) as u32;
            let pair_decimals = item
                .get("pair_decimals")
                .and_then(Value::as_u64)
                .unwrap_or(8)
                .min(18) as u32;
            let tick_size = str_field(&item, "tick_size").trim().to_string();
            let tick_size = if positive_decimal(&tick_size) {
                tick_size
            } else {
                Decimal::new(1, pair_decimals).normalize().to_string()
            };
            let step_size = Decimal::new(1, lot_decimals).normalize().to_string();
            let min_qty = f64_field(&item, "ordermin").unwrap_or(0.0);
            let min_notional = f64_field(&item, "costmin").unwrap_or(0.0);
            rules.insert(
                internal.clone(),
                SymbolRules {
                    symbol: internal.clone(),
                    base_asset: base,
                    quote_asset: quote,
                    status: if trading {
                        "TRADING".to_string()
                    } else {
                        "OFFLINE".to_string()
                    },
                    tick_size,
                    step_size,
                    min_qty,
                    max_qty: 0.0,
                    min_notional,
                    max_notional: None,
                },
            );
            to_native.insert(internal.clone(), key.clone());
            to_internal.insert(key, internal.clone());
            if let Some(alt) = str_opt(&item, "altname") {
                to_internal.entry(alt).or_insert(internal);
            }
        }
        self.store_maps(to_native, to_internal).await;
        Ok(ExchangeInfo { rules })
    }

    async fn okx_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let raw = self
            .get_json(
                "GET /api/v5/public/instruments",
                "/api/v5/public/instruments",
                &[("instType", "SPOT".to_string())],
            )
            .await?;
        check_okx_error(&raw)?;
        let mut rules = HashMap::new();
        let mut to_native = HashMap::new();
        let mut to_internal = HashMap::new();
        for item in arr(&raw, "data") {
            let native = str_field(item, "instId");
            let base = str_field(item, "baseCcy");
            let quote = str_field(item, "quoteCcy");
            if native.is_empty() || base.is_empty() || quote.is_empty() {
                continue;
            }
            let internal = Self::canonical(&base, &quote);
            let state = str_field(item, "state");
            let tick_size = str_field(item, "tickSz");
            let step_size = str_field(item, "lotSz");
            let min_qty = f64_field(item, "minSz").unwrap_or(0.0);
            let max_qty = f64_field(item, "maxMktSz")
                .or_else(|| f64_field(item, "maxLmtSz"))
                .unwrap_or(0.0);
            rules.insert(
                internal.clone(),
                SymbolRules {
                    symbol: internal.clone(),
                    base_asset: base.to_uppercase(),
                    quote_asset: quote.to_uppercase(),
                    status: if state.eq_ignore_ascii_case("live") {
                        "TRADING".to_string()
                    } else {
                        "OFFLINE".to_string()
                    },
                    tick_size: if positive_decimal(&tick_size) {
                        tick_size
                    } else {
                        "0.00000001".to_string()
                    },
                    step_size: if positive_decimal(&step_size) {
                        step_size
                    } else {
                        "0.00000001".to_string()
                    },
                    min_qty,
                    max_qty,
                    min_notional: 0.0,
                    max_notional: None,
                },
            );
            to_native.insert(internal.clone(), native.clone());
            to_internal.insert(native, internal);
        }
        self.store_maps(to_native, to_internal).await;
        Ok(ExchangeInfo { rules })
    }

    async fn kucoin_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let raw = self
            .get_json("GET /api/v2/symbols", "/api/v2/symbols", &[])
            .await?;
        check_kucoin_error(&raw)?;
        let mut rules = HashMap::new();
        let mut to_native = HashMap::new();
        let mut to_internal = HashMap::new();
        for item in raw
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let native = str_field(item, "symbol");
            let base = str_field(item, "baseCurrency");
            let quote = str_field(item, "quoteCurrency");
            if native.is_empty() || base.is_empty() || quote.is_empty() {
                continue;
            }
            let internal = Self::canonical(&base, &quote);
            let enabled = item
                .get("enableTrading")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let tick_size = str_field(item, "priceIncrement");
            let step_size = str_field(item, "baseIncrement");
            let min_qty = f64_field(item, "baseMinSize").unwrap_or(0.0);
            let max_qty = f64_field(item, "baseMaxSize").unwrap_or(0.0);
            let min_notional = f64_field(item, "quoteMinSize").unwrap_or(0.0);
            let max_notional = f64_field(item, "quoteMaxSize").filter(|v| *v > 0.0);
            rules.insert(
                internal.clone(),
                SymbolRules {
                    symbol: internal.clone(),
                    base_asset: base.to_uppercase(),
                    quote_asset: quote.to_uppercase(),
                    status: if enabled {
                        "TRADING".to_string()
                    } else {
                        "OFFLINE".to_string()
                    },
                    tick_size: if positive_decimal(&tick_size) {
                        tick_size
                    } else {
                        "0.00000001".to_string()
                    },
                    step_size: if positive_decimal(&step_size) {
                        step_size
                    } else {
                        "0.00000001".to_string()
                    },
                    min_qty,
                    max_qty,
                    min_notional,
                    max_notional,
                },
            );
            to_native.insert(internal.clone(), native.clone());
            to_internal.insert(native, internal);
        }
        self.store_maps(to_native, to_internal).await;
        Ok(ExchangeInfo { rules })
    }

    async fn bybit_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let mut raw_items: Vec<Value> = Vec::new();
        let mut cursor = String::new();
        for _ in 0..10 {
            let mut query = vec![
                ("category", "spot".to_string()),
                ("limit", "1000".to_string()),
            ];
            if !cursor.is_empty() {
                query.push(("cursor", cursor.clone()));
            }
            let raw = self
                .get_json(
                    "GET /v5/market/instruments-info",
                    "/v5/market/instruments-info",
                    &query,
                )
                .await?;
            check_bybit_error(&raw)?;
            let result = raw.get("result");
            if let Some(list) = result.and_then(|r| r.get("list")).and_then(Value::as_array) {
                raw_items.extend(list.iter().cloned());
            }
            let next = result
                .and_then(|r| r.get("nextPageCursor"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if next.is_empty() || next == cursor {
                break;
            }
            cursor = next;
        }
        let mut rules = HashMap::new();
        let mut to_native = HashMap::new();
        let mut to_internal = HashMap::new();
        for item in &raw_items {
            let native = str_field(item, "symbol");
            let base = str_field(item, "baseCoin");
            let quote = str_field(item, "quoteCoin");
            if native.is_empty() || base.is_empty() || quote.is_empty() {
                continue;
            }
            let internal = Self::canonical(&base, &quote);
            let status = str_field(item, "status");
            let lot = item.get("lotSizeFilter");
            let price = item.get("priceFilter");
            let tick_size = price
                .and_then(|p| str_opt(p, "tickSize"))
                .unwrap_or_default();
            let step_size = lot
                .and_then(|l| str_opt(l, "basePrecision"))
                .unwrap_or_default();
            let min_qty = lot.and_then(|l| f64_field(l, "minOrderQty")).unwrap_or(0.0);
            let max_qty = lot.and_then(|l| f64_field(l, "maxOrderQty")).unwrap_or(0.0);
            let min_notional = lot.and_then(|l| f64_field(l, "minOrderAmt")).unwrap_or(0.0);
            let max_notional = lot
                .and_then(|l| f64_field(l, "maxOrderAmt"))
                .filter(|v| *v > 0.0);
            rules.insert(
                internal.clone(),
                SymbolRules {
                    symbol: internal.clone(),
                    base_asset: base.to_uppercase(),
                    quote_asset: quote.to_uppercase(),
                    status: if status.eq_ignore_ascii_case("Trading") {
                        "TRADING".to_string()
                    } else {
                        "OFFLINE".to_string()
                    },
                    tick_size: if positive_decimal(&tick_size) {
                        tick_size
                    } else {
                        "0.00000001".to_string()
                    },
                    step_size: if positive_decimal(&step_size) {
                        step_size
                    } else {
                        "0.00000001".to_string()
                    },
                    min_qty,
                    max_qty,
                    min_notional,
                    max_notional,
                },
            );
            to_native.insert(internal.clone(), native.clone());
            to_internal.insert(native, internal);
        }
        self.store_maps(to_native, to_internal).await;
        Ok(ExchangeInfo { rules })
    }

    async fn bitstamp_exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let raw = self
            .get_json("GET /trading-pairs-info/", "/trading-pairs-info/", &[])
            .await?;
        let mut rules = HashMap::new();
        let mut to_native = HashMap::new();
        let mut to_internal = HashMap::new();
        for item in raw.as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let name = str_field(item, "name");
            let Some((base, quote)) = name.split_once('/') else {
                continue;
            };
            let native = str_field(item, "url_symbol").to_lowercase();
            if native.is_empty() || base.is_empty() || quote.is_empty() {
                continue;
            }
            let internal = Self::canonical(base, quote);
            let trading = str_field(item, "trading").eq_ignore_ascii_case("Enabled")
                && str_field(item, "instant_and_market_orders").eq_ignore_ascii_case("Enabled");
            let base_dec = item
                .get("base_decimals")
                .and_then(Value::as_u64)
                .unwrap_or(8)
                .min(18) as u32;
            let counter_dec = item
                .get("counter_decimals")
                .and_then(Value::as_u64)
                .unwrap_or(8)
                .min(18) as u32;
            let min_notional = str_field(item, "minimum_order")
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            rules.insert(
                internal.clone(),
                SymbolRules {
                    symbol: internal.clone(),
                    base_asset: base.to_uppercase(),
                    quote_asset: quote.to_uppercase(),
                    status: if trading {
                        "TRADING".to_string()
                    } else {
                        "OFFLINE".to_string()
                    },
                    tick_size: Decimal::new(1, counter_dec).normalize().to_string(),
                    step_size: Decimal::new(1, base_dec).normalize().to_string(),
                    min_qty: 0.0,
                    max_qty: 0.0,
                    min_notional,
                    max_notional: None,
                },
            );
            to_native.insert(internal.clone(), native.clone());
            to_internal.insert(native, internal);
        }
        self.store_maps(to_native, to_internal).await;
        Ok(ExchangeInfo { rules })
    }

    async fn tickers_for_kind(&self) -> Result<Vec<Ticker24h>, ExchangeError> {
        let maps = self.maps().await;
        match self.kind {
            PublicKind::Binance => {
                let raw = self
                    .get_json("GET /api/v3/ticker/24hr", "/api/v3/ticker/24hr", &[])
                    .await?;
                let mut out = Vec::new();
                for item in raw.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let native = str_field(item, "symbol");
                    let Some(internal) = maps.to_internal.get(&native) else {
                        continue;
                    };
                    let Some(last) = f64_field(item, "lastPrice") else {
                        continue;
                    };
                    if last <= 0.0 {
                        continue;
                    }
                    out.push(Ticker24h {
                        symbol: internal.clone(),
                        last_price: last,
                        price_change_percent: f64_field(item, "priceChangePercent").unwrap_or(0.0),
                        quote_volume: f64_field(item, "quoteVolume").unwrap_or(0.0),
                        high_price: f64_field(item, "highPrice").unwrap_or(last),
                        low_price: f64_field(item, "lowPrice").unwrap_or(last),
                        base_volume: f64_field(item, "volume").unwrap_or(0.0),
                        bid: f64_field(item, "bidPrice").unwrap_or(0.0),
                        ask: f64_field(item, "askPrice").unwrap_or(0.0),
                    });
                }
                Ok(out)
            }
            PublicKind::Kraken => {
                let raw = self.get_json("GET /Ticker", "/Ticker", &[]).await?;
                check_kraken_error(&raw)?;
                let result = raw
                    .get("result")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut out = Vec::new();
                for (key, item) in result {
                    let Some(internal) = maps.to_internal.get(&key) else {
                        continue;
                    };
                    let Some(last) = first_number(item.get("c")).or_else(|| {
                        item.get("c")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first())
                            .and_then(val_f64)
                    }) else {
                        continue;
                    };
                    if last <= 0.0 {
                        continue;
                    }
                    let bid = item
                        .get("b")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(val_f64)
                        .unwrap_or(last);
                    let ask = item
                        .get("a")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(val_f64)
                        .unwrap_or(last);
                    let open = item
                        .get("o")
                        .and_then(val_f64)
                        .filter(|v| *v > 0.0)
                        .unwrap_or(last);
                    let volume = item
                        .get("v")
                        .and_then(Value::as_array)
                        .and_then(|a| a.get(1))
                        .and_then(val_f64)
                        .unwrap_or(0.0);
                    let vwap = item
                        .get("p")
                        .and_then(Value::as_array)
                        .and_then(|a| a.get(1))
                        .and_then(val_f64)
                        .unwrap_or(last);
                    let high = item
                        .get("h")
                        .and_then(Value::as_array)
                        .and_then(|a| a.get(1))
                        .and_then(val_f64)
                        .unwrap_or(last);
                    let low = item
                        .get("l")
                        .and_then(Value::as_array)
                        .and_then(|a| a.get(1))
                        .and_then(val_f64)
                        .unwrap_or(last);
                    out.push(Ticker24h {
                        symbol: internal.clone(),
                        last_price: last,
                        price_change_percent: if open > 0.0 {
                            (last / open - 1.0) * 100.0
                        } else {
                            0.0
                        },
                        quote_volume: volume * vwap,
                        high_price: high,
                        low_price: low,
                        base_volume: volume,
                        bid,
                        ask,
                    });
                }
                Ok(out)
            }
            PublicKind::Okx => {
                let raw = self
                    .get_json(
                        "GET /api/v5/market/tickers",
                        "/api/v5/market/tickers",
                        &[("instType", "SPOT".to_string())],
                    )
                    .await?;
                check_okx_error(&raw)?;
                let mut out = Vec::new();
                for item in arr(&raw, "data") {
                    let native = str_field(item, "instId");
                    let Some(internal) = maps.to_internal.get(&native) else {
                        continue;
                    };
                    let Some(last) = f64_field(item, "last") else {
                        continue;
                    };
                    if last <= 0.0 {
                        continue;
                    }
                    let open = f64_field(item, "open24h").unwrap_or(last);
                    out.push(Ticker24h {
                        symbol: internal.clone(),
                        last_price: last,
                        price_change_percent: if open > 0.0 {
                            (last / open - 1.0) * 100.0
                        } else {
                            0.0
                        },
                        quote_volume: f64_field(item, "volCcy24h").unwrap_or(0.0),
                        high_price: f64_field(item, "high24h").unwrap_or(last),
                        low_price: f64_field(item, "low24h").unwrap_or(last),
                        base_volume: f64_field(item, "vol24h").unwrap_or(0.0),
                        bid: f64_field(item, "bidPx").unwrap_or(0.0),
                        ask: f64_field(item, "askPx").unwrap_or(0.0),
                    });
                }
                Ok(out)
            }
            PublicKind::KuCoin => {
                let raw = self
                    .get_json(
                        "GET /api/v1/market/allTickers",
                        "/api/v1/market/allTickers",
                        &[],
                    )
                    .await?;
                check_kucoin_error(&raw)?;
                let mut out = Vec::new();
                let tickers = raw
                    .get("data")
                    .and_then(|d| d.get("ticker"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for item in tickers {
                    let native = str_field(item, "symbol");
                    let Some(internal) = maps.to_internal.get(&native) else {
                        continue;
                    };
                    let Some(last) = f64_field(item, "last") else {
                        continue;
                    };
                    if last <= 0.0 {
                        continue;
                    }
                    let change = f64_field(item, "changeRate").unwrap_or(0.0) * 100.0;
                    out.push(Ticker24h {
                        symbol: internal.clone(),
                        last_price: last,
                        price_change_percent: change,
                        quote_volume: f64_field(item, "volValue").unwrap_or(0.0),
                        high_price: f64_field(item, "high").unwrap_or(last),
                        low_price: f64_field(item, "low").unwrap_or(last),
                        base_volume: f64_field(item, "vol").unwrap_or(0.0),
                        bid: f64_field(item, "buy").unwrap_or(0.0),
                        ask: f64_field(item, "sell").unwrap_or(0.0),
                    });
                }
                Ok(out)
            }
            PublicKind::Bybit => {
                let raw = self
                    .get_json(
                        "GET /v5/market/tickers",
                        "/v5/market/tickers",
                        &[("category", "spot".to_string())],
                    )
                    .await?;
                check_bybit_error(&raw)?;
                let mut out = Vec::new();
                let list = raw
                    .get("result")
                    .and_then(|r| r.get("list"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for item in list {
                    let native = str_field(item, "symbol");
                    let Some(internal) = maps.to_internal.get(&native) else {
                        continue;
                    };
                    let Some(last) = f64_field(item, "lastPrice") else {
                        continue;
                    };
                    if last <= 0.0 {
                        continue;
                    }
                    let change = f64_field(item, "price24hPcnt").unwrap_or(0.0) * 100.0;
                    out.push(Ticker24h {
                        symbol: internal.clone(),
                        last_price: last,
                        price_change_percent: change,
                        quote_volume: f64_field(item, "turnover24h").unwrap_or(0.0),
                        high_price: f64_field(item, "highPrice24h").unwrap_or(last),
                        low_price: f64_field(item, "lowPrice24h").unwrap_or(last),
                        base_volume: f64_field(item, "volume24h").unwrap_or(0.0),
                        bid: f64_field(item, "bid1Price").unwrap_or(0.0),
                        ask: f64_field(item, "ask1Price").unwrap_or(0.0),
                    });
                }
                Ok(out)
            }
            PublicKind::Bitstamp => {
                let raw = self.get_json("GET /ticker/", "/ticker/", &[]).await?;
                let mut out = Vec::new();
                for item in raw.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let pair = str_field(item, "pair");
                    let internal = pair.replace('/', "-").to_uppercase();
                    if !maps.to_native.contains_key(&internal) {
                        continue;
                    }
                    let Some(last) = f64_field(item, "last") else {
                        continue;
                    };
                    if last <= 0.0 {
                        continue;
                    }
                    let open = f64_field(item, "open_24")
                        .or_else(|| f64_field(item, "open"))
                        .unwrap_or(last);
                    let volume = f64_field(item, "volume").unwrap_or(0.0);
                    let vwap = f64_field(item, "vwap").unwrap_or(last);
                    let change = f64_field(item, "percent_change_24").unwrap_or(if open > 0.0 {
                        (last / open - 1.0) * 100.0
                    } else {
                        0.0
                    });
                    out.push(Ticker24h {
                        symbol: internal,
                        last_price: last,
                        price_change_percent: change,
                        quote_volume: volume * vwap,
                        high_price: f64_field(item, "high").unwrap_or(last),
                        low_price: f64_field(item, "low").unwrap_or(last),
                        base_volume: volume,
                        bid: f64_field(item, "bid").unwrap_or(0.0),
                        ask: f64_field(item, "ask").unwrap_or(0.0),
                    });
                }
                Ok(out)
            }
        }
    }

    async fn klines_for_kind(
        &self,
        symbol: &str,
        interval: &str,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError> {
        let native = self.native_symbol(symbol).await;
        match self.kind {
            PublicKind::Binance => {
                let step_ms = interval_ms(interval).ok_or_else(|| {
                    ExchangeError::Parse(format!("intervalo no soportado en Binance: {interval}"))
                })?;
                let limit = limit.clamp(1, 1000);
                let raw = self
                    .get_json(
                        "GET /api/v3/klines",
                        "/api/v3/klines",
                        &[
                            ("symbol", native),
                            ("interval", interval.to_string()),
                            ("limit", limit.to_string()),
                        ],
                    )
                    .await?;
                let mut candles = Vec::new();
                for row in raw.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let Some(items) = row.as_array() else {
                        continue;
                    };
                    let open = items.get(1).and_then(val_f64);
                    let high = items.get(2).and_then(val_f64);
                    let low = items.get(3).and_then(val_f64);
                    let close = items.get(4).and_then(val_f64);
                    let volume = items.get(5).and_then(val_f64).unwrap_or(0.0);
                    let start = items.first().and_then(val_u64).unwrap_or(0);
                    let close_time = items
                        .get(6)
                        .and_then(val_u64)
                        .unwrap_or(start + step_ms - 1);
                    if let (Some(open), Some(high), Some(low), Some(close)) =
                        (open, high, low, close)
                    {
                        if open > 0.0 && high > 0.0 && low > 0.0 && close > 0.0 {
                            candles.push(Candle {
                                open,
                                high,
                                low,
                                close,
                                volume,
                                close_time,
                            });
                        }
                    }
                }
                candles.sort_by_key(|c| c.close_time);
                Ok(candles)
            }
            PublicKind::Kraken => {
                let minutes = match interval {
                    "1m" => 1,
                    "5m" => 5,
                    "15m" => 15,
                    "30m" => 30,
                    "1h" => 60,
                    "4h" => 240,
                    "1d" => 1440,
                    _ => return Err(ExchangeError::Parse(format!("intervalo no soportado en Kraken: {interval} (usa 1m, 5m, 15m, 30m, 1h, 4h o 1d)"))),
                };
                let step_ms = minutes * 60_000;
                let raw = self
                    .get_json(
                        "GET /OHLC",
                        "/OHLC",
                        &[("pair", native), ("interval", minutes.to_string())],
                    )
                    .await?;
                check_kraken_error(&raw)?;
                let mut candles = Vec::new();
                if let Some(result) = raw.get("result").and_then(Value::as_object) {
                    for (key, value) in result {
                        if key == "last" {
                            continue;
                        }
                        for row in value.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                            let Some(items) = row.as_array() else {
                                continue;
                            };
                            let ts = items.first().and_then(val_u64).unwrap_or(0);
                            let open = items.get(1).and_then(val_f64);
                            let high = items.get(2).and_then(val_f64);
                            let low = items.get(3).and_then(val_f64);
                            let close = items.get(4).and_then(val_f64);
                            let volume = items.get(6).and_then(val_f64).unwrap_or(0.0);
                            if let (Some(open), Some(high), Some(low), Some(close)) =
                                (open, high, low, close)
                            {
                                if open > 0.0 && high > 0.0 && low > 0.0 && close > 0.0 {
                                    candles.push(Candle {
                                        open,
                                        high,
                                        low,
                                        close,
                                        volume,
                                        close_time: ts
                                            .saturating_mul(1000)
                                            .saturating_add(step_ms)
                                            .saturating_sub(1),
                                    });
                                }
                            }
                        }
                    }
                }
                candles.sort_by_key(|c| c.close_time);
                if candles.len() > limit {
                    candles = candles[candles.len() - limit..].to_vec();
                }
                Ok(candles)
            }
            PublicKind::Okx => {
                let bar = match interval {
                    "1m" => "1m",
                    "5m" => "5m",
                    "15m" => "15m",
                    "30m" => "30m",
                    "1h" => "1H",
                    "2h" => "2H",
                    "4h" => "4H",
                    "6h" => "6H",
                    "12h" => "12H",
                    "1d" => "1D",
                    _ => {
                        return Err(ExchangeError::Parse(format!(
                            "intervalo no soportado en OKX: {interval}"
                        )))
                    }
                };
                let step_ms = interval_ms(interval).unwrap_or(3_600_000);
                let limit = limit.clamp(1, 300);
                let raw = self
                    .get_json(
                        "GET /api/v5/market/candles",
                        "/api/v5/market/candles",
                        &[
                            ("instId", native),
                            ("bar", bar.to_string()),
                            ("limit", limit.to_string()),
                        ],
                    )
                    .await?;
                check_okx_error(&raw)?;
                let mut candles = Vec::new();
                for row in arr(&raw, "data") {
                    let Some(items) = row.as_array() else {
                        continue;
                    };
                    let ts = items.first().and_then(val_u64).unwrap_or(0);
                    let open = items.get(1).and_then(val_f64);
                    let high = items.get(2).and_then(val_f64);
                    let low = items.get(3).and_then(val_f64);
                    let close = items.get(4).and_then(val_f64);
                    let volume = items.get(5).and_then(val_f64).unwrap_or(0.0);
                    if let (Some(open), Some(high), Some(low), Some(close)) =
                        (open, high, low, close)
                    {
                        if open > 0.0 && high > 0.0 && low > 0.0 && close > 0.0 {
                            candles.push(Candle {
                                open,
                                high,
                                low,
                                close,
                                volume,
                                close_time: ts.saturating_add(step_ms).saturating_sub(1),
                            });
                        }
                    }
                }
                candles.sort_by_key(|c| c.close_time);
                Ok(candles)
            }
            PublicKind::KuCoin => {
                let kind = match interval {
                    "1m" => "1min",
                    "5m" => "5min",
                    "15m" => "15min",
                    "30m" => "30min",
                    "1h" => "1hour",
                    "2h" => "2hour",
                    "4h" => "4hour",
                    "6h" => "6hour",
                    "8h" => "8hour",
                    "12h" => "12hour",
                    "1d" => "1day",
                    _ => {
                        return Err(ExchangeError::Parse(format!(
                            "intervalo no soportado en KuCoin: {interval}"
                        )))
                    }
                };
                let step_ms = interval_ms(interval).unwrap_or(3_600_000);
                let raw = self
                    .get_json(
                        "GET /api/v1/market/candles",
                        "/api/v1/market/candles",
                        &[("type", kind.to_string()), ("symbol", native)],
                    )
                    .await?;
                check_kucoin_error(&raw)?;
                let mut candles = Vec::new();
                for row in raw
                    .get("data")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[])
                {
                    let Some(items) = row.as_array() else {
                        continue;
                    };
                    let ts = items
                        .first()
                        .and_then(val_u64)
                        .unwrap_or(0)
                        .saturating_mul(1000);
                    let open = items.get(1).and_then(val_f64);
                    let close = items.get(2).and_then(val_f64);
                    let high = items.get(3).and_then(val_f64);
                    let low = items.get(4).and_then(val_f64);
                    let volume = items.get(5).and_then(val_f64).unwrap_or(0.0);
                    if let (Some(open), Some(high), Some(low), Some(close)) =
                        (open, high, low, close)
                    {
                        if open > 0.0 && high > 0.0 && low > 0.0 && close > 0.0 {
                            candles.push(Candle {
                                open,
                                high,
                                low,
                                close,
                                volume,
                                close_time: ts.saturating_add(step_ms).saturating_sub(1),
                            });
                        }
                    }
                }
                candles.sort_by_key(|c| c.close_time);
                if candles.len() > limit {
                    candles = candles[candles.len() - limit..].to_vec();
                }
                Ok(candles)
            }
            PublicKind::Bybit => {
                let interval_arg = match interval {
                    "1m" => "1",
                    "5m" => "5",
                    "15m" => "15",
                    "30m" => "30",
                    "1h" => "60",
                    "2h" => "120",
                    "4h" => "240",
                    "6h" => "360",
                    "12h" => "720",
                    "1d" => "D",
                    _ => {
                        return Err(ExchangeError::Parse(format!(
                            "intervalo no soportado en Bybit: {interval}"
                        )))
                    }
                };
                let step_ms = interval_ms(interval).unwrap_or(3_600_000);
                let limit = limit.clamp(1, 1000);
                let raw = self
                    .get_json(
                        "GET /v5/market/kline",
                        "/v5/market/kline",
                        &[
                            ("category", "spot".to_string()),
                            ("symbol", native),
                            ("interval", interval_arg.to_string()),
                            ("limit", limit.to_string()),
                        ],
                    )
                    .await?;
                check_bybit_error(&raw)?;
                let mut candles = Vec::new();
                let list = raw
                    .get("result")
                    .and_then(|r| r.get("list"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for row in list {
                    let Some(items) = row.as_array() else {
                        continue;
                    };
                    let ts = items.first().and_then(val_u64).unwrap_or(0);
                    let open = items.get(1).and_then(val_f64);
                    let high = items.get(2).and_then(val_f64);
                    let low = items.get(3).and_then(val_f64);
                    let close = items.get(4).and_then(val_f64);
                    let volume = items.get(5).and_then(val_f64).unwrap_or(0.0);
                    if let (Some(open), Some(high), Some(low), Some(close)) =
                        (open, high, low, close)
                    {
                        if open > 0.0 && high > 0.0 && low > 0.0 && close > 0.0 {
                            candles.push(Candle {
                                open,
                                high,
                                low,
                                close,
                                volume,
                                close_time: ts.saturating_add(step_ms).saturating_sub(1),
                            });
                        }
                    }
                }
                candles.sort_by_key(|c| c.close_time);
                Ok(candles)
            }
            PublicKind::Bitstamp => {
                let step = match interval {
                    "1m" => 60,
                    "5m" => 300,
                    "15m" => 900,
                    "30m" => 1800,
                    "1h" => 3600,
                    "2h" => 7200,
                    "4h" => 14400,
                    "6h" => 21600,
                    "12h" => 43200,
                    "1d" => 86400,
                    _ => {
                        return Err(ExchangeError::Parse(format!(
                            "intervalo no soportado en Bitstamp: {interval}"
                        )))
                    }
                };
                let step_ms = step * 1000;
                let limit = limit.clamp(1, 1000);
                let raw = self
                    .get_json(
                        "GET /ohlc/{pair}/",
                        &format!("/ohlc/{native}/"),
                        &[("step", step.to_string()), ("limit", limit.to_string())],
                    )
                    .await?;
                let mut candles = Vec::new();
                let rows = raw
                    .get("data")
                    .and_then(|d| d.get("ohlc"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for item in rows {
                    let ts = item
                        .get("timestamp")
                        .and_then(val_u64)
                        .unwrap_or(0)
                        .saturating_mul(1000);
                    let open = item.get("open").and_then(val_f64);
                    let high = item.get("high").and_then(val_f64);
                    let low = item.get("low").and_then(val_f64);
                    let close = item.get("close").and_then(val_f64);
                    let volume = item.get("volume").and_then(val_f64).unwrap_or(0.0);
                    if let (Some(open), Some(high), Some(low), Some(close)) =
                        (open, high, low, close)
                    {
                        if open > 0.0 && high > 0.0 && low > 0.0 && close > 0.0 {
                            candles.push(Candle {
                                open,
                                high,
                                low,
                                close,
                                volume,
                                close_time: ts.saturating_add(step_ms).saturating_sub(1),
                            });
                        }
                    }
                }
                candles.sort_by_key(|c| c.close_time);
                Ok(candles)
            }
        }
    }

    async fn quotes_for_kind(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, MarketQuote>, ExchangeError> {
        let mut out = HashMap::new();
        if symbols.is_empty() {
            return Ok(out);
        }
        if symbols.len() <= 6 {
            for symbol in symbols {
                match self.kind {
                    PublicKind::Binance => {
                        let native = self.native_symbol(symbol).await;
                        let raw = self
                            .get_json(
                                "GET /api/v3/ticker/24hr",
                                "/api/v3/ticker/24hr",
                                &[("symbol", native)],
                            )
                            .await?;
                        let bid = f64_field(&raw, "bidPrice").unwrap_or(0.0);
                        let ask = f64_field(&raw, "askPrice").unwrap_or(0.0);
                        let last = f64_field(&raw, "lastPrice")
                            .filter(|value| *value > 0.0)
                            .unwrap_or(if bid > 0.0 && ask > 0.0 {
                                (bid + ask) / 2.0
                            } else {
                                bid.max(ask)
                            });
                        if last > 0.0 {
                            out.insert(
                                symbol.clone(),
                                MarketQuote {
                                    bid: if bid > 0.0 { bid } else { last },
                                    ask: if ask > 0.0 { ask } else { last },
                                    last,
                                },
                            );
                        }
                    }
                    PublicKind::Kraken => {
                        let native = self.native_symbol(symbol).await;
                        let raw = self
                            .get_json("GET /Ticker", "/Ticker", &[("pair", native)])
                            .await?;
                        check_kraken_error(&raw)?;
                        if let Some(item) = raw
                            .get("result")
                            .and_then(Value::as_object)
                            .and_then(|o| o.values().next())
                        {
                            let last = item
                                .get("c")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(val_f64);
                            let bid = item
                                .get("b")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(val_f64);
                            let ask = item
                                .get("a")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(val_f64);
                            if let Some(last) = last.filter(|v| *v > 0.0) {
                                out.insert(
                                    symbol.clone(),
                                    MarketQuote {
                                        bid: bid.unwrap_or(last),
                                        ask: ask.unwrap_or(last),
                                        last,
                                    },
                                );
                            }
                        }
                    }
                    PublicKind::Okx => {
                        let native = self.native_symbol(symbol).await;
                        let raw = self
                            .get_json(
                                "GET /api/v5/market/ticker",
                                "/api/v5/market/ticker",
                                &[("instId", native)],
                            )
                            .await?;
                        check_okx_error(&raw)?;
                        if let Some(item) = arr(&raw, "data").first() {
                            if let Some(last) = f64_field(item, "last").filter(|v| *v > 0.0) {
                                out.insert(
                                    symbol.clone(),
                                    MarketQuote {
                                        bid: f64_field(item, "bidPx").unwrap_or(last),
                                        ask: f64_field(item, "askPx").unwrap_or(last),
                                        last,
                                    },
                                );
                            }
                        }
                    }
                    PublicKind::KuCoin => {
                        let native = self.native_symbol(symbol).await;
                        let raw = self
                            .get_json(
                                "GET /api/v1/market/orderbook/level1",
                                "/api/v1/market/orderbook/level1",
                                &[("symbol", native)],
                            )
                            .await?;
                        check_kucoin_error(&raw)?;
                        if let Some(item) = raw.get("data") {
                            let bid = f64_field(item, "bestBid").unwrap_or(0.0);
                            let ask = f64_field(item, "bestAsk").unwrap_or(0.0);
                            let last =
                                f64_field(item, "price").unwrap_or(if bid > 0.0 && ask > 0.0 {
                                    (bid + ask) / 2.0
                                } else {
                                    bid
                                });
                            if last > 0.0 {
                                out.insert(
                                    symbol.clone(),
                                    MarketQuote {
                                        bid: if bid > 0.0 { bid } else { last },
                                        ask: if ask > 0.0 { ask } else { last },
                                        last,
                                    },
                                );
                            }
                        }
                    }
                    PublicKind::Bybit => {
                        let native = self.native_symbol(symbol).await;
                        let raw = self
                            .get_json(
                                "GET /v5/market/tickers",
                                "/v5/market/tickers",
                                &[("category", "spot".to_string()), ("symbol", native)],
                            )
                            .await?;
                        check_bybit_error(&raw)?;
                        if let Some(item) = raw
                            .get("result")
                            .and_then(|r| r.get("list"))
                            .and_then(Value::as_array)
                            .and_then(|list| list.first())
                        {
                            if let Some(last) = f64_field(item, "lastPrice").filter(|v| *v > 0.0) {
                                out.insert(
                                    symbol.clone(),
                                    MarketQuote {
                                        bid: f64_field(item, "bid1Price").unwrap_or(last),
                                        ask: f64_field(item, "ask1Price").unwrap_or(last),
                                        last,
                                    },
                                );
                            }
                        }
                    }
                    PublicKind::Bitstamp => {
                        let native = self.native_symbol(symbol).await;
                        let raw = self
                            .get_json("GET /ticker/{pair}/", &format!("/ticker/{native}/"), &[])
                            .await?;
                        if let Some(last) = f64_field(&raw, "last").filter(|v| *v > 0.0) {
                            let bid = f64_field(&raw, "bid").unwrap_or(last);
                            let ask = f64_field(&raw, "ask").unwrap_or(last);
                            out.insert(symbol.clone(), MarketQuote { bid, ask, last });
                        }
                    }
                }
            }
            return Ok(out);
        }
        let tickers = self.tickers_for_kind().await?;
        let wanted: HashSet<&str> = symbols.iter().map(String::as_str).collect();
        for ticker in tickers {
            if !wanted.contains(ticker.symbol.as_str()) {
                continue;
            }
            let last = ticker.last_price;
            if last <= 0.0 || !last.is_finite() {
                continue;
            }
            let bid = if ticker.bid > 0.0 { ticker.bid } else { last };
            let ask = if ticker.ask > 0.0 { ticker.ask } else { last };
            out.insert(ticker.symbol, MarketQuote { bid, ask, last });
        }
        Ok(out)
    }

    async fn book_for_kind(&self, symbol: &str, depth: usize) -> Result<OrderBook, ExchangeError> {
        let native = self.native_symbol(symbol).await;
        match self.kind {
            PublicKind::Binance => {
                let allowed = [5usize, 10, 20, 50, 100, 200, 500, 1000, 5000];
                let limit = allowed
                    .iter()
                    .copied()
                    .find(|value| *value >= depth)
                    .unwrap_or(100);
                let raw = self
                    .get_json(
                        "GET /api/v3/depth",
                        "/api/v3/depth",
                        &[("symbol", native), ("limit", limit.to_string())],
                    )
                    .await?;
                Ok(OrderBook {
                    bids: parse_levels(raw.get("bids"), 2),
                    asks: parse_levels(raw.get("asks"), 2),
                })
            }
            PublicKind::Kraken => {
                let count = depth.clamp(1, 500);
                let raw = self
                    .get_json(
                        "GET /Depth",
                        "/Depth",
                        &[("pair", native), ("count", count.to_string())],
                    )
                    .await?;
                check_kraken_error(&raw)?;
                let item = raw
                    .get("result")
                    .and_then(Value::as_object)
                    .and_then(|o| o.values().next());
                Ok(OrderBook {
                    bids: item
                        .map(|i| parse_levels(i.get("bids"), 2))
                        .unwrap_or_default(),
                    asks: item
                        .map(|i| parse_levels(i.get("asks"), 2))
                        .unwrap_or_default(),
                })
            }
            PublicKind::Okx => {
                let sz = depth.clamp(1, 400);
                let raw = self
                    .get_json(
                        "GET /api/v5/market/books",
                        "/api/v5/market/books",
                        &[("instId", native), ("sz", sz.to_string())],
                    )
                    .await?;
                check_okx_error(&raw)?;
                let item = arr(&raw, "data").first();
                Ok(OrderBook {
                    bids: item
                        .map(|i| parse_levels(i.get("bids"), 2))
                        .unwrap_or_default(),
                    asks: item
                        .map(|i| parse_levels(i.get("asks"), 2))
                        .unwrap_or_default(),
                })
            }
            PublicKind::KuCoin => {
                let raw = self
                    .get_json(
                        "GET /api/v1/market/orderbook/level2_100",
                        "/api/v1/market/orderbook/level2_100",
                        &[("symbol", native)],
                    )
                    .await?;
                check_kucoin_error(&raw)?;
                let item = raw.get("data");
                Ok(OrderBook {
                    bids: item
                        .map(|i| parse_levels(i.get("bids"), 2))
                        .unwrap_or_default(),
                    asks: item
                        .map(|i| parse_levels(i.get("asks"), 2))
                        .unwrap_or_default(),
                })
            }
            PublicKind::Bybit => {
                let limit = depth.clamp(1, 200);
                let raw = self
                    .get_json(
                        "GET /v5/market/orderbook",
                        "/v5/market/orderbook",
                        &[
                            ("category", "spot".to_string()),
                            ("symbol", native),
                            ("limit", limit.to_string()),
                        ],
                    )
                    .await?;
                check_bybit_error(&raw)?;
                let result = raw.get("result");
                Ok(OrderBook {
                    bids: result
                        .map(|r| parse_levels(r.get("b"), 2))
                        .unwrap_or_default(),
                    asks: result
                        .map(|r| parse_levels(r.get("a"), 2))
                        .unwrap_or_default(),
                })
            }
            PublicKind::Bitstamp => {
                let raw = self
                    .get_json(
                        "GET /order_book/{pair}/",
                        &format!("/order_book/{native}/"),
                        &[("group", "1".to_string())],
                    )
                    .await?;
                let mut book = OrderBook {
                    bids: parse_levels(raw.get("bids"), 2),
                    asks: parse_levels(raw.get("asks"), 2),
                };
                book.bids.truncate(depth.clamp(1, 1000));
                book.asks.truncate(depth.clamp(1, 1000));
                Ok(book)
            }
        }
    }
}

#[async_trait]
impl MarketData for PublicExchangeClient {
    async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        self.refresh_exchange_info().await
    }

    async fn tickers_24h(&self) -> Result<Vec<Ticker24h>, ExchangeError> {
        self.maps().await;
        self.tickers_for_kind().await
    }

    async fn klines(
        &self,
        symbol: &str,
        interval: &str,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError> {
        self.maps().await;
        self.klines_for_kind(symbol, interval, limit).await
    }

    async fn prices(&self, symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
        let quotes = self.quotes_for_kind(symbols).await?;
        Ok(quotes
            .into_iter()
            .map(|(symbol, q)| (symbol, q.last))
            .collect())
    }

    async fn quotes(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, MarketQuote>, ExchangeError> {
        self.maps().await;
        self.quotes_for_kind(symbols).await
    }

    async fn order_book(&self, symbol: &str, depth: usize) -> Result<OrderBook, ExchangeError> {
        self.maps().await;
        self.book_for_kind(symbol, depth).await
    }
}

fn arr<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn str_field(value: &Value, key: &str) -> String {
    value.get(key).map(value_to_string).unwrap_or_default()
}

fn str_opt(value: &Value, key: &str) -> Option<String> {
    let raw = str_field(value, key);
    if raw.is_empty() {
        None
    } else {
        Some(raw)
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn val_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

fn val_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64().or_else(|| n.as_i64().map(|i| i.max(0) as u64)),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn f64_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(val_f64)
}

fn first_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(val_f64)
}

fn parse_levels(value: Option<&Value>, min_len: usize) -> Vec<BookLevel> {
    let Some(rows) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let items = row.as_array()?;
            if items.len() < min_len {
                return None;
            }
            let price = items.first().and_then(val_f64)?;
            let size = items.get(1).and_then(val_f64)?;
            (price.is_finite() && price > 0.0 && size.is_finite() && size > 0.0)
                .then_some(BookLevel { price, size })
        })
        .collect()
}

fn positive_decimal(value: &str) -> bool {
    Decimal::from_str(value.trim())
        .map(|d| d > Decimal::ZERO)
        .unwrap_or(false)
}

fn interval_ms(interval: &str) -> Option<u64> {
    Some(match interval {
        "1m" => 60_000,
        "5m" => 300_000,
        "15m" => 900_000,
        "30m" => 1_800_000,
        "1h" => 3_600_000,
        "2h" => 7_200_000,
        "4h" => 14_400_000,
        "6h" => 21_600_000,
        "8h" => 28_800_000,
        "12h" => 43_200_000,
        "1d" => 86_400_000,
        _ => return None,
    })
}

fn normalize_kraken_asset(raw: &str) -> String {
    let upper = raw.trim().to_uppercase();
    if upper.is_empty() {
        return String::new();
    }
    // Solo los códigos legacy de Kraken llevan prefijo X/Z. Activos modernos como
    // XAUT, ZETA, ZBCN, ZEUS, ZORA o ZAMA deben conservar su nombre.
    let stripped = match upper.as_str() {
        "XXBT" | "XETH" | "XLTC" | "XXRP" | "XXLM" | "XXMR" | "XZEC" | "XXDG" | "XETC" | "XMLN"
        | "XTEN" | "XTER" | "XREP" | "XNMC" | "XXVN" | "XVEN" | "XICN" | "XDAO" => &upper[1..],
        "ZEUR" | "ZUSD" | "ZGBP" | "ZAUD" | "ZCAD" | "ZCHF" | "ZJPY" => &upper[1..],
        _ => upper.as_str(),
    };
    match stripped {
        "XBT" => "BTC".to_string(),
        "XDG" => "DOGE".to_string(),
        "XREP" => "REP".to_string(),
        other => other.to_string(),
    }
}

fn api_error_message(value: &Value) -> Option<String> {
    if let Some(errors) = value.get("error").and_then(Value::as_array) {
        if !errors.is_empty() {
            let text: Vec<String> = errors
                .iter()
                .map(value_to_string)
                .filter(|s| !s.is_empty())
                .collect();
            if !text.is_empty() {
                return Some(text.join("; "));
            }
        }
    }
    for key in ["msg", "message", "error", "errmsg"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

fn check_kraken_error(raw: &Value) -> Result<(), ExchangeError> {
    if let Some(errors) = raw.get("error").and_then(Value::as_array) {
        if !errors.is_empty() {
            let message = errors
                .iter()
                .map(value_to_string)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ExchangeError::Api {
                status: 200,
                code: 0,
                message,
            });
        }
    }
    Ok(())
}

fn check_okx_error(raw: &Value) -> Result<(), ExchangeError> {
    let code = raw.get("code").map(value_to_string).unwrap_or_default();
    if code != "0" && !code.is_empty() {
        let message = raw
            .get("msg")
            .map(value_to_string)
            .unwrap_or_else(|| format!("código {code}"));
        return Err(ExchangeError::Api {
            status: 200,
            code: code.parse().unwrap_or(0),
            message,
        });
    }
    Ok(())
}

fn check_kucoin_error(raw: &Value) -> Result<(), ExchangeError> {
    let code = raw.get("code").map(value_to_string).unwrap_or_default();
    if code != "200000" && !code.is_empty() {
        let message = raw
            .get("msg")
            .map(value_to_string)
            .unwrap_or_else(|| format!("código {code}"));
        return Err(ExchangeError::Api {
            status: 200,
            code: code.parse().unwrap_or(0),
            message,
        });
    }
    Ok(())
}

fn check_bybit_error(raw: &Value) -> Result<(), ExchangeError> {
    let code = raw.get("retCode").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = raw
            .get("retMsg")
            .map(value_to_string)
            .unwrap_or_else(|| format!("código {code}"));
        return Err(ExchangeError::Api {
            status: 200,
            code,
            message,
        });
    }
    Ok(())
}

fn truncate(value: &str, max_chars: usize) -> String {
    let mut out: String = value.chars().take(max_chars).collect();
    if value.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kraken_assets_are_normalized() {
        assert_eq!(normalize_kraken_asset("XXBT"), "BTC");
        assert_eq!(normalize_kraken_asset("ZEUR"), "EUR");
        assert_eq!(normalize_kraken_asset("XETH"), "ETH");
        assert_eq!(normalize_kraken_asset("XDG"), "DOGE");
        assert_eq!(normalize_kraken_asset("USDC"), "USDC");
        assert_eq!(normalize_kraken_asset("XAUT"), "XAUT");
        assert_eq!(normalize_kraken_asset("ZETA"), "ZETA");
        assert_eq!(normalize_kraken_asset("ZBCN"), "ZBCN");
        assert_eq!(normalize_kraken_asset("ZEUS"), "ZEUS");
        assert_eq!(normalize_kraken_asset("ZORA"), "ZORA");
        assert_eq!(normalize_kraken_asset("ZAMA"), "ZAMA");
        assert_eq!(normalize_kraken_asset("ZUSD"), "USD");
    }

    #[test]
    fn interval_ms_covers_standard_intervals() {
        assert_eq!(interval_ms("1h"), Some(3_600_000));
        assert_eq!(interval_ms("1d"), Some(86_400_000));
        assert_eq!(interval_ms("3m"), None);
    }

    #[test]
    fn parses_string_and_number_levels() {
        let rows = serde_json::json!([["100.5", "2.0"], [101, 0.5], ["bad", "1"]]);
        let levels = parse_levels(Some(&rows), 2);
        assert_eq!(levels.len(), 2);
        assert_eq!(levels[0].price, 100.5);
        assert_eq!(levels[1].size, 0.5);
    }
}
