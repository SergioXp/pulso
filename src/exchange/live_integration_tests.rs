use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::LiveBroker;
use crate::config::LiveCredentials;
use crate::exchange::{
    BookLevel, Broker, BuyLimits, ExchangeError, ExchangeInfo, MarketData, OrderBook,
    ProtectionStatus, SymbolRules,
};
use crate::metrics::ApiMetrics;

const TEST_KEY: &str = "test-key";
const TEST_SECRET: &str = "test-secret";
const OPERATOR_ID: i64 = 77;
const BUY_LIMITS: BuyLimits = BuyLimits {
    max_spread_pct: 0.5,
    max_slippage_pct: 0.4,
};

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    body: String,
    signature_ok: bool,
}

struct MockResponse {
    status: u16,
    body: String,
}

#[derive(Default)]
struct MockState {
    balance_body: String,
    orders_open_body: String,
    submit: VecDeque<MockResponse>,
    order_by_id: VecDeque<MockResponse>,
    order_by_client_id: VecDeque<MockResponse>,
    cancel: VecDeque<MockResponse>,
    requests: Vec<RecordedRequest>,
}

struct MockServer {
    base_url: String,
    state: Arc<Mutex<MockState>>,
    task: JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("servidor HTTP simulado");
        let addr = listener.local_addr().expect("dirección local");
        let state = Arc::new(Mutex::new(MockState {
            balance_body: "[]".to_string(),
            orders_open_body: "[]".to_string(),
            ..MockState::default()
        }));
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let state = task_state.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(socket, state).await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}/v2"),
            state,
            task,
        }
    }

    fn set_balance(&self, body: impl Into<String>) {
        self.state.lock().unwrap().balance_body = body.into();
    }

    fn set_orders_open(&self, body: impl Into<String>) {
        self.state.lock().unwrap().orders_open_body = body.into();
    }

    fn push_submit(&self, status: u16, body: impl Into<String>) {
        self.state.lock().unwrap().submit.push_back(MockResponse {
            status,
            body: body.into(),
        });
    }

    fn push_order_by_id(&self, status: u16, body: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .order_by_id
            .push_back(MockResponse {
                status,
                body: body.into(),
            });
    }

    fn push_order_by_client_id(&self, status: u16, body: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .order_by_client_id
            .push_back(MockResponse {
                status,
                body: body.into(),
            });
    }

    fn push_cancel(&self, status: u16, body: impl Into<String>) {
        self.state.lock().unwrap().cancel.push_back(MockResponse {
            status,
            body: body.into(),
        });
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }
}

struct ParsedRequest {
    method: String,
    target: String,
    body: Vec<u8>,
    headers: HashMap<String, String>,
}

async fn read_request(socket: &mut TcpStream) -> Option<ParsedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end - 4]);
    let mut lines = head.split("\r\n");
    let mut request_parts = lines.next()?.split_whitespace();
    let method = request_parts.next()?.to_string();
    let target = request_parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len() < head_end + content_length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let end = (head_end + content_length).min(buffer.len());
    Some(ParsedRequest {
        method,
        target,
        body: buffer[head_end..end].to_vec(),
        headers,
    })
}

async fn handle_connection(
    mut socket: TcpStream,
    state: Arc<Mutex<MockState>>,
) -> std::io::Result<()> {
    let Some(request) = read_request(&mut socket).await else {
        return Ok(());
    };
    let (status, body) = if verify_signature(&state, &request) {
        route(&state, &request)
    } else {
        (
            401,
            r#"{"errorCode":401,"error":"invalid signature or headers"}"#.to_string(),
        )
    };
    let response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        reason_phrase(status),
        body.len(),
        body
    );
    socket.write_all(response.as_bytes()).await?;
    socket.flush().await
}

fn verify_signature(state: &Arc<Mutex<MockState>>, request: &ParsedRequest) -> bool {
    let header = |name: &str| request.headers.get(name).map(String::as_str).unwrap_or("");
    let key = header("bitvavo-access-key");
    let timestamp = header("bitvavo-access-timestamp");
    let signature = header("bitvavo-access-signature");
    let window = header("bitvavo-access-window");
    let body = String::from_utf8_lossy(&request.body);
    let expected = sign_request(
        TEST_SECRET,
        timestamp,
        &request.method,
        &request.target,
        &body,
    );
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("reloj")
        .as_millis() as i64;
    let timestamp_ok = timestamp
        .parse::<i64>()
        .map(|value| (now_ms - value).abs() <= 60_000)
        .unwrap_or(false);
    let ok = key == TEST_KEY
        && window == "10000"
        && timestamp_ok
        && signature.eq_ignore_ascii_case(&expected);

    let mut guard = state.lock().unwrap();
    guard.requests.push(RecordedRequest {
        method: request.method.clone(),
        target: request.target.clone(),
        body: body.into_owned(),
        signature_ok: ok,
    });
    ok
}

