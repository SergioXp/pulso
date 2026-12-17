use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Client;
use rust_decimal::Decimal;
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::domain::{Candle, Ticker24h};
use crate::metrics::{duration_ms, ApiCallRecord, ApiMetrics};

use super::{
    quota_reset_block, rate_limit_block, BookLevel, ExchangeError, ExchangeInfo, MarketData,
    MarketQuote, OrderBook, RateLimitGate, RateLimitHeaders, SymbolRules,
};

/// Cliente REST público de Bitvavo (API v2). Solo datos públicos: no usa claves.
#[derive(Debug, Clone)]
pub struct BitvavoClient {
    http: Client,
    base_url: String,
    metrics: ApiMetrics,
    rate_limit: RateLimitGate,
}

impl BitvavoClient {
    pub fn new(base_url: impl Into<String>, metrics: ApiMetrics) -> Result<Self, ExchangeError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .user_agent("trading-crypto-bot/0.2 (paper; Bitvavo public API)")
            .build()
            .map_err(|e| ExchangeError::Http(e.without_url().to_string()))?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            metrics,
            rate_limit: RateLimitGate::new(),
        })
    }

    /// Realiza una petición GET pública y registra su latencia, estado y tamaño.
    async fn get_json<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        resource: Option<String>,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, ExchangeError> {
        if let Some(remaining) = self.rate_limit.remaining() {
            return Err(ExchangeError::Api {
                status: 429,
                code: 105,
                message: format!(
                    "límite de API de Bitvavo en espera ({} s restantes)",
                    remaining.as_secs().max(1)
                ),
            });
        }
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
                    &resource,
                    started.elapsed(),
                    None,
                    false,
                    0,
                    Some(message.clone()),
                    &RateLimitHeaders::default(),
                );
                return Err(ExchangeError::Http(message));
            }
        };

        let status = response.status();
        let rate_limits = RateLimitHeaders::from_headers(response.headers());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                let message = error.without_url().to_string();
                self.record(
                    started_at,
                    endpoint,
                    &resource,
                    started.elapsed(),
                    Some(status.as_u16()),
                    false,
                    0,
                    Some(message.clone()),
                    &rate_limits,
                );
                return Err(ExchangeError::Http(message));
            }
        };
        let latency = started.elapsed();
        let bytes = body.len();

        if !status.is_success() {
            let text = String::from_utf8_lossy(&body);
            let (code, message) = parse_api_error(&text, status.as_u16());
            let block = rate_limit_block(
                status.as_u16(),
                code,
                &message,
                &rate_limits,
                Utc::now().timestamp_millis(),
            );
            if !block.is_zero() {
                self.rate_limit.block_for(block);
            }
            self.record(
                started_at,
                endpoint,
                &resource,
                latency,
                Some(status.as_u16()),
                false,
                bytes,
                Some(message.clone()),
                &rate_limits,
            );
            return Err(ExchangeError::Api {
                status: status.as_u16(),
                code,
                message,
            });
        }

        match serde_json::from_slice::<T>(&body) {
            Ok(value) => {
                if let Some(block) = quota_reset_block(&rate_limits, Utc::now().timestamp_millis())
                {
                    self.rate_limit.block_for(block);
                }
                self.record(
                    started_at,
                    endpoint,
                    &resource,
                    latency,
                    Some(status.as_u16()),
                    true,
                    bytes,
                    None,
                    &rate_limits,
                );
                Ok(value)
            }
            Err(error) => {
                let message = format!(
                    "{error} | respuesta: {}",
                    truncate(&String::from_utf8_lossy(&body), 200)
                );
                self.record(
                    started_at,
                    endpoint,
                    &resource,
                    latency,
                    Some(status.as_u16()),
                    false,
                    bytes,
                    Some(message.clone()),
                    &rate_limits,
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
        resource: &Option<String>,
        elapsed: Duration,
        http_status: Option<u16>,
        ok: bool,
        bytes: usize,
        error: Option<String>,
        rate_limits: &RateLimitHeaders,
    ) {
        self.metrics.record(ApiCallRecord {
            ts,
            endpoint: endpoint.to_string(),
            resource: resource.clone(),
            latency_ms: duration_ms(elapsed),
            http_status,
            ok,
            bytes,
            error,
            rate_limit_remaining: rate_limits.remaining,
            rate_limit_limit: rate_limits.limit,
            rate_limit_reset_at: rate_limits.reset_at,
        });
    }

    /// Pide el ticker de 24 h de un solo mercado: peso 1 en Bitvavo frente a 25 sin filtro.
    async fn fetch_quote(
        &self,
        symbol: &str,
    ) -> Result<Option<(String, MarketQuote)>, ExchangeError> {
        validate_market(symbol)?;
        let raw: RawTicker24hResponse = self
            .get_json(
                "GET /ticker/24h",
                Some(symbol.to_string()),
                "/ticker/24h",
                &[("market", symbol.to_string())],
            )
            .await?;
        let tickers = match raw {
            RawTicker24hResponse::One(ticker) => vec![ticker],
            RawTicker24hResponse::Many(tickers) => tickers,
        };
        for raw in tickers {
            if raw.market.as_str() != symbol {
                continue;
            }
            let Some(ticker) = convert_ticker(raw) else {
                continue;
            };
            let last = ticker.last_price;
            let bid = if ticker.bid.is_finite() && ticker.bid > 0.0 {
                ticker.bid
            } else {
                last
            };
            let ask = if ticker.ask.is_finite() && ticker.ask > 0.0 {
                ticker.ask
            } else {
                last
            };
            return Ok(Some((ticker.symbol, MarketQuote { bid, ask, last })));
        }
        Ok(None)
    }
}

#[async_trait]
impl MarketData for BitvavoClient {
    fn rate_limit_remaining(&self) -> Option<Duration> {
        self.rate_limit.remaining()
    }

    async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
        let raw: Vec<RawMarket> = self.get_json("GET /markets", None, "/markets", &[]).await?;
        let mut rules = HashMap::with_capacity(raw.len());
        for market in raw {
            if market.market.is_empty() || market.base.is_empty() || market.quote.is_empty() {
                continue;
            }
            let tick_size = market
                .tick_size
                .as_deref()
                .filter(|v| is_positive_decimal(v))
                .map(str::to_string)
                .unwrap_or_else(|| "0.00000001".to_string());
            let quantity_decimals = market.quantity_decimals.unwrap_or(8).clamp(0, 18) as u32;
            let step_size = Decimal::new(1, quantity_decimals).normalize().to_string();
            let min_qty = parse_opt_f64(market.min_order_in_base.as_deref()).unwrap_or(0.0);
            let max_qty = parse_opt_f64(market.max_order_in_base.as_deref()).unwrap_or(0.0);
            let min_notional = parse_opt_f64(market.min_order_in_quote.as_deref()).unwrap_or(0.0);
            let max_notional =
                parse_opt_f64(market.max_order_in_quote.as_deref()).filter(|v| *v > 0.0);
            let rule = SymbolRules {
                symbol: market.market.clone(),
                base_asset: market.base,
                quote_asset: market.quote,
                status: market.status.to_uppercase(),
                tick_size,
                step_size,
                min_qty,
                max_qty,
                min_notional,
                max_notional,
            };
            rules.insert(market.market, rule);
        }
        Ok(ExchangeInfo { rules })
    }

    async fn tickers_24h(&self) -> Result<Vec<Ticker24h>, ExchangeError> {
        let raw: Vec<RawTicker24h> = self
            .get_json(
                "GET /ticker/24h",
                Some("todos los mercados".to_string()),
                "/ticker/24h",
                &[],
            )
            .await?;
        Ok(raw.into_iter().filter_map(convert_ticker).collect())
    }

    async fn klines(
        &self,
        symbol: &str,
        interval: &str,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError> {
        validate_market(symbol)?;
        let step_ms = interval_millis(interval).ok_or_else(|| {
            ExchangeError::Parse(format!("intervalo no soportado por Bitvavo: {interval}"))
        })?;
        let limit = limit.clamp(1, 1000);
        let query = vec![
            ("interval", interval.to_string()),
            ("limit", limit.to_string()),
        ];
        let raw: Vec<RawCandle> = self
            .get_json(
                "GET /{market}/candles",
                Some(format!("{symbol} {interval}")),
                &format!("/{symbol}/candles"),
                &query,
            )
            .await?;

        // Bitvavo devuelve las velas de la más reciente a la más antigua. Se ordenan
        // cronológicamente para que el analizador pueda descartar la última (en formación).
        let mut candles = Vec::with_capacity(raw.len());
        for (timestamp, open, high, low, close, volume) in raw {
            let open = parse_f64(&open, "open")?;
            let high = parse_f64(&high, "high")?;
            let low = parse_f64(&low, "low")?;
            let close = parse_f64(&close, "close")?;
            let volume = parse_f64(&volume, "volume")?;
            if open <= 0.0 || high <= 0.0 || low <= 0.0 || close <= 0.0 {
                continue;
            }
            candles.push(Candle {
                open,
                high,
                low,
                close,
                volume,
                close_time: timestamp.saturating_add(step_ms).saturating_sub(1),
            });
        }
        candles.sort_by_key(|c| c.close_time);
        Ok(candles)
    }

    async fn prices(&self, symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
        if symbols.is_empty() {
            return Ok(HashMap::new());
        }
        let raw: Vec<RawPrice> = self
            .get_json(
                "GET /ticker/price",
                Some("todos los mercados".to_string()),
                "/ticker/price",
                &[],
            )
            .await?;
        let wanted: HashSet<&str> = symbols.iter().map(String::as_str).collect();
        let mut prices = HashMap::with_capacity(symbols.len());
        for p in raw {
            if !wanted.contains(p.market.as_str()) {
                continue;
            }
            let Some(raw_price) = p.price.as_deref() else {
                continue;
            };
            if let Ok(price) = raw_price.parse::<f64>() {
                if price.is_finite() && price > 0.0 {
                    prices.insert(p.market, price);
                }
            }
        }
        Ok(prices)
    }

    async fn quotes(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, MarketQuote>, ExchangeError> {
        if symbols.is_empty() {
            return Ok(HashMap::new());
        }
        // Una petición por mercado: peso 1 frente a 25 de la lista completa y respuesta mucho menor.
        let mut quotes = HashMap::with_capacity(symbols.len());
        let mut seen = HashSet::with_capacity(symbols.len());
        for symbol in symbols {
            if !seen.insert(symbol.as_str()) {
                continue;
            }
            if let Some((symbol, quote)) = self.fetch_quote(symbol).await? {
                quotes.insert(symbol, quote);
            }
        }
        Ok(quotes)
    }

    async fn order_book(&self, symbol: &str, depth: usize) -> Result<OrderBook, ExchangeError> {
        validate_market(symbol)?;
        let depth = depth.clamp(1, 1000);
        let raw: RawOrderBook = self
            .get_json(
                "GET /{market}/book",
                Some(symbol.to_string()),
                &format!("/{symbol}/book"),
                &[("depth", depth.to_string())],
            )
            .await?;
        let mut bids = parse_levels(&raw.bids);
        let mut asks = parse_levels(&raw.asks);
        bids.sort_by(|a, b| {
            b.price
                .partial_cmp(&a.price)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        asks.sort_by(|a, b| {
            a.price
                .partial_cmp(&b.price)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(OrderBook { bids, asks })
    }
}

fn convert_ticker(t: RawTicker24h) -> Option<Ticker24h> {
    let last_price = parse_opt_f64(t.last.as_deref())?;
    if last_price <= 0.0 || !last_price.is_finite() {
        return None;
    }
    let open_price = parse_opt_f64(t.open.as_deref()).unwrap_or(0.0);
    let price_change_percent = if open_price > 0.0 {
        (last_price / open_price - 1.0) * 100.0
    } else {
        0.0
    };
    let high_price = parse_opt_f64(t.high.as_deref()).unwrap_or(last_price);
    let low_price = parse_opt_f64(t.low.as_deref()).unwrap_or(last_price);
    let quote_volume = parse_opt_f64(t.volume_quote.as_deref()).unwrap_or(0.0);
    let base_volume = parse_opt_f64(t.volume.as_deref()).unwrap_or(0.0);
    let bid = parse_opt_f64(t.bid.as_deref()).unwrap_or(0.0);
    let ask = parse_opt_f64(t.ask.as_deref()).unwrap_or(0.0);
    Some(Ticker24h {
        symbol: t.market,
        last_price,
        price_change_percent,
        quote_volume,
        high_price,
        low_price,
        base_volume,
        bid,
        ask,
    })
}

fn validate_market(symbol: &str) -> Result<(), ExchangeError> {
    if symbol.is_empty()
        || !symbol
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(ExchangeError::Parse(format!(
            "símbolo de mercado inválido para Bitvavo: '{symbol}'"
        )));
    }
    Ok(())
}

fn parse_levels(raw: &[(String, String)]) -> Vec<BookLevel> {
    raw.iter()
        .filter_map(|(price, size)| {
            let price = price.parse::<f64>().ok()?;
            let size = size.parse::<f64>().ok()?;
            (price.is_finite() && price > 0.0 && size.is_finite() && size > 0.0)
                .then_some(BookLevel { price, size })
        })
        .collect()
}

/// Duración en milisegundos de un intervalo aceptado por Bitvavo.
pub fn interval_millis(interval: &str) -> Option<u64> {
    Some(match interval {
        "1m" => 60_000,
        "5m" => 5 * 60_000,
        "15m" => 15 * 60_000,
        "30m" => 30 * 60_000,
        "1h" => 60 * 60_000,
        "2h" => 2 * 60 * 60_000,
        "4h" => 4 * 60 * 60_000,
        "6h" => 6 * 60 * 60_000,
        "8h" => 8 * 60 * 60_000,
        "12h" => 12 * 60 * 60_000,
        "1d" => 24 * 60 * 60_000,
        _ => return None,
    })
}

fn parse_api_error(text: &str, status: u16) -> (i64, String) {
    if let Ok(api_error) = serde_json::from_str::<RawApiError>(text) {
        let message = api_error
            .error
            .or(api_error.message)
            .unwrap_or_else(|| truncate(text, 300));
        return (api_error.error_code.unwrap_or(0), message);
    }
    (0, format!("HTTP {status}: {}", truncate(text, 300)))
}

fn truncate(value: &str, max_chars: usize) -> String {
    let mut out: String = value.chars().take(max_chars).collect();
    if value.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn parse_f64(raw: &str, field: &str) -> Result<f64, ExchangeError> {
    raw.parse::<f64>()
        .map_err(|e| ExchangeError::Parse(format!("campo {field} inválido ('{raw}'): {e}")))
}

fn parse_opt_f64(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn is_positive_decimal(value: &str) -> bool {
    Decimal::from_str(value)
        .map(|d| d > Decimal::ZERO)
        .unwrap_or(false)
}

#[derive(Debug, Deserialize)]
struct RawApiError {
    #[serde(rename = "errorCode", default)]
    error_code: Option<i64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMarket {
    market: String,
    #[serde(default)]
    status: String,
    base: String,
    quote: String,
    #[serde(rename = "tickSize", default)]
    tick_size: Option<String>,
    #[serde(rename = "quantityDecimals", default)]
    quantity_decimals: Option<i32>,
    #[serde(rename = "minOrderInBaseAsset", default)]
    min_order_in_base: Option<String>,
    #[serde(rename = "minOrderInQuoteAsset", default)]
    min_order_in_quote: Option<String>,
    #[serde(rename = "maxOrderInBaseAsset", default)]
    max_order_in_base: Option<String>,
    #[serde(rename = "maxOrderInQuoteAsset", default)]
    max_order_in_quote: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawTicker24hResponse {
    One(RawTicker24h),
    Many(Vec<RawTicker24h>),
}

#[derive(Debug, Deserialize)]
struct RawTicker24h {
    market: String,
    #[serde(default)]
    open: Option<String>,
    #[serde(default)]
    high: Option<String>,
    #[serde(default)]
    low: Option<String>,
    #[serde(default)]
    last: Option<String>,
    #[serde(default)]
    volume: Option<String>,
    #[serde(rename = "volumeQuote", default)]
    volume_quote: Option<String>,
    #[serde(default)]
    bid: Option<String>,
    #[serde(default)]
    ask: Option<String>,
}

// (timestamp de inicio en ms, open, high, low, close, volume)
type RawCandle = (u64, String, String, String, String, String);

#[derive(Debug, Deserialize)]
struct RawPrice {
    market: String,
    #[serde(default)]
    price: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawOrderBook {
    #[serde(default)]
    bids: Vec<(String, String)>,
    #[serde(default)]
    asks: Vec<(String, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_intervals_match_bitvavo() {
        assert_eq!(interval_millis("1h"), Some(3_600_000));
        assert_eq!(interval_millis("1d"), Some(86_400_000));
        assert_eq!(interval_millis("3m"), None);
        assert_eq!(interval_millis("1w"), None);
    }

    #[test]
    fn parses_bitvavo_error_body() {
        let (code, message) = parse_api_error(
            r#"{"errorCode":205,"error":"market parameter is invalid."}"#,
            400,
        );
        assert_eq!(code, 205);
        assert_eq!(message, "market parameter is invalid.");
    }

    #[test]
    fn parses_single_market_ticker_and_list() {
        let one: RawTicker24hResponse = serde_json::from_str(
            r#"{"market":"BTC-EUR","last":"42000","bid":"41999","ask":"42001"}"#,
        )
        .unwrap();
        let ticker = match one {
            RawTicker24hResponse::One(ticker) => convert_ticker(ticker).unwrap(),
            RawTicker24hResponse::Many(_) => panic!("esperaba un objeto"),
        };
        assert_eq!(ticker.symbol, "BTC-EUR");
        assert_eq!(ticker.last_price, 42_000.0);
        assert_eq!(ticker.bid, 41_999.0);
        assert_eq!(ticker.ask, 42_001.0);

        let many: RawTicker24hResponse =
            serde_json::from_str(r#"[{"market":"BTC-EUR","last":"42000"}]"#).unwrap();
        assert!(matches!(many, RawTicker24hResponse::Many(v) if v.len() == 1));
    }

    #[test]
    fn parses_ticker_prices_with_optional_price() {
        let missing: RawPrice = serde_json::from_str(r#"{"market":"XYZ-USDC"}"#).unwrap();
        assert_eq!(missing.market, "XYZ-USDC");
        assert!(missing.price.is_none());

        let present: RawPrice =
            serde_json::from_str(r#"{"market":"BTC-USDC","price":"123.45"}"#).unwrap();
        assert_eq!(present.price.as_deref(), Some("123.45"));
    }
}
