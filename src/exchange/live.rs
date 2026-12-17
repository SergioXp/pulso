use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, Method, Url};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use uuid::Uuid;

use crate::config::LiveCredentials;
use crate::domain::{Fill, OrderSide};
use crate::metrics::{duration_ms, ApiCallRecord, ApiMetrics};

use super::{
    check_buy_limits, quota_reset_block, rate_limit_block, walk_book, AssetBalance, Broker,
    BuyLimits, ExchangeError, ExchangeInfo, MarketData, OpenOrder, ProtectionOrder,
    ProtectionStatus, RateLimitGate, RateLimitHeaders,
};

type HmacSha256 = Hmac<Sha256>;

const ACCESS_WINDOW_MS: &str = "10000";
const ORDER_POLL_INTERVAL: Duration = Duration::from_millis(300);
const ORDER_POLL_ATTEMPTS: usize = 30;

/// Cliente privado de Bitvavo (API v2) para el modo live.
/// Firma cada petición con HMAC-SHA256 y envía órdenes de mercado reales.
#[derive(Clone)]
pub struct LiveBroker {
    http: Client,
    base_url: String,
    credentials: LiveCredentials,
    quote_asset: String,
    market: std::sync::Arc<dyn MarketData>,
    rules: std::sync::Arc<ExchangeInfo>,
    metrics: ApiMetrics,
    rate_limit: RateLimitGate,
    poll_interval: Duration,
    poll_attempts: usize,
}

impl std::fmt::Debug for LiveBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveBroker")
            .field("base_url", &self.base_url)
            .field("credentials", &self.credentials)
            .field("quote_asset", &self.quote_asset)
            .finish_non_exhaustive()
    }
}