fn sign_request(secret: &str, timestamp: &str, method: &str, target: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC");
    mac.update(format!("{timestamp}{method}{target}{body}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn route(state: &Arc<Mutex<MockState>>, request: &ParsedRequest) -> (u16, String) {
    let mut guard = state.lock().unwrap();
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((request.target.as_str(), ""));
    match (request.method.as_str(), path) {
        ("GET", "/v2/balance") => (200, guard.balance_body.clone()),
        ("GET", "/v2/ordersOpen") => (200, guard.orders_open_body.clone()),
        ("POST", "/v2/order") => guard
            .submit
            .pop_front()
            .map(|response| (response.status, response.body))
            .unwrap_or_else(|| (500, r#"{"error":"missing mock response"}"#.to_string())),
        ("GET", "/v2/order") if query_has(query, "orderId") => {
            next_repeating(&mut guard.order_by_id)
        }
        ("GET", "/v2/order") if query_has(query, "clientOrderId") => {
            next_repeating(&mut guard.order_by_client_id)
        }
        ("DELETE", "/v2/order") => guard
            .cancel
            .pop_front()
            .map(|response| (response.status, response.body))
            .unwrap_or_else(|| (200, "{}".to_string())),
        _ => (404, r#"{"error":"not found"}"#.to_string()),
    }
}

fn next_repeating(queue: &mut VecDeque<MockResponse>) -> (u16, String) {
    if queue.len() > 1 {
        let response = queue.pop_front().expect("respuesta en cola");
        (response.status, response.body)
    } else if let Some(response) = queue.front() {
        (response.status, response.body.clone())
    } else {
        (404, r#"{"error":"order not found"}"#.to_string())
    }
}

fn query_has(query: &str, key: &str) -> bool {
    query
        .split('&')
        .any(|pair| pair.split('=').next() == Some(key))
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        408 => "Request Timeout",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

fn order_status_json(order_id: &str, status: &str) -> String {
    json!({ "orderId": order_id, "status": status }).to_string()
}

fn filled_order_json(
    order_id: &str,
    filled_base: &str,
    filled_quote: &str,
    fills: &[(&str, &str)],
) -> String {
    let fills: Vec<Value> = fills
        .iter()
        .map(|(fee, currency)| json!({ "fee": fee, "feeCurrency": currency }))
        .collect();
    json!({
        "orderId": order_id,
        "status": "filled",
        "filledAmount": filled_base,
        "filledAmountQuote": filled_quote,
        "fills": fills,
    })
    .to_string()
}

struct MockMarket {
    book: OrderBook,
}

#[async_trait]
impl MarketData for MockMarket {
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

    async fn order_book(&self, _symbol: &str, _depth: usize) -> Result<OrderBook, ExchangeError> {
        Ok(self.book.clone())
    }
}

fn test_rules() -> Arc<ExchangeInfo> {
    let mut rules = HashMap::new();
    rules.insert(
        "ABC-USDC".to_string(),
        SymbolRules {
            symbol: "ABC-USDC".to_string(),
            base_asset: "ABC".to_string(),
            quote_asset: "USDC".to_string(),
            status: "TRADING".to_string(),
            tick_size: "0.01".to_string(),
            step_size: "0.0001".to_string(),
            min_qty: 0.0001,
            max_qty: 100_000.0,
            min_notional: 1.0,
            max_notional: None,
        },
    );
    Arc::new(ExchangeInfo { rules })
}

fn test_broker(server: &MockServer, poll_attempts: usize) -> LiveBroker {
    let market: Arc<dyn MarketData> = Arc::new(MockMarket {
        book: OrderBook {
            bids: vec![BookLevel {
                price: 49.90,
                size: 100.0,
            }],
            asks: vec![BookLevel {
                price: 50.00,
                size: 100.0,
            }],
        },
    });
    LiveBroker::new(
        server.base_url.clone(),
        LiveCredentials {
            api_key: TEST_KEY.to_string(),
            api_secret: TEST_SECRET.to_string(),
            operator_id: OPERATOR_ID,
        },
        "USDC".to_string(),
        market,
        test_rules(),
        ApiMetrics::new(),
    )
    .expect("broker live de prueba")
    .with_polling(Duration::from_millis(1), poll_attempts)
}

fn new_client_id() -> String {
    Uuid::new_v4().to_string()
}

#[tokio::test]
async fn balances_are_signed_and_filter_zero_and_requested_symbol() {
    let server = MockServer::start().await;
    server.set_balance(
        r#"[{"symbol":"USDC","available":"125.5"},{"symbol":"ABC","available":"2"},{"symbol":"EUR","available":"0"}]"#,
    );
    let broker = test_broker(&server, 2);

    let balances = broker.balances().await.expect("balances");
    assert_eq!(balances.len(), 2);
    assert_eq!(balances.get("USDC"), Some(&125.5));
    assert_eq!(balances.get("ABC"), Some(&2.0));
    assert!(!balances.contains_key("EUR"));

    let free = broker.free_balance("usdc").await.expect("free balance");
    assert!((free - 125.5).abs() < 1e-12, "free={free}");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.signature_ok));
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/v2/balance");
    assert_eq!(requests[1].target, "/v2/balance?symbol=USDC");
}

#[tokio::test]
async fn account_balances_include_locked_funds_and_open_orders_are_parsed() {
    let server = MockServer::start().await;
    server.set_balance(
        r#"[{"symbol":"USDC","available":"125.5","inOrder":"25"},{"symbol":"ABC","available":"2","inOrder":"0.5"},{"symbol":"EUR","available":"0","inOrder":"0"}]"#,
    );
    server.set_orders_open(
        r#"[{"orderId":"order-open-1","clientOrderId":"client-1","market":"ABC-USDC","side":"sell","orderType":"limit","status":"new","amount":"1","amountRemaining":"0.75"}]"#,
    );
    let broker = test_broker(&server, 2);

    let balances = broker.account_balances().await.expect("balances completos");
    assert_eq!(balances.len(), 2);
    let usdc = balances.get("USDC").expect("USDC");
    assert!((usdc.available - 125.5).abs() < 1e-12);
    assert!((usdc.in_order - 25.0).abs() < 1e-12);
    assert!((usdc.total() - 150.5).abs() < 1e-12);
    let abc = balances.get("ABC").expect("ABC");
    assert!((abc.available - 2.0).abs() < 1e-12);
    assert!((abc.in_order - 0.5).abs() < 1e-12);

    let orders = broker.open_orders().await.expect("órdenes abiertas");
    assert_eq!(orders.len(), 1);
    let order = &orders[0];
    assert_eq!(order.order_id, "order-open-1");
    assert_eq!(order.symbol, "ABC-USDC");
    assert_eq!(order.side, "sell");
    assert_eq!(order.status, "new");
    assert_eq!(order.amount_remaining, Some(0.75));
    assert_eq!(order.amount_quote_remaining, None);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.signature_ok));
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/v2/balance");
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].target, "/v2/ordersOpen");
}

#[tokio::test]
async fn market_buy_signs_body_and_polls_until_filled() {
    let server = MockServer::start().await;
    server.push_submit(200, order_status_json("order-1", "new"));
    server.push_order_by_id(200, order_status_json("order-1", "new"));
    server.push_order_by_id(
        200,
        filled_order_json("order-1", "2", "100.1", &[("0.25025", "USDC")]),
    );
    let broker = test_broker(&server, 4);
    let client_id = new_client_id();

    let fill = broker
        .buy_market("ABC-USDC", "2", &client_id, BUY_LIMITS)
        .await
        .expect("compra");

    assert_eq!(fill.order_id, "order-1");
    assert_eq!(fill.client_order_id, client_id);
    assert_eq!(fill.status, "FILLED");
    assert!((fill.executed_qty - 2.0).abs() < 1e-12);
    assert!((fill.quote_qty - 100.1).abs() < 1e-9);
    assert!((fill.avg_price - 50.05).abs() < 1e-9);
    assert!((fill.fee_quote - 0.25025).abs() < 1e-12);
    assert!((fill.fee_paid_quote - 0.25025).abs() < 1e-12);
    assert!((fill.fee_pct - 0.25).abs() < 1e-9);
    assert!((fill.reference_price - 49.95).abs() < 1e-9);
    assert!((fill.best_bid - 49.90).abs() < 1e-9);
    assert!((fill.best_ask - 50.0).abs() < 1e-9);
    let expected_spread = (50.0 - 49.90) / 49.95 * 100.0;
    assert!((fill.spread_pct - expected_spread).abs() < 1e-9);
    let expected_slippage = (50.05 - 49.95) / 49.95 * 100.0;
    assert!((fill.slippage_pct - expected_slippage).abs() < 1e-9);
    assert_eq!(fill.book_levels_used, 1);

    let requests = server.requests();
    assert_eq!(requests.len(), 3, "POST + dos consultas GET /order");
    assert!(requests.iter().all(|request| request.signature_ok));
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].target, "/v2/order");
    let sent: Value = serde_json::from_str(&requests[0].body).expect("JSON de orden");
    assert_eq!(sent["market"], "ABC-USDC");
    assert_eq!(sent["side"], "buy");
    assert_eq!(sent["orderType"], "market");
    assert_eq!(sent["operatorId"], OPERATOR_ID);
    assert_eq!(sent["clientOrderId"], client_id);
    assert_eq!(sent["amount"], "2");
    assert_eq!(sent["responseRequired"], true);
    assert_eq!(requests[1].method, "GET");
    assert_eq!(
        requests[1].target,
        "/v2/order?market=ABC-USDC&orderId=order-1"
    );
    assert_eq!(requests[2].target, requests[1].target);
}

