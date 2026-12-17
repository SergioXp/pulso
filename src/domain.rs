use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Modo de ejecución del bot: papel (wallet simulada) o live (órdenes reales en Bitvavo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TradingMode {
    Paper,
    Live,
}

impl TradingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TradingMode::Paper => "paper",
            TradingMode::Live => "live",
        }
    }

    pub fn is_live(self) -> bool {
        matches!(self, TradingMode::Live)
    }
}

impl std::str::FromStr for TradingMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "paper" => Ok(TradingMode::Paper),
            "live" => Ok(TradingMode::Live),
            other => Err(format!("modo '{other}' no válido; usa paper o live")),
        }
    }
}

impl std::fmt::Display for TradingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Dirección de la tendencia según las medias móviles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trend {
    Bullish,
    Bearish,
    Neutral,
}

impl Trend {
    pub fn as_str(self) -> &'static str {
        match self {
            Trend::Bullish => "alcista",
            Trend::Bearish => "bajista",
            Trend::Neutral => "neutral",
        }
    }
}

/// Motivo por el que el agente de ventas cierra una posición.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitReason {
    StopLoss,
    TrailingStop,
    TakeProfit,
    Manual,
}

impl ExitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ExitReason::StopLoss => "stop loss",
            ExitReason::TrailingStop => "trailing stop",
            ExitReason::TakeProfit => "take profit",
            ExitReason::Manual => "cierre manual",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrderSide {
    Buy,
    Sell,
}

/// Datos resumidos del ticker de 24 horas de un par.
#[derive(Debug, Clone)]
pub struct Ticker24h {
    pub symbol: String,
    pub last_price: f64,
    pub price_change_percent: f64,
    pub quote_volume: f64,
    pub high_price: f64,
    pub low_price: f64,
    pub base_volume: f64,
    pub bid: f64,
    pub ask: f64,
}

/// Moneda candidata que sale del agente de búsqueda.
#[derive(Debug, Clone)]
pub struct TickerCandidate {
    pub symbol: String,
    pub base_asset: String,
    pub last_price: f64,
    pub price_change_24h_pct: f64,
    pub quote_volume_24h: f64,
    pub base_volume_24h: f64,
    pub high_24h: f64,
    pub low_24h: f64,
    pub bid: f64,
    pub ask: f64,
    pub spread_pct: f64,
    pub rank_score: f64,
}

/// Vela OHLCV (solo los campos que usa la estrategia).
#[derive(Debug, Clone)]
pub struct Candle {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub close_time: u64,
}

/// Resultado del análisis técnico de una moneda.
#[derive(Debug, Clone)]
pub struct CoinAnalysis {
    pub symbol: String,
    pub price: f64,
    pub score: f64,
    pub trend: Trend,
    pub rsi: f64,
    pub atr_pct: f64,
    pub volume_ratio: f64,
    pub spread_pct: f64,
    pub reasons: Vec<String>,
}

/// Propuesta de compra que sale del filtro hacia el comprador.
#[derive(Debug, Clone)]
pub struct TradeProposal {
    pub symbol: String,
    pub price: f64,
    pub quantity: f64,
    pub notional_quote: f64,
    pub stop_loss: f64,
    pub take_profit: f64,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub risk_quote: f64,
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Resultado de una orden ejecutada (real o simulada).
#[derive(Debug, Clone, Serialize)]
pub struct Fill {
    pub order_id: String,
    pub client_order_id: String,
    pub symbol: String,
    pub side: OrderSide,
    pub executed_qty: f64,
    /// Nocional bruto ejecutado (sin comisión).
    pub quote_qty: f64,
    pub avg_price: f64,
    pub status: String,
    /// Valor total de la comisión convertido a la moneda cotizada (incluye comisiones cobradas en el activo base).
    pub fee_quote: f64,
    /// Comisión pagada realmente en la moneda cotizada (sin convertir comisiones cobradas en otro activo).
    pub fee_paid_quote: f64,
    pub fee_pct: f64,
    /// Precio de referencia: punto medio del libro en el momento de la orden.
    pub reference_price: f64,
    pub best_bid: f64,
    pub best_ask: f64,
    pub spread_pct: f64,
    /// Diferencia adversa del precio medio frente al punto medio (%).
    pub slippage_pct: f64,
    pub book_levels_used: usize,
}

/// Posición abierta que vigila el agente de ventas.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    pub id: String,
    pub symbol: String,
    pub base_asset: String,
    pub quantity: f64,
    pub entry_price: f64,
    pub initial_stop_loss: f64,
    pub stop_loss: f64,
    pub take_profit: f64,
    pub highest_price: f64,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub trailing_stop_pct: f64,
    pub breakeven_at_r: f64,
    pub opened_at: DateTime<Utc>,
    pub score: f64,
    pub entry_order_id: String,
    pub entry_client_order_id: String,
    /// Coste total de entrada: nocional + comisión de compra.
    pub quote_invested: f64,
    pub reasons: Vec<String>,
    #[serde(default)]
    pub entry_fee_quote: f64,
    #[serde(default)]
    pub entry_slippage_pct: f64,
    #[serde(default)]
    pub entry_spread_pct: f64,
    #[serde(default)]
    pub entry_reference_price: f64,
    /// Orden de protección nativa (stopLoss) abierta en el exchange, solo en modo live.
    #[serde(default)]
    pub protection_order_id: Option<String>,
    /// Precio de disparo de la orden de protección nativa.
    #[serde(default)]
    pub protection_price: Option<f64>,
}

impl Position {
    /// Cotización del par, deducida del símbolo (por ejemplo ADA-EUR -> EUR).
    pub fn quote_asset(&self) -> &str {
        self.symbol
            .rsplit_once('-')
            .map(|(_, quote)| quote)
            .unwrap_or("")
    }

    /// Distancia (en precio) entre la entrada y el stop inicial = 1R.
    pub fn risk_per_unit(&self) -> f64 {
        (self.entry_price - self.initial_stop_loss).max(0.0)
    }

    /// Nocional bruto de entrada (sin comisión).
    pub fn entry_notional(&self) -> f64 {
        (self.entry_price * self.quantity).max(0.0)
    }

    /// Comisión de entrada; si faltara en una posición antigua, se estima con la comisión actual.
    pub fn resolved_entry_fee(&self, fee_pct: f64) -> f64 {
        if self.entry_fee_quote > 0.0 {
            self.entry_fee_quote
        } else {
            self.entry_notional() * fee_pct / 100.0
        }
    }

    /// Coste total de entrada; si faltara en una posición antigua, se estima.
    pub fn resolved_quote_invested(&self, fee_pct: f64) -> f64 {
        if self.quote_invested > 0.0 {
            self.quote_invested
        } else {
            self.entry_notional() + self.resolved_entry_fee(fee_pct)
        }
    }
}