impl LiveBroker {
    pub fn new(
        base_url: impl Into<String>,
        credentials: LiveCredentials,
        quote_asset: String,
        market: std::sync::Arc<dyn MarketData>,
        rules: std::sync::Arc<ExchangeInfo>,
        metrics: ApiMetrics,
    ) -> Result<Self, ExchangeError> {
        credentials
            .validate()
            .map_err(|error| ExchangeError::State(error.to_string()))?;
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent("trading-crypto-bot/0.2 (live; Bitvavo private API)")
            .build()
            .map_err(|e| ExchangeError::Http(e.without_url().to_string()))?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            credentials,
            quote_asset,
            market,
            rules,
            metrics,
            rate_limit: RateLimitGate::new(),
            poll_interval: ORDER_POLL_INTERVAL,
            poll_attempts: ORDER_POLL_ATTEMPTS,
        })
    }

    #[cfg(test)]
    fn with_polling(mut self, interval: Duration, attempts: usize) -> Self {
        self.poll_interval = interval;
        self.poll_attempts = attempts;
        self
    }

    #[cfg(test)]
    fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.http = Client::builder()
            .connect_timeout(timeout)
            .timeout(timeout)
            .user_agent("trading-crypto-bot/0.2 (test)")
            .build()
            .expect("cliente de prueba");
        self
    }

    fn operator_id(&self) -> i64 {
        self.credentials.operator_id
    }

    /// Construye la URL final y el path exacto que se firma (incluye query string).
    fn build_url(
        &self,
        endpoint: &str,
        query: &[(&str, String)],
    ) -> Result<(Url, String), ExchangeError> {
        let raw = format!("{}{}", self.base_url, endpoint);
        let mut url = Url::parse(&raw)
            .map_err(|e| ExchangeError::Parse(format!("URL de Bitvavo inválida: {e}")))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        let mut signed_path = url.path().to_string();
        if let Some(query) = url.query() {
            signed_path.push('?');
            signed_path.push_str(query);
        }
        Ok((url, signed_path))
    }

    fn sign(
        &self,
        timestamp: &str,
        method: &str,
        signed_path: &str,
        body: &str,
    ) -> Result<String, ExchangeError> {
        let mut mac =
            HmacSha256::new_from_slice(self.credentials.api_secret.as_bytes()).map_err(|_| {
                ExchangeError::State("no se pudo inicializar la firma HMAC".to_string())
            })?;
        let payload = format!("{timestamp}{method}{signed_path}{body}");
        mac.update(payload.as_bytes());
        Ok(hex::encode(mac.finalize().into_bytes()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        endpoint: &str,
        query: &[(&str, String)],
        body: Option<String>,
        resource: Option<String>,
        metric_endpoint: &str,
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
        let method_str = method.as_str().to_string();
        let (url, signed_path) = self.build_url(endpoint, query)?;
        let body_str = body.unwrap_or_default();
        let timestamp = Utc::now().timestamp_millis().to_string();
        let signature = self.sign(&timestamp, &method_str, &signed_path, &body_str)?;

        let started_at: DateTime<Utc> = Utc::now();
        let started = Instant::now();
        let mut builder = self
            .http
            .request(method.clone(), url)
            .header("Bitvavo-Access-Key", &self.credentials.api_key)
            .header("Bitvavo-Access-Timestamp", &timestamp)
            .header("Bitvavo-Access-Signature", &signature)
            .header("Bitvavo-Access-Window", ACCESS_WINDOW_MS);
        if method != Method::GET && method != Method::DELETE {
            builder = builder.header(CONTENT_TYPE, "application/json");
        }
        if !body_str.is_empty() {
            builder = builder.body(body_str.clone());
        }

        let response = match builder.send().await {
            Ok(response) => response,
            Err(error) => {
                let message = error.without_url().to_string();
                self.record(
                    started_at,
                    metric_endpoint,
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
        let body_bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                let message = error.without_url().to_string();
                self.record(
                    started_at,
                    metric_endpoint,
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
        let bytes = body_bytes.len();

        if !status.is_success() {
            let text = String::from_utf8_lossy(&body_bytes);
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
                metric_endpoint,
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

        match serde_json::from_slice::<T>(&body_bytes) {
            Ok(value) => {
                if let Some(block) = quota_reset_block(&rate_limits, Utc::now().timestamp_millis())
                {
                    self.rate_limit.block_for(block);
                }
                self.record(
                    started_at,
                    metric_endpoint,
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
                    truncate(&String::from_utf8_lossy(&body_bytes), 200)
                );
                self.record(
                    started_at,
                    metric_endpoint,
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

    async fn fetch_order_by_id(
        &self,
        symbol: &str,
        order_id: &str,
    ) -> Result<RawOrder, ExchangeError> {
        let query = vec![
            ("market", symbol.to_string()),
            ("orderId", order_id.to_string()),
        ];
        self.request_json(
            Method::GET,
            "/order",
            &query,
            None,
            Some(symbol.to_string()),
            "GET /order",
        )
        .await
    }

    async fn fetch_order_by_client_id(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> Result<RawOrder, ExchangeError> {
        let query = vec![
            ("market", symbol.to_string()),
            ("clientOrderId", client_order_id.to_string()),
        ];
        self.request_json(
            Method::GET,
            "/order",
            &query,
            None,
            Some(symbol.to_string()),
            "GET /order",
        )
        .await
    }

    async fn cancel_order(&self, symbol: &str, order_id: &str) -> Result<(), ExchangeError> {
        let query = vec![
            ("market", symbol.to_string()),
            ("orderId", order_id.to_string()),
            ("operatorId", self.operator_id().to_string()),
        ];
        let _: serde_json::Value = self
            .request_json(
                Method::DELETE,
                "/order",
                &query,
                None,
                Some(symbol.to_string()),
                "DELETE /order",
            )
            .await?;
        Ok(())
    }

    async fn submit_market_order(
        &self,
        symbol: &str,
        side: OrderSide,
        quantity: &str,
        client_order_id: &str,
    ) -> Result<RawOrder, ExchangeError> {
        let body = json!({
            "market": symbol,
            "side": match side {
                OrderSide::Buy => "buy",
                OrderSide::Sell => "sell",
            },
            "orderType": "market",
            "operatorId": self.operator_id(),
            "clientOrderId": client_order_id,
            "amount": quantity,
            "responseRequired": true,
        });
        let body = serde_json::to_string(&body)
            .map_err(|e| ExchangeError::Parse(format!("no se pudo serializar la orden: {e}")))?;
        match self
            .request_json::<RawOrder>(
                Method::POST,
                "/order",
                &[],
                Some(body),
                Some(symbol.to_string()),
                "POST /order",
            )
            .await
        {
            Ok(order) => Ok(order),
            Err(error) => {
                // Ante un timeout o error de red la orden pudo haberse creado: se reconcilia por clientOrderId.
                let uncertain = match &error {
                    ExchangeError::Http(_) => true,
                    ExchangeError::Api { status, code, .. } => {
                        *status >= 500 || *status == 408 || *code == 109
                    }
                    _ => false,
                };
                if !uncertain {
                    return Err(error);
                }
                match self.fetch_order_by_client_id(symbol, client_order_id).await {
                    Ok(order) => Ok(order),
                    Err(_) => Err(error),
                }
            }
        }
    }

    /// Coloca una orden nativa stopLoss (venta a mercado al cruzar el disparador).
    async fn place_stop_loss_order(
        &self,
        symbol: &str,
        quantity: &str,
        stop_price: &str,
        client_order_id: &str,
    ) -> Result<ProtectionOrder, ExchangeError> {
        let qty = parse_positive_qty(quantity)?;
        let trigger = parse_positive_qty(stop_price)?;
        Uuid::parse_str(client_order_id).map_err(|_| {
            ExchangeError::State(format!(
                "clientOrderId inválido para Bitvavo: '{client_order_id}' (debe ser UUID)"
            ))
        })?;
        let rule = self
            .rules
            .get(symbol)
            .ok_or_else(|| ExchangeError::State(format!("sin reglas de mercado para {symbol}")))?;
        if !rule.is_trading() {
            return Err(ExchangeError::OrderNotFilled(format!(
                "el mercado {symbol} no está en estado TRADING"
            )));
        }
        let body = json!({
            "market": symbol,
            "side": "sell",
            "orderType": "stopLoss",
            "operatorId": self.operator_id(),
            "clientOrderId": client_order_id,
            "amount": quantity,
            "triggerAmount": stop_price,
            "triggerType": "price",
            "triggerReference": "bestBid",
            "responseRequired": true,
        });
        let body = serde_json::to_string(&body).map_err(|e| {
            ExchangeError::Parse(format!("no se pudo serializar la protección: {e}"))
        })?;
        let result = self
            .request_json::<RawOrder>(
                Method::POST,
                "/order",
                &[],
                Some(body),
                Some(symbol.to_string()),
                "POST /order",
            )
            .await;
        let order = match result {
            Ok(order) => order,
            Err(error) => {
                let uncertain = match &error {
                    ExchangeError::Http(_) => true,
                    ExchangeError::Api { status, code, .. } => {
                        *status >= 500 || *status == 408 || *code == 109
                    }
                    _ => false,
                };
                if !uncertain {
                    return Err(error);
                }
                match self.fetch_order_by_client_id(symbol, client_order_id).await {
                    Ok(order) => order,
                    Err(_) => return Err(error),
                }
            }
        };
        if order.order_id.is_empty() {
            return Err(ExchangeError::Parse(format!(
                "Bitvavo no devolvió orderId para la protección stopLoss de {symbol} (cantidad={qty}, disparo={trigger})"
            )));
        }
        let status = order.status.to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "canceled" | "cancelled" | "expired" | "rejected"
        ) {
            return Err(ExchangeError::OrderNotFilled(format!(
                "la protección stopLoss de {symbol} quedó en estado {status}"
            )));
        }
        if status == "filled" {
            return Err(ExchangeError::State(format!(
                "la protección stopLoss de {symbol} se ejecutó inmediatamente al colocarla; la posición debe revisarse"
            )));
        }
        Ok(ProtectionOrder {
            order_id: order.order_id,
            status: order.status,
        })
    }

    async fn resolve_order(
        &self,
        symbol: &str,
        mut order: RawOrder,
        client_order_id: &str,
    ) -> RawOrder {
        if is_terminal_status(&order.status) || order.order_id.is_empty() {
            return order;
        }
        for _ in 0..self.poll_attempts {
            tokio::time::sleep(self.poll_interval).await;
            match self.fetch_order_by_id(symbol, &order.order_id).await {
                Ok(updated) => {
                    order = updated;
                    if is_terminal_status(&order.status) {
                        return order;
                    }
                }
                Err(_) => continue,
            }
        }
        // Si sigue abierta, se cancela para no dejar resto sin seguimiento y se relee el estado final.
        if !order.order_id.is_empty() {
            let _ = self.cancel_order(symbol, &order.order_id).await;
            tokio::time::sleep(self.poll_interval).await;
            if let Ok(updated) = self.fetch_order_by_id(symbol, &order.order_id).await {
                order = updated;
            }
        }
        if order.order_id.is_empty() {
            if let Ok(found) = self.fetch_order_by_client_id(symbol, client_order_id).await {
                order = found;
            }
        }
        order
    }

    async fn market_order(
        &self,
        symbol: &str,
        quantity: &str,
        side: OrderSide,
        client_order_id: &str,
        limits: Option<BuyLimits>,
    ) -> Result<Fill, ExchangeError> {
        let qty = parse_positive_qty(quantity)?;
        Uuid::parse_str(client_order_id).map_err(|_| {
            ExchangeError::State(format!(
                "clientOrderId inválido para Bitvavo: '{client_order_id}' (debe ser UUID)"
            ))
        })?;
        let rule = self
            .rules
            .get(symbol)
            .ok_or_else(|| ExchangeError::State(format!("sin reglas de mercado para {symbol}")))?;
        if !rule.is_trading() {
            return Err(ExchangeError::OrderNotFilled(format!(
                "el mercado {symbol} no está en estado TRADING"
            )));
        }

        // Referencia y comprobación previa contra el libro público real.
        let book = self.market.order_book(symbol, 100).await;
        let mut reference_price = 0.0;
        let mut best_bid = 0.0;
        let mut best_ask = 0.0;
        let mut spread_pct = 0.0;
        let mut levels_used = 0usize;
        match book {
            Ok(book) => {
                best_bid = book.bids.first().map(|level| level.price).unwrap_or(0.0);
                best_ask = book.asks.first().map(|level| level.price).unwrap_or(0.0);
                if best_bid > 0.0 && best_ask > 0.0 && best_ask >= best_bid {
                    let mid = (best_bid + best_ask) / 2.0;
                    reference_price = mid;
                    spread_pct = (best_ask - best_bid) / mid * 100.0;
                    let levels = match side {
                        OrderSide::Buy => &book.asks,
                        OrderSide::Sell => &book.bids,
                    };
                    if let Some((gross_quote, used)) = walk_book(levels, qty) {
                        levels_used = used;
                        let avg = gross_quote / qty;
                        let slippage = match side {
                            OrderSide::Buy => (avg - mid) / mid * 100.0,
                            OrderSide::Sell => (mid - avg) / mid * 100.0,
                        };
                        if let Some(limits) = limits {
                            check_buy_limits(limits, spread_pct, slippage)?;
                        }
                    } else if limits.is_some() {
                        return Err(ExchangeError::InsufficientLiquidity(format!(
                            "no hay profundidad suficiente en el libro de {symbol} para {qty}"
                        )));
                    }
                } else if limits.is_some() {
                    return Err(ExchangeError::OrderNotFilled(format!(
                        "libro sin bid/ask válidos para {symbol} (bid={best_bid}, ask={best_ask})"
                    )));
                }
            }
            Err(error) => {
                if limits.is_some() {
                    return Err(error);
                }
                // En una venta de cierre, un fallo del libro no debe impedir la orden real.
            }
        }

        let submitted = self
            .submit_market_order(symbol, side, quantity, client_order_id)
            .await?;
        let order = self.resolve_order(symbol, submitted, client_order_id).await;
        let mut fill = order_to_fill(
            &order,
            symbol,
            side,
            client_order_id,
            &rule.quote_asset,
            &rule.base_asset,
            reference_price,
            best_bid,
            best_ask,
            spread_pct,
            levels_used,
        )?;
        if reference_price <= 0.0 && fill.avg_price > 0.0 {
            fill.reference_price = fill.avg_price;
            fill.slippage_pct = 0.0;
        }
        Ok(fill)
    }
}

#[async_trait]
impl Broker for LiveBroker {
    async fn account_balances(&self) -> Result<BTreeMap<String, AssetBalance>, ExchangeError> {
        let raw: Vec<RawBalance> = self
            .request_json(Method::GET, "/balance", &[], None, None, "GET /balance")
            .await?;
        let mut balances: BTreeMap<String, AssetBalance> = BTreeMap::new();
        for entry in raw {
            let available = parse_amount(&entry.available, "available")?;
            let in_order = match entry.in_order.as_deref().map(str::trim) {
                Some(raw) if !raw.is_empty() => parse_amount(raw, "inOrder")?,
                _ => 0.0,
            };
            if available <= 0.0 && in_order <= 0.0 {
                continue;
            }
            let asset = entry.symbol.to_uppercase();
            let target = balances.entry(asset).or_default();
            target.available += available;
            target.in_order += in_order;
        }
        Ok(balances)
    }

    async fn balances(&self) -> Result<BTreeMap<String, f64>, ExchangeError> {
        let balances = self.account_balances().await?;
        Ok(balances
            .into_iter()
            .filter_map(|(asset, balance)| {
                (balance.available > 0.0).then_some((asset, balance.available))
            })
            .collect())
    }

    async fn open_orders(&self) -> Result<Vec<OpenOrder>, ExchangeError> {
        let raw: Vec<RawOpenOrder> = self
            .request_json(
                Method::GET,
                "/ordersOpen",
                &[],
                None,
                None,
                "GET /ordersOpen",
            )
            .await?;
        let mut orders = Vec::with_capacity(raw.len());
        for order in raw {
            let amount_remaining =
                parse_optional_amount_field(order.amount_remaining.as_deref(), "amountRemaining")?;
            let amount_quote_remaining = parse_optional_amount_field(
                order.amount_quote_remaining.as_deref(),
                "amountQuoteRemaining",
            )?;
            orders.push(OpenOrder {
                order_id: order.order_id,
                symbol: order.market,
                side: order.side.to_ascii_lowercase(),
                status: order.status.to_ascii_lowercase(),
                amount_remaining,
                amount_quote_remaining,
            });
        }
        Ok(orders)
    }

    async fn free_balance(&self, asset: &str) -> Result<f64, ExchangeError> {
        let target = asset.to_uppercase();
        let query = vec![("symbol", target.clone())];
        let raw: Vec<RawBalance> = self
            .request_json(
                Method::GET,
                "/balance",
                &query,
                None,
                Some(target.clone()),
                "GET /balance",
            )
            .await?;
        let mut available = 0.0;
        for entry in raw {
            if entry.symbol.eq_ignore_ascii_case(&target) {
                available += parse_amount(&entry.available, "available")?;
            }
        }
        Ok(available)
    }

    async fn buy_market(
        &self,
        symbol: &str,
        quantity: &str,
        client_order_id: &str,
        limits: BuyLimits,
    ) -> Result<Fill, ExchangeError> {
        self.market_order(
            symbol,
            quantity,
            OrderSide::Buy,
            client_order_id,
            Some(limits),
        )
        .await
    }

    async fn sell_market(
        &self,
        symbol: &str,
        quantity: &str,
        client_order_id: &str,
    ) -> Result<Fill, ExchangeError> {
        self.market_order(symbol, quantity, OrderSide::Sell, client_order_id, None)
            .await
    }

    async fn place_stop_loss(
        &self,
        symbol: &str,
        quantity: &str,
        stop_price: &str,
        client_order_id: &str,
    ) -> Result<ProtectionOrder, ExchangeError> {
        self.place_stop_loss_order(symbol, quantity, stop_price, client_order_id)
            .await
    }

    async fn cancel_stop_loss(&self, symbol: &str, order_id: &str) -> Result<(), ExchangeError> {
        if order_id.trim().is_empty() {
            return Err(ExchangeError::State(
                "id de orden de protección vacío".to_string(),
            ));
        }
        self.cancel_order(symbol, order_id).await
    }

    async fn protection_status(
        &self,
        symbol: &str,
        order_id: &str,
        reference_price: f64,
    ) -> Result<ProtectionStatus, ExchangeError> {
        let rule = self
            .rules
            .get(symbol)
            .ok_or_else(|| ExchangeError::State(format!("sin reglas de mercado para {symbol}")))?;
        let order = self.fetch_order_by_id(symbol, order_id).await?;
        let status = order.status.to_ascii_lowercase();
        let terminal = matches!(
            status.as_str(),
            "filled" | "canceled" | "cancelled" | "expired" | "rejected"
        );
        if !terminal {
            return Ok(ProtectionStatus::Open);
        }
        let filled_base = parse_optional_amount(order.filled_amount.as_deref());
        let filled_quote = parse_optional_amount(order.filled_amount_quote.as_deref());
        if filled_base > 0.0 && filled_quote > 0.0 {
            let fill = order_to_fill(
                &order,
                symbol,
                OrderSide::Sell,
                order_id,
                &rule.quote_asset,
                &rule.base_asset,
                reference_price,
                0.0,
                0.0,
                0.0,
                0,
            )?;
            return Ok(ProtectionStatus::Filled(fill));
        }
        Ok(ProtectionStatus::Inactive)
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

fn parse_amount(raw: &str, field: &str) -> Result<f64, ExchangeError> {
    let value = raw
        .trim()
        .parse::<f64>()
        .map_err(|e| ExchangeError::Parse(format!("campo {field} inválido ('{raw}'): {e}")))?;
    if !value.is_finite() || value < 0.0 {
        return Err(ExchangeError::Parse(format!(
            "campo {field} inválido ('{raw}')"
        )));
    }
    Ok(value)
}

fn parse_optional_amount(raw: Option<&str>) -> f64 {
    raw.and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(0.0)
}

fn is_terminal_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "filled" | "canceled" | "cancelled" | "expired" | "rejected"
    )
}

/// Convierte la respuesta de una orden de Bitvavo en el `Fill` interno.
/// Normaliza la comisión a la moneda cotizada, incluso si Bitvavo la cobra en el activo base.
#[allow(clippy::too_many_arguments)]
fn order_to_fill(
    order: &RawOrder,
    symbol: &str,
    side: OrderSide,
    client_order_id: &str,
    quote_asset: &str,
    base_asset: &str,
    reference_price: f64,
    best_bid: f64,
    best_ask: f64,
    spread_pct: f64,
    levels_used: usize,
) -> Result<Fill, ExchangeError> {
    let filled_base = parse_optional_amount(order.filled_amount.as_deref());
    let gross_quote = parse_optional_amount(order.filled_amount_quote.as_deref());
    let status = order.status.clone();
    if filled_base <= 0.0 || gross_quote <= 0.0 {
        return Err(ExchangeError::OrderNotFilled(format!(
            "orden {} sin ejecución (estado {}, ejecutado={} base, {} quote)",
            order.order_id, status, filled_base, gross_quote
        )));
    }
    let avg_price = gross_quote / filled_base;
    if !avg_price.is_finite() || avg_price <= 0.0 {
        return Err(ExchangeError::Parse(format!(
            "precio medio inválido para la orden {}: {avg_price}",
            order.order_id
        )));
    }

    let mut fee_paid_quote = 0.0;
    let mut fee_base = 0.0;
    let mut other_fee_quote = 0.0;
    let mut add_fee = |fee: f64, currency: &str| {
        if fee <= 0.0 {
            return;
        }
        if currency.eq_ignore_ascii_case(quote_asset) {
            fee_paid_quote += fee;
        } else if currency.eq_ignore_ascii_case(base_asset) {
            fee_base += fee;
        } else {
            other_fee_quote += fee * avg_price;
        }
    };
    let mut saw_fill_fee = false;
    for fill in &order.fills {
        let fee = parse_optional_amount(fill.fee.as_deref());
        if fee > 0.0 {
            saw_fill_fee = true;
            add_fee(fee, fill.fee_currency.as_deref().unwrap_or(""));
        }
    }
    if !saw_fill_fee {
        let fee = parse_optional_amount(order.fee_paid.as_deref());
        add_fee(fee, order.fee_currency.as_deref().unwrap_or(""));
    }
    let fee_quote = fee_paid_quote + fee_base * avg_price + other_fee_quote;

    let executed_qty = match side {
        // Si la comisión se cobra en el activo base, la wallet recibe solo el neto.
        OrderSide::Buy => (filled_base - fee_base).max(0.0),
        OrderSide::Sell => filled_base,
    };
    if executed_qty <= 0.0 {
        return Err(ExchangeError::OrderNotFilled(format!(
            "orden {} sin cantidad neta válida tras comisión",
            order.order_id
        )));
    }

    let mid = reference_price.max(0.0);
    let slippage_pct = if mid > 0.0 {
        match side {
            OrderSide::Buy => (avg_price - mid) / mid * 100.0,
            OrderSide::Sell => (mid - avg_price) / mid * 100.0,
        }
    } else {
        0.0
    };
    let fee_pct = if gross_quote > 0.0 {
        fee_quote / gross_quote * 100.0
    } else {
        0.0
    };
    Ok(Fill {
        order_id: if order.order_id.is_empty() {
            client_order_id.to_string()
        } else {
            order.order_id.clone()
        },
        client_order_id: client_order_id.to_string(),
        symbol: symbol.to_string(),
        side,
        executed_qty,
        quote_qty: gross_quote,
        avg_price,
        status: status.to_ascii_uppercase(),
        fee_quote,
        fee_paid_quote,
        fee_pct,
        reference_price: mid,
        best_bid,
        best_ask,
        spread_pct,
        slippage_pct,
        book_levels_used: levels_used,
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

#[derive(Debug, Deserialize)]
struct RawApiError {
    #[serde(rename = "errorCode", default)]
    error_code: Option<i64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawOrder {
    #[serde(rename = "orderId", default)]
    order_id: String,
    #[serde(default)]
    status: String,
    #[serde(rename = "filledAmount", default)]
    filled_amount: Option<String>,
    #[serde(rename = "filledAmountQuote", default)]
    filled_amount_quote: Option<String>,
    #[serde(rename = "feePaid", default)]
    fee_paid: Option<String>,
    #[serde(rename = "feeCurrency", default)]
    fee_currency: Option<String>,
    #[serde(default)]
    fills: Vec<RawFill>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawFill {
    #[serde(default)]
    fee: Option<String>,
    #[serde(rename = "feeCurrency", default)]
    fee_currency: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawBalance {
    symbol: String,
    available: String,
    #[serde(rename = "inOrder", default)]
    in_order: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawOpenOrder {
    #[serde(rename = "orderId", default)]
    order_id: String,
    #[serde(default)]
    market: String,
    #[serde(default)]
    side: String,
    #[serde(default)]
    status: String,
    #[serde(rename = "amountRemaining", default)]
    amount_remaining: Option<String>,
    #[serde(rename = "amountQuoteRemaining", default)]
    amount_quote_remaining: Option<String>,
}

fn parse_optional_amount_field(
    raw: Option<&str>,
    field: &str,
) -> Result<Option<f64>, ExchangeError> {
    match raw.map(str::trim) {
        Some(value) if !value.is_empty() => Ok(Some(parse_amount(value, field)?)),
        _ => Ok(None),
    }
}

#[cfg(test)]
#[path = "live_integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LiveCredentials;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn sample_broker() -> LiveBroker {
        let rules = Arc::new(ExchangeInfo::default());
        let market: Arc<dyn MarketData> = Arc::new(DummyMarket);
        LiveBroker::new(
            "https://api.bitvavo.com/v2",
            LiveCredentials {
                api_key: "key".to_string(),
                api_secret: "bitvavo".to_string(),
                operator_id: 1001,
            },
            "USDC".to_string(),
            market,
            rules,
            ApiMetrics::new(),
        )
        .expect("broker de prueba")
    }

    struct DummyMarket;
    #[async_trait]
    impl MarketData for DummyMarket {
        async fn exchange_info(&self) -> Result<ExchangeInfo, ExchangeError> {
            Ok(ExchangeInfo::default())
        }
        async fn tickers_24h(&self) -> Result<Vec<crate::domain::Ticker24h>, ExchangeError> {
            Ok(Vec::new())
        }
        async fn klines(
            &self,
            _symbol: &str,
            _interval: &str,
            _limit: usize,
        ) -> Result<Vec<crate::domain::Candle>, ExchangeError> {
            Ok(Vec::new())
        }
        async fn prices(&self, _symbols: &[String]) -> Result<HashMap<String, f64>, ExchangeError> {
            Ok(HashMap::new())
        }
        async fn order_book(
            &self,
            _symbol: &str,
            _depth: usize,
        ) -> Result<super::super::OrderBook, ExchangeError> {
            Ok(super::super::OrderBook {
                bids: Vec::new(),
                asks: Vec::new(),
            })
        }
    }

    #[test]
    fn signature_matches_bitvavo_documented_example() {
        let broker = sample_broker();
        let signature = broker
            .sign(
                "1548172481125",
                "POST",
                "/v2/order",
                r#"{"market":"BTC-EUR","side":"buy","price":"5000","amount":"1.23","orderType":"limit"}"#,
            )
            .unwrap();
        assert_eq!(
            signature,
            "44d022723a20973a18f7ee97398b9fdd405d2d019c8d39e24b8cc0dcb39ca016"
        );
    }

    #[test]
    fn signed_path_includes_query_string() {
        let broker = sample_broker();
        let (url, signed_path) = broker
            .build_url(
                "/order",
                &[
                    ("market", "BTC-USDC".to_string()),
                    ("operatorId", "1001".to_string()),
                ],
            )
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://api.bitvavo.com/v2/order?market=BTC-USDC&operatorId=1001"
        );
        assert_eq!(signed_path, "/v2/order?market=BTC-USDC&operatorId=1001");
    }

    #[test]
    fn order_to_fill_normalizes_quote_and_base_fees() {
        let order = RawOrder {
            order_id: "order-1".to_string(),
            status: "filled".to_string(),
            filled_amount: Some("2".to_string()),
            filled_amount_quote: Some("100".to_string()),
            fee_paid: Some("0.25".to_string()),
            fee_currency: Some("USDC".to_string()),
            fills: vec![RawFill {
                fee: Some("0.25".to_string()),
                fee_currency: Some("USDC".to_string()),
            }],
        };
        let fill = order_to_fill(
            &order,
            "ABC-USDC",
            OrderSide::Buy,
            "client-1",
            "USDC",
            "ABC",
            50.0,
            49.95,
            50.05,
            0.2,
            1,
        )
        .unwrap();
        assert_eq!(fill.executed_qty, 2.0);
        assert_eq!(fill.quote_qty, 100.0);
        assert_eq!(fill.avg_price, 50.0);
        assert!((fill.fee_quote - 0.25).abs() < 1e-12);
        assert!((fill.fee_paid_quote - 0.25).abs() < 1e-12);
        assert!((fill.fee_pct - 0.25).abs() < 1e-12);

        let base_fee_order = RawOrder {
            order_id: "order-2".to_string(),
            status: "filled".to_string(),
            filled_amount: Some("2".to_string()),
            filled_amount_quote: Some("100".to_string()),
            fee_paid: Some("0.01".to_string()),
            fee_currency: Some("ABC".to_string()),
            fills: Vec::new(),
        };
        let fill = order_to_fill(
            &base_fee_order,
            "ABC-USDC",
            OrderSide::Buy,
            "client-2",
            "USDC",
            "ABC",
            50.0,
            49.95,
            50.05,
            0.2,
            1,
        )
        .unwrap();
        assert!((fill.executed_qty - 1.99).abs() < 1e-12);
        assert!((fill.fee_quote - 0.5).abs() < 1e-12);
        assert_eq!(fill.fee_paid_quote, 0.0);
    }

    #[test]
    fn empty_order_returns_not_filled() {
        let order = RawOrder {
            order_id: "order-3".to_string(),
            status: "expired".to_string(),
            ..RawOrder::default()
        };
        let error = order_to_fill(
            &order,
            "ABC-USDC",
            OrderSide::Buy,
            "client-3",
            "USDC",
            "ABC",
            50.0,
            49.95,
            50.05,
            0.2,
            0,
        )
        .unwrap_err();
        assert!(matches!(error, ExchangeError::OrderNotFilled(_)));
    }
}