#[tokio::test]
async fn open_order_is_cancelled_after_polls_and_returns_not_filled() {
    let server = MockServer::start().await;
    server.push_submit(200, order_status_json("order-open", "new"));
    server.push_order_by_id(200, order_status_json("order-open", "new"));
    server.push_order_by_id(200, order_status_json("order-open", "new"));
    server.push_order_by_id(200, order_status_json("order-open", "canceled"));
    server.push_cancel(200, json!({ "orderId": "order-open" }).to_string());
    let broker = test_broker(&server, 2);
    let client_id = new_client_id();

    let error = broker
        .buy_market("ABC-USDC", "2", &client_id, BUY_LIMITS)
        .await
        .expect_err("una orden cancelada sin ejecución no es un fill");
    assert!(
        matches!(error, ExchangeError::OrderNotFilled(_)),
        "error inesperado: {error:?}"
    );

    let requests = server.requests();
    assert!(requests.iter().all(|request| request.signature_ok));
    let methods: Vec<&str> = requests
        .iter()
        .map(|request| request.method.as_str())
        .collect();
    assert_eq!(methods, vec!["POST", "GET", "GET", "DELETE", "GET"]);
    assert_eq!(
        requests[3].target,
        "/v2/order?market=ABC-USDC&orderId=order-open&operatorId=77"
    );
    assert_eq!(
        requests[4].target,
        "/v2/order?market=ABC-USDC&orderId=order-open"
    );
}

#[tokio::test]
async fn server_error_after_submit_reconciles_by_client_order_id() {
    let server = MockServer::start().await;
    server.push_submit(500, r#"{"errorCode":109,"error":"temporary failure"}"#);
    server.push_order_by_client_id(
        200,
        filled_order_json("order-reconciled", "2", "100.0", &[("0.25", "USDC")]),
    );
    let broker = test_broker(&server, 2);
    let client_id = new_client_id();

    let fill = broker
        .buy_market("ABC-USDC", "2", &client_id, BUY_LIMITS)
        .await
        .expect("orden reconciliada");

    assert_eq!(fill.order_id, "order-reconciled");
    assert_eq!(fill.client_order_id, client_id);
    assert_eq!(fill.status, "FILLED");
    assert!((fill.executed_qty - 2.0).abs() < 1e-12);
    assert!((fill.quote_qty - 100.0).abs() < 1e-12);
    assert!((fill.avg_price - 50.0).abs() < 1e-12);
    assert!((fill.fee_paid_quote - 0.25).abs() < 1e-12);

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "POST con error + reconciliación GET");
    assert!(requests.iter().all(|request| request.signature_ok));
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[1].method, "GET");
    assert_eq!(
        requests[1].target,
        format!("/v2/order?market=ABC-USDC&clientOrderId={client_id}")
    );
}

#[tokio::test]
async fn fees_in_quote_and_base_are_normalized_on_buy_and_sell() {
    let server = MockServer::start().await;
    let broker = test_broker(&server, 2);

    server.push_submit(
        200,
        filled_order_json("buy-quote", "2", "100.0", &[("0.25", "USDC")]),
    );
    let buy_quote = broker
        .buy_market("ABC-USDC", "2", &new_client_id(), BUY_LIMITS)
        .await
        .expect("compra con comisión en quote");
    assert!((buy_quote.executed_qty - 2.0).abs() < 1e-12);
    assert!((buy_quote.quote_qty - 100.0).abs() < 1e-12);
    assert!((buy_quote.avg_price - 50.0).abs() < 1e-12);
    assert!((buy_quote.fee_quote - 0.25).abs() < 1e-12);
    assert!((buy_quote.fee_paid_quote - 0.25).abs() < 1e-12);
    assert!((buy_quote.fee_pct - 0.25).abs() < 1e-9);
    assert!((buy_quote.quote_qty + buy_quote.fee_paid_quote - 100.25).abs() < 1e-12);

    server.push_submit(
        200,
        filled_order_json("buy-base", "2", "100.0", &[("0.01", "ABC")]),
    );
    let buy_base = broker
        .buy_market("ABC-USDC", "2", &new_client_id(), BUY_LIMITS)
        .await
        .expect("compra con comisión en base");
    assert!((buy_base.executed_qty - 1.99).abs() < 1e-12);
    assert!((buy_base.quote_qty - 100.0).abs() < 1e-12);
    assert!((buy_base.avg_price - 50.0).abs() < 1e-12);
    assert!((buy_base.fee_quote - 0.5).abs() < 1e-12);
    assert_eq!(buy_base.fee_paid_quote, 0.0);
    assert!((buy_base.fee_pct - 0.5).abs() < 1e-9);
    // La comisión en base ya reduce la cantidad recibida; no se suma otra vez al coste en quote.
    assert!((buy_base.quote_qty + buy_base.fee_paid_quote - 100.0).abs() < 1e-12);

    server.push_submit(
        200,
        filled_order_json("sell-quote", "2", "99.8", &[("0.2495", "USDC")]),
    );
    let sell_quote = broker
        .sell_market("ABC-USDC", "2", &new_client_id())
        .await
        .expect("venta con comisión en quote");
    assert!((sell_quote.executed_qty - 2.0).abs() < 1e-12);
    assert!((sell_quote.quote_qty - 99.8).abs() < 1e-12);
    assert!((sell_quote.avg_price - 49.9).abs() < 1e-9);
    assert!((sell_quote.fee_quote - 0.2495).abs() < 1e-12);
    assert!((sell_quote.fee_paid_quote - 0.2495).abs() < 1e-12);
    assert!((sell_quote.fee_pct - 0.25).abs() < 1e-9);

    server.push_submit(
        200,
        filled_order_json("sell-base", "2", "99.8", &[("0.01", "ABC")]),
    );
    let sell_base = broker
        .sell_market("ABC-USDC", "2", &new_client_id())
        .await
        .expect("venta con comisión en base");
    assert!((sell_base.executed_qty - 2.0).abs() < 1e-12);
    assert!((sell_base.quote_qty - 99.8).abs() < 1e-12);
    assert!((sell_base.avg_price - 49.9).abs() < 1e-9);
    assert!((sell_base.fee_quote - 0.499).abs() < 1e-12);
    assert_eq!(sell_base.fee_paid_quote, 0.0);
    assert!((sell_base.fee_pct - 0.5).abs() < 1e-9);

    let requests = server.requests();
    assert!(requests.iter().all(|request| request.signature_ok));
    let sides: Vec<String> = requests
        .iter()
        .filter(|request| request.method == "POST")
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).expect("JSON de orden");
            body["side"].as_str().unwrap_or("").to_string()
        })
        .collect();
    assert_eq!(sides, vec!["buy", "buy", "sell", "sell"]);
}

#[tokio::test]
async fn stop_loss_order_uses_bitvavo_trigger_fields_and_can_be_cancelled() {
    let server = MockServer::start().await;
    server.push_submit(200, order_status_json("stop-1", "awaitingTrigger"));
    server.push_cancel(200, json!({ "orderId": "stop-1" }).to_string());
    let broker = test_broker(&server, 2);
    let client_id = new_client_id();

    let order = broker
        .place_stop_loss("ABC-USDC", "2", "45.00", &client_id)
        .await
        .expect("stop loss nativo");
    assert_eq!(order.order_id, "stop-1");
    assert_eq!(order.status, "awaitingTrigger");
    broker
        .cancel_stop_loss("ABC-USDC", "stop-1")
        .await
        .expect("cancelar stop loss nativo");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.signature_ok));
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].target, "/v2/order");
    let sent: Value = serde_json::from_str(&requests[0].body).expect("JSON de protección");
    assert_eq!(sent["market"], "ABC-USDC");
    assert_eq!(sent["side"], "sell");
    assert_eq!(sent["orderType"], "stopLoss");
    assert_eq!(sent["amount"], "2");
    assert_eq!(sent["triggerAmount"], "45.00");
    assert_eq!(sent["triggerType"], "price");
    assert_eq!(sent["triggerReference"], "bestBid");
    assert_eq!(sent["operatorId"], OPERATOR_ID);
    assert_eq!(sent["clientOrderId"], client_id);
    assert_eq!(sent["responseRequired"], true);
    assert_eq!(requests[1].method, "DELETE");
    assert_eq!(
        requests[1].target,
        "/v2/order?market=ABC-USDC&orderId=stop-1&operatorId=77"
    );
}

#[tokio::test]
async fn stop_loss_recovers_from_uncertain_error_by_client_order_id() {
    let server = MockServer::start().await;
    server.push_submit(500, r#"{"errorCode":109,"error":"temporary failure"}"#);
    server.push_order_by_client_id(200, order_status_json("stop-recovered", "awaitingTrigger"));
    let broker = test_broker(&server, 2);
    let client_id = new_client_id();

    let order = broker
        .place_stop_loss("ABC-USDC", "2", "45.00", &client_id)
        .await
        .expect("protección reconciliada");
    assert_eq!(order.order_id, "stop-recovered");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].target,
        format!("/v2/order?market=ABC-USDC&clientOrderId={client_id}")
    );
}

#[tokio::test]
async fn protection_status_reports_filled_open_and_inactive_native_stop() {
    let server = MockServer::start().await;
    server.push_order_by_id(
        200,
        filled_order_json("stop-filled", "2", "179.8", &[("0.4495", "USDC")]),
    );
    server.push_order_by_id(200, order_status_json("stop-open", "awaitingTrigger"));
    server.push_order_by_id(200, order_status_json("stop-canceled", "canceled"));
    let broker = test_broker(&server, 2);

    let filled = broker
        .protection_status("ABC-USDC", "stop-filled", 90.0)
        .await
        .expect("estado ejecutado");
    let ProtectionStatus::Filled(fill) = filled else {
        panic!("debe devolver el fill real de la orden stopLoss");
    };
    assert_eq!(fill.order_id, "stop-filled");
    assert!((fill.executed_qty - 2.0).abs() < 1e-12);
    assert!((fill.avg_price - 89.9).abs() < 1e-9);
    assert!((fill.quote_qty - 179.8).abs() < 1e-12);
    assert!((fill.fee_quote - 0.4495).abs() < 1e-12);
    assert!(fill.slippage_pct > 0.0, "referencia 90 frente a 89,9");

    let open = broker
        .protection_status("ABC-USDC", "stop-open", 90.0)
        .await
        .expect("estado abierto");
    assert!(matches!(open, ProtectionStatus::Open));
    let inactive = broker
        .protection_status("ABC-USDC", "stop-canceled", 90.0)
        .await
        .expect("estado inactivo");
    assert!(matches!(inactive, ProtectionStatus::Inactive));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests
        .iter()
        .all(|request| request.method == "GET" && request.target.contains("/v2/order")));
    assert!(requests[0].target.contains("orderId=stop-filled"));
}

#[tokio::test]
async fn broker_reports_http_timeout_as_exchange_error() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener lento");
    let addr = listener.local_addr().expect("dirección");
    let hold = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });
    let market: Arc<dyn MarketData> = Arc::new(MockMarket {
        book: OrderBook {
            bids: Vec::new(),
            asks: Vec::new(),
        },
    });
    let broker = LiveBroker::new(
        format!("http://{addr}/v2"),
        LiveCredentials {
            api_key: TEST_KEY.to_string(),
            api_secret: TEST_SECRET.to_string(),
            operator_id: OPERATOR_ID,
        },
        "USDC".to_string(),
        market,
        test_rules(),
        ApiMetrics::new(),
    )
    .expect("broker")
    .with_request_timeout(Duration::from_millis(60));
    let error = broker
        .balances()
        .await
        .expect_err("el timeout debe devolver error");
    assert!(matches!(error, ExchangeError::Http(_)), "error={error:?}");
    hold.abort();
}
