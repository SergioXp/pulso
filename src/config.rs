use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::domain::TradingMode;
use crate::exchange::catalog;
use crate::exchange::ExchangeInfo;

pub const EXCHANGE_ID: &str = "bitvavo";
pub const DEFAULT_EXCLUDED_BASES: &str =
    "USDC,USDCV,EURC,USDT,FDUSD,TUSD,BUSD,USDP,DAI,EUR,EURI,AEUR,USD1,RLUSD,USDE,USDS,PYUSD,BFUSD,XUSD";
pub const BITVAVO_DEFAULT_BASE_URL: &str = "https://api.bitvavo.com/v2";
pub const DEFAULT_LIVE_FEE_PCT: f64 = 0.25;
/// Bitvavo devuelve como máximo 1000 velas por petición y la última está en formación.
pub const MAX_ANALYSIS_CANDLES: usize = 999;
pub const MAX_OPEN_POSITIONS: usize = 50;
pub const MAX_NEW_POSITIONS_PER_SCAN: usize = 50;

/// Configuración completa, cargada desde variables de entorno.
#[derive(Debug, Clone)]
pub struct Config {
    pub trading_mode: TradingMode,
    pub exchange: String,
    /// Moneda de valoración para métricas agregadas y moneda principal del panel.
    pub quote_asset: String,
    /// Cotizaciones habilitadas según la selección de mercados del exchange.
    pub quote_assets: Vec<String>,
    /// Selección persistente de mercados del exchange: cotización -> bases elegidas.
    pub exchange_markets: ExchangeMarketsConfig,
    pub bitvavo_base_url: String,
    pub dashboard_host: String,
    pub dashboard_port: u16,
    pub state_dir: PathBuf,
    pub log_dir: PathBuf,

    // Ritmo
    pub scan_interval_secs: u64,
    pub sell_check_interval_secs: u64,
    pub heartbeat_interval_secs: u64,
    pub reconcile_interval_secs: u64,

    // Scanner
    pub min_quote_volume: f64,
    pub max_candidates: usize,
    pub excluded_symbols: HashSet<String>,
    pub excluded_bases: HashSet<String>,

    // Analizador
    pub analysis_interval: String,
    pub analysis_candles: usize,

    // Filtro
    pub min_score: f64,
    pub min_rsi: f64,
    pub max_rsi: f64,
    pub min_volume_ratio: f64,
    pub min_atr_pct: f64,
    pub max_atr_pct: f64,
    pub max_spread_pct: f64,
    pub max_slippage_pct: f64,
    pub require_uptrend: bool,
    pub max_open_positions: usize,
    pub max_new_positions_per_scan: usize,

    // Riesgo
    pub risk_per_trade_pct: f64,
    pub max_position_pct: f64,
    pub min_order_quote: f64,
    pub buy_buffer_pct: f64,
    pub stop_atr_multiplier: f64,
    pub min_stop_pct: f64,
    pub max_stop_pct: f64,
    pub risk_reward_ratio: f64,
    pub trailing_stop_pct: f64,
    pub breakeven_at_r: f64,
    pub cooldown_after_stop_minutes: u32,
    pub max_daily_loss_pct: f64,
    pub max_drawdown_pct: f64,
    // Límites de cartera (0 desactiva cada límite; correlación 0 también desactiva)
    pub max_portfolio_exposure_pct: f64,
    pub max_base_concentration_pct: f64,
    pub max_quote_concentration_pct: f64,
    pub max_correlation: f64,

    // Modo papel
    pub paper_starting_quote: f64,
    /// Saldo inicial por cotización (EUR, USDC...); si falta una, se usa `paper_starting_quote`.
    pub paper_starting_quotes: BTreeMap<String, f64>,
    pub paper_fee_pct: f64,

    // Modo live (estimación para métricas; las comisiones reales salen de los fills)
    pub live_fee_pct: f64,
}

/// Configuración compartida entre agentes y dashboard; se actualiza en caliente.
pub type SharedConfig = std::sync::Arc<tokio::sync::RwLock<Config>>;

impl Default for Config {
    fn default() -> Self {
        Self {
            trading_mode: TradingMode::Paper,
            exchange: EXCHANGE_ID.to_string(),
            quote_asset: "USDC".to_string(),
            quote_assets: vec!["USDC".to_string()],
            exchange_markets: ExchangeMarketsConfig::default(),
            bitvavo_base_url: BITVAVO_DEFAULT_BASE_URL.to_string(),
            dashboard_host: "127.0.0.1".to_string(),
            dashboard_port: 8787,
            state_dir: PathBuf::from("state"),
            log_dir: PathBuf::from("logs"),
            scan_interval_secs: 300,
            sell_check_interval_secs: 10,
            heartbeat_interval_secs: 60,
            reconcile_interval_secs: 60,
            min_quote_volume: 10_000.0,
            max_candidates: 20,
            excluded_symbols: HashSet::new(),
            excluded_bases: parse_csv_set(DEFAULT_EXCLUDED_BASES),
            analysis_interval: "1h".to_string(),
            analysis_candles: 100,
            min_score: 65.0,
            min_rsi: 45.0,
            max_rsi: 70.0,
            min_volume_ratio: 1.0,
            min_atr_pct: 0.5,
            max_atr_pct: 6.0,
            max_spread_pct: default_max_spread_pct(),
            max_slippage_pct: default_max_slippage_pct(),
            require_uptrend: true,
            max_open_positions: 3,
            max_new_positions_per_scan: 1,
            risk_per_trade_pct: 1.0,
            max_position_pct: 25.0,
            min_order_quote: 10.0,
            buy_buffer_pct: 0.5,
            stop_atr_multiplier: 2.0,
            min_stop_pct: 1.5,
            max_stop_pct: 6.0,
            risk_reward_ratio: 2.0,
            trailing_stop_pct: 2.0,
            breakeven_at_r: 1.0,
            cooldown_after_stop_minutes: 60,
            max_daily_loss_pct: 3.0,
            max_drawdown_pct: 10.0,
            max_portfolio_exposure_pct: 80.0,
            max_base_concentration_pct: 40.0,
            max_quote_concentration_pct: 80.0,
            max_correlation: 0.85,
            paper_starting_quote: 1000.0,
            paper_starting_quotes: BTreeMap::new(),
            paper_fee_pct: 0.05,
            live_fee_pct: DEFAULT_LIVE_FEE_PCT,
        }
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let defaults = Self::default();
        let mode_raw = env_opt("TRADING_MODE").unwrap_or_else(|| "paper".to_string());
        let trading_mode = mode_raw.parse::<TradingMode>().map_err(|error| {
            anyhow!("TRADING_MODE='{mode_raw}' no es válido ({error}). Usa 'paper' o 'live'.")
        })?;
        let excluded_bases = env_opt("EXCLUDED_BASES")
            .map(|value| parse_csv_set(&value))
            .unwrap_or_else(|| defaults.excluded_bases.clone());
        let excluded_symbols = env_opt("EXCLUDED_SYMBOLS")
            .map(|value| parse_csv_set(&value))
            .unwrap_or_default();
        let mut quote_assets: Vec<String> = env_opt("QUOTE_ASSETS")
            .map(|value| parse_csv_vec(&value))
            .filter(|values| !values.is_empty())
            .or_else(|| env_opt("QUOTE_ASSET").map(|value| vec![value.to_uppercase()]))
            .unwrap_or_else(|| defaults.quote_assets.clone());
        quote_assets.sort();
        quote_assets.dedup();
        let quote_asset = env_opt("QUOTE_ASSET")
            .map(|value| value.to_uppercase())
            .filter(|value| quote_assets.contains(value))
            .unwrap_or_else(|| {
                if quote_assets.iter().any(|quote| quote == "USDC") {
                    "USDC".to_string()
                } else {
                    quote_assets[0].clone()
                }
            });

        let exchange = env_opt("EXCHANGE")
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| defaults.exchange.clone());
        let cfg = Self {
            trading_mode,
            exchange,
            quote_asset,
            quote_assets,
            exchange_markets: ExchangeMarketsConfig::default(),
            bitvavo_base_url: env_opt("BITVAVO_BASE_URL")
                .unwrap_or(defaults.bitvavo_base_url)
                .trim_end_matches('/')
                .to_string(),
            dashboard_host: env_opt("DASHBOARD_HOST").unwrap_or(defaults.dashboard_host),
            dashboard_port: parse_env("DASHBOARD_PORT", defaults.dashboard_port)?,
            state_dir: env_opt("STATE_DIR")
                .map(PathBuf::from)
                .unwrap_or(defaults.state_dir),
            log_dir: env_opt("LOG_DIR")
                .map(PathBuf::from)
                .unwrap_or(defaults.log_dir),

            scan_interval_secs: parse_env("SCAN_INTERVAL_SECS", defaults.scan_interval_secs)?,
            sell_check_interval_secs: parse_env(
                "SELL_CHECK_INTERVAL_SECS",
                defaults.sell_check_interval_secs,
            )?,
            heartbeat_interval_secs: parse_env(
                "HEARTBEAT_INTERVAL_SECS",
                defaults.heartbeat_interval_secs,
            )?,
            reconcile_interval_secs: parse_env(
                "RECONCILE_INTERVAL_SECS",
                defaults.reconcile_interval_secs,
            )?,

            min_quote_volume: parse_env("MIN_QUOTE_VOLUME", defaults.min_quote_volume)?,
            max_candidates: parse_env("MAX_CANDIDATES", defaults.max_candidates)?,
            excluded_symbols,
            excluded_bases,

            analysis_interval: env_opt("ANALYSIS_INTERVAL").unwrap_or(defaults.analysis_interval),
            analysis_candles: parse_env("ANALYSIS_CANDLES", defaults.analysis_candles)?,

            min_score: parse_env("MIN_SCORE", defaults.min_score)?,
            min_rsi: parse_env("MIN_RSI", defaults.min_rsi)?,
            max_rsi: parse_env("MAX_RSI", defaults.max_rsi)?,
            min_volume_ratio: parse_env("MIN_VOLUME_RATIO", defaults.min_volume_ratio)?,
            min_atr_pct: parse_env("MIN_ATR_PCT", defaults.min_atr_pct)?,
            max_atr_pct: parse_env("MAX_ATR_PCT", defaults.max_atr_pct)?,
            max_spread_pct: parse_env("MAX_SPREAD_PCT", defaults.max_spread_pct)?,
            max_slippage_pct: parse_env("MAX_SLIPPAGE_PCT", defaults.max_slippage_pct)?,
            require_uptrend: parse_bool_env("REQUIRE_UPTREND", defaults.require_uptrend)?,
            max_open_positions: parse_env("MAX_OPEN_POSITIONS", defaults.max_open_positions)?,
            max_new_positions_per_scan: parse_env(
                "MAX_NEW_POSITIONS_PER_SCAN",
                defaults.max_new_positions_per_scan,
            )?,

            risk_per_trade_pct: parse_env("RISK_PER_TRADE_PCT", defaults.risk_per_trade_pct)?,
            max_position_pct: parse_env("MAX_POSITION_PCT", defaults.max_position_pct)?,
            min_order_quote: parse_env("MIN_ORDER_QUOTE", defaults.min_order_quote)?,
            buy_buffer_pct: parse_env("BUY_BUFFER_PCT", defaults.buy_buffer_pct)?,
            stop_atr_multiplier: parse_env("STOP_ATR_MULTIPLIER", defaults.stop_atr_multiplier)?,
            min_stop_pct: parse_env("MIN_STOP_PCT", defaults.min_stop_pct)?,
            max_stop_pct: parse_env("MAX_STOP_PCT", defaults.max_stop_pct)?,
            risk_reward_ratio: parse_env("RISK_REWARD_RATIO", defaults.risk_reward_ratio)?,
            trailing_stop_pct: parse_env("TRAILING_STOP_PCT", defaults.trailing_stop_pct)?,
            breakeven_at_r: parse_env("BREAKEVEN_AT_R", defaults.breakeven_at_r)?,
            cooldown_after_stop_minutes: parse_env(
                "COOLDOWN_AFTER_STOP_MINUTES",
                defaults.cooldown_after_stop_minutes,
            )?,
            max_daily_loss_pct: parse_env("MAX_DAILY_LOSS_PCT", defaults.max_daily_loss_pct)?,
            max_drawdown_pct: parse_env("MAX_DRAWDOWN_PCT", defaults.max_drawdown_pct)?,
            max_portfolio_exposure_pct: parse_env(
                "MAX_PORTFOLIO_EXPOSURE_PCT",
                defaults.max_portfolio_exposure_pct,
            )?,
            max_base_concentration_pct: parse_env(
                "MAX_BASE_CONCENTRATION_PCT",
                defaults.max_base_concentration_pct,
            )?,
            max_quote_concentration_pct: parse_env(
                "MAX_QUOTE_CONCENTRATION_PCT",
                defaults.max_quote_concentration_pct,
            )?,
            max_correlation: parse_env("MAX_CORRELATION", defaults.max_correlation)?,

            paper_starting_quote: parse_env("PAPER_STARTING_QUOTE", defaults.paper_starting_quote)?,
            paper_starting_quotes: defaults.paper_starting_quotes,
            paper_fee_pct: parse_env("PAPER_FEE_PCT", defaults.paper_fee_pct)?,
            live_fee_pct: parse_env("LIVE_FEE_PCT", defaults.live_fee_pct)?,
        };

        cfg.validate()?;
        Ok(cfg)
    }

    pub fn runtime_config_path(&self) -> PathBuf {
        self.state_dir
            .join(self.trading_mode.as_str())
            .join("config.json")
    }

    pub fn exchange_markets_path(&self) -> PathBuf {
        exchange_markets_path(&self.state_dir, self.trading_mode, &self.exchange)
    }

    /// Indica si un mercado está seleccionado para operar en el exchange actual.
    pub fn is_market_enabled(&self, rule: &crate::exchange::SymbolRules) -> bool {
        rule.is_trading()
            && self
                .exchange_markets
                .is_selected(&rule.quote_asset, &rule.base_asset)
    }

    /// Aplica una selección ya validada: fija cotizaciones habilitadas y moneda de valoración.
    pub fn apply_market_selection(
        &mut self,
        selection: ExchangeMarketsConfig,
        rules: &ExchangeInfo,
    ) -> Result<()> {
        let selection = selection.sanitized(rules);
        if selection.quotes.is_empty() {
            bail!("Selecciona al menos un mercado para operar.");
        }
        let quote_assets = selection.enabled_quotes();
        if quote_assets.is_empty() {
            bail!("Selecciona al menos un mercado para operar.");
        }
        let primary = if quote_assets.contains(&self.quote_asset) {
            self.quote_asset.clone()
        } else if quote_assets.iter().any(|quote| quote == "USDC") {
            "USDC".to_string()
        } else {
            quote_assets[0].clone()
        };
        self.exchange_markets = selection;
        self.quote_assets = quote_assets;
        self.quote_asset = primary;
        Ok(())
    }

    /// Comisión usada para estimaciones y márgenes según el modo activo.
    pub fn effective_fee_pct(&self) -> f64 {
        if self.trading_mode.is_live() {
            self.live_fee_pct
        } else {
            self.paper_fee_pct
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.quote_assets.is_empty() {
            bail!("Debe haber al menos una cotización habilitada.");
        }
        for quote in &self.quote_assets {
            if quote.is_empty()
                || !quote
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                bail!("Las cotizaciones deben estar en mayúsculas, por ejemplo USDC o EUR.");
            }
        }
        if !self.quote_assets.contains(&self.quote_asset) {
            bail!("QUOTE_ASSET debe ser una de las cotizaciones habilitadas.");
        }
        if !is_valid_base_url(&self.bitvavo_base_url) {
            bail!("BITVAVO_BASE_URL debe ser una URL válida que empiece por http:// o https://.");
        }
        if self.dashboard_host.trim().is_empty() {
            bail!("DASHBOARD_HOST no puede estar vacío.");
        }

        if self.scan_interval_secs < 60 {
            bail!("SCAN_INTERVAL_SECS debe ser al menos 60 s para no agotar el límite de la API de Bitvavo.");
        }
        if self.sell_check_interval_secs == 0 {
            bail!("SELL_CHECK_INTERVAL_SECS debe ser mayor que 0.");
        }
        if self.heartbeat_interval_secs == 0 {
            bail!("HEARTBEAT_INTERVAL_SECS debe ser mayor que 0.");
        }
        if self.reconcile_interval_secs == 0 {
            bail!("RECONCILE_INTERVAL_SECS debe ser mayor que 0.");
        }
        if !(1..=50).contains(&self.max_candidates) {
            bail!("MAX_CANDIDATES debe estar entre 1 y 50.");
        }
        if !(60..=MAX_ANALYSIS_CANDLES).contains(&self.analysis_candles) {
            bail!(
                "ANALYSIS_CANDLES debe estar entre 60 y {MAX_ANALYSIS_CANDLES} (cien velas menos una en formación)."
            );
        }
        if !is_valid_interval(&self.analysis_interval) {
            bail!(
                "ANALYSIS_INTERVAL inválido: '{}'. Bitvavo admite 1m, 5m, 15m, 30m, 1h, 2h, 4h, 6h, 8h, 12h o 1d.",
                self.analysis_interval
            );
        }
        if self.min_quote_volume < 0.0 || !self.min_quote_volume.is_finite() {
            bail!("MIN_QUOTE_VOLUME no puede ser negativo.");
        }
        if !(0.0..=100.0).contains(&self.min_score) {
            bail!("MIN_SCORE debe estar entre 0 y 100.");
        }
        if !(0.0..=100.0).contains(&self.min_rsi) || !(0.0..=100.0).contains(&self.max_rsi) {
            bail!("MIN_RSI y MAX_RSI deben estar entre 0 y 100.");
        }
        if self.min_rsi >= self.max_rsi {
            bail!("MIN_RSI debe ser menor que MAX_RSI.");
        }
        if self.min_volume_ratio < 0.0 {
            bail!("MIN_VOLUME_RATIO no puede ser negativo.");
        }
        if self.min_atr_pct <= 0.0
            || self.max_atr_pct <= 0.0
            || self.min_atr_pct >= self.max_atr_pct
        {
            bail!("Debe cumplirse 0 < MIN_ATR_PCT < MAX_ATR_PCT.");
        }
        if self.max_spread_pct <= 0.0 || self.max_spread_pct > 5.0 {
            bail!("MAX_SPREAD_PCT debe estar entre 0 (exclusivo) y 5.");
        }
        if self.max_slippage_pct <= 0.0 || self.max_slippage_pct > 5.0 {
            bail!("MAX_SLIPPAGE_PCT debe estar entre 0 (exclusivo) y 5.");
        }
        if !(1..=MAX_OPEN_POSITIONS).contains(&self.max_open_positions) {
            bail!("MAX_OPEN_POSITIONS debe estar entre 1 y {MAX_OPEN_POSITIONS}.");
        }
        if !(1..=MAX_NEW_POSITIONS_PER_SCAN).contains(&self.max_new_positions_per_scan) {
            bail!("MAX_NEW_POSITIONS_PER_SCAN debe estar entre 1 y {MAX_NEW_POSITIONS_PER_SCAN}.");
        }
        if self.risk_per_trade_pct <= 0.0 || self.risk_per_trade_pct > 10.0 {
            bail!("RISK_PER_TRADE_PCT debe estar entre 0 (exclusivo) y 10.");
        }
        if self.max_position_pct <= 0.0 || self.max_position_pct > 100.0 {
            bail!("MAX_POSITION_PCT debe estar entre 0 (exclusivo) y 100.");
        }
        if self.min_order_quote <= 0.0 {
            bail!("MIN_ORDER_QUOTE debe ser mayor que 0.");
        }
        if !(0.0..=5.0).contains(&self.buy_buffer_pct) {
            bail!("BUY_BUFFER_PCT debe estar entre 0 y 5.");
        }
        if self.stop_atr_multiplier <= 0.0 {
            bail!("STOP_ATR_MULTIPLIER debe ser mayor que 0.");
        }
        if self.min_stop_pct <= 0.0 || self.max_stop_pct < self.min_stop_pct {
            bail!("Debe cumplirse 0 < MIN_STOP_PCT <= MAX_STOP_PCT.");
        }
        if self.max_stop_pct >= 50.0 {
            bail!("MAX_STOP_PCT debe ser menor que 50.");
        }
        // El riesgo nominal debe poder alcanzarse con el tope de posición y el stop máximo.
        let max_risk_by_cap_pct = self.max_position_pct * self.max_stop_pct / 100.0;
        if self.risk_per_trade_pct > max_risk_by_cap_pct + 1e-9 {
            bail!(
                "RISK_PER_TRADE_PCT ({:.2} %) supera el riesgo máximo posible con MAX_POSITION_PCT × MAX_STOP_PCT ({:.2} %). Baja el riesgo nominal o amplía el tope de posición o el stop máximo.",
                self.risk_per_trade_pct,
                max_risk_by_cap_pct
            );
        }
        if self.risk_reward_ratio <= 0.0 {
            bail!("RISK_REWARD_RATIO debe ser mayor que 0.");
        }
        if !(0.0..=20.0).contains(&self.trailing_stop_pct) {
            bail!("TRAILING_STOP_PCT debe estar entre 0 y 20 (0 lo desactiva).");
        }
        if self.breakeven_at_r <= 0.0 || self.breakeven_at_r > 10.0 {
            bail!("BREAKEVEN_AT_R debe estar entre 0 (exclusivo) y 10.");
        }
        if self.cooldown_after_stop_minutes > 10_080 {
            bail!("COOLDOWN_AFTER_STOP_MINUTES debe estar entre 0 y 10080 (7 días).");
        }
        if !(0.0..=100.0).contains(&self.max_daily_loss_pct) {
            bail!("MAX_DAILY_LOSS_PCT debe estar entre 0 y 100 (0 lo desactiva).");
        }
        if !(0.0..=100.0).contains(&self.max_drawdown_pct) {
            bail!("MAX_DRAWDOWN_PCT debe estar entre 0 y 100 (0 lo desactiva).");
        }
        if !(0.0..=100.0).contains(&self.max_portfolio_exposure_pct) {
            bail!("MAX_PORTFOLIO_EXPOSURE_PCT debe estar entre 0 y 100 (0 lo desactiva).");
        }
        if !(0.0..=100.0).contains(&self.max_base_concentration_pct) {
            bail!("MAX_BASE_CONCENTRATION_PCT debe estar entre 0 y 100 (0 lo desactiva).");
        }
        if !(0.0..=100.0).contains(&self.max_quote_concentration_pct) {
            bail!("MAX_QUOTE_CONCENTRATION_PCT debe estar entre 0 y 100 (0 lo desactiva).");
        }
        if !(0.0..=1.0).contains(&self.max_correlation) {
            bail!("MAX_CORRELATION debe estar entre 0 y 1 (0 lo desactiva).");
        }
        if !self.paper_starting_quote.is_finite()
            || self.paper_starting_quote <= 0.0
            || self.paper_starting_quote > 1_000_000_000_000.0
        {
            bail!("PAPER_STARTING_QUOTE debe ser un número mayor que 0 y como máximo un billón.");
        }
        for (quote, amount) in &self.paper_starting_quotes {
            if quote.is_empty()
                || !quote
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                bail!
                    ("Las cotizaciones del saldo de papel deben estar en mayúsculas, por ejemplo EUR o USDC.")
            }
            if !amount.is_finite() || *amount < 0.0 || *amount > 1_000_000_000_000.0 {
                bail!("El saldo de papel para {quote} debe ser un número entre 0 y 1 billón.");
            }
        }
        if !self.paper_starting_quotes.is_empty()
            && !self
                .paper_starting_quotes
                .values()
                .any(|amount| *amount > 0.0)
        {
            bail!("Al menos una cotización debe tener dinero en cartera en modo papel.");
        }
        if !(0.0..=5.0).contains(&self.paper_fee_pct) {
            bail!("PAPER_FEE_PCT debe estar entre 0 y 5.");
        }
        if !(0.0..=5.0).contains(&self.live_fee_pct) {
            bail!("LIVE_FEE_PCT debe estar entre 0 y 5.");
        }
        for (name, value) in [
            ("MIN_QUOTE_VOLUME", self.min_quote_volume),
            ("MIN_SCORE", self.min_score),
            ("MIN_RSI", self.min_rsi),
            ("MAX_RSI", self.max_rsi),
            ("MIN_VOLUME_RATIO", self.min_volume_ratio),
            ("MIN_ATR_PCT", self.min_atr_pct),
            ("MAX_ATR_PCT", self.max_atr_pct),
            ("MAX_SPREAD_PCT", self.max_spread_pct),
            ("MAX_SLIPPAGE_PCT", self.max_slippage_pct),
            ("RISK_PER_TRADE_PCT", self.risk_per_trade_pct),
            ("MAX_POSITION_PCT", self.max_position_pct),
            ("MIN_ORDER_QUOTE", self.min_order_quote),
            ("BUY_BUFFER_PCT", self.buy_buffer_pct),
            ("STOP_ATR_MULTIPLIER", self.stop_atr_multiplier),
            ("MIN_STOP_PCT", self.min_stop_pct),
            ("MAX_STOP_PCT", self.max_stop_pct),
            ("RISK_REWARD_RATIO", self.risk_reward_ratio),
            ("TRAILING_STOP_PCT", self.trailing_stop_pct),
            ("BREAKEVEN_AT_R", self.breakeven_at_r),
            ("MAX_DAILY_LOSS_PCT", self.max_daily_loss_pct),
            ("MAX_DRAWDOWN_PCT", self.max_drawdown_pct),
            (
                "MAX_PORTFOLIO_EXPOSURE_PCT",
                self.max_portfolio_exposure_pct,
            ),
            (
                "MAX_BASE_CONCENTRATION_PCT",
                self.max_base_concentration_pct,
            ),
            (
                "MAX_QUOTE_CONCENTRATION_PCT",
                self.max_quote_concentration_pct,
            ),
            ("MAX_CORRELATION", self.max_correlation),
            ("PAPER_STARTING_QUOTE", self.paper_starting_quote),
            ("PAPER_FEE_PCT", self.paper_fee_pct),
            ("LIVE_FEE_PCT", self.live_fee_pct),
        ] {
            if !value.is_finite() {
                bail!("{name} debe ser un número válido.");
            }
        }
        Ok(())
    }
}

fn default_reconcile_interval_secs() -> u64 {
    60
}

fn default_max_spread_pct() -> f64 {
    0.5
}

fn default_max_slippage_pct() -> f64 {
    0.4
}

fn default_cooldown_after_stop_minutes() -> u32 {
    60
}

fn default_max_daily_loss_pct() -> f64 {
    3.0
}

fn default_max_drawdown_pct() -> f64 {
    10.0
}

fn default_max_portfolio_exposure_pct() -> f64 {
    80.0
}

fn default_max_base_concentration_pct() -> f64 {
    40.0
}

fn default_max_quote_concentration_pct() -> f64 {
    80.0
}

fn default_max_correlation() -> f64 {
    0.85
}

/// Selección de mercados de un exchange: por cada cotización, todas las bases o solo algunas.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ExchangeMarketsConfig {
    #[serde(default)]
    pub quotes: BTreeMap<String, QuoteGroupSelection>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct QuoteGroupSelection {
    /// `true` opera con todas las bases disponibles de esta cotización.
    #[serde(default)]
    pub all: bool,
    /// Bases elegidas cuando `all` es `false`. Si está vacía, no se opera ninguna.
    #[serde(default)]
    pub bases: Vec<String>,
}

impl ExchangeMarketsConfig {
    pub fn normalized(mut self) -> Self {
        let mut quotes = BTreeMap::new();
        for (quote, group) in self.quotes {
            let quote = quote.trim().to_uppercase();
            if quote.is_empty() {
                continue;
            }
            let mut bases: Vec<String> = group
                .bases
                .into_iter()
                .map(|base| base.trim().to_uppercase())
                .filter(|base| !base.is_empty())
                .collect();
            bases.sort();
            bases.dedup();
            if group.all {
                bases.clear();
            }
            quotes.insert(
                quote,
                QuoteGroupSelection {
                    all: group.all,
                    bases,
                },
            );
        }
        self.quotes = quotes;
        self
    }

    pub fn is_selected(&self, quote: &str, base: &str) -> bool {
        let quote = quote.trim().to_uppercase();
        match self.quotes.get(&quote) {
            Some(group) if group.all => true,
            Some(group) => group
                .bases
                .iter()
                .any(|item| item.eq_ignore_ascii_case(base)),
            None => false,
        }
    }

    pub fn enabled_quotes(&self) -> Vec<String> {
        self.quotes
            .iter()
            .filter(|(_, group)| group.all || !group.bases.is_empty())
            .map(|(quote, _)| quote.clone())
            .collect()
    }

    /// Elimina cotizaciones o bases que el exchange ya no ofrece y grupos vacíos.
    pub fn sanitized(self, rules: &ExchangeInfo) -> Self {
        let normalized = self.normalized();
        let available = available_bases_by_quote(rules);
        let mut quotes = BTreeMap::new();
        for (quote, group) in normalized.quotes {
            let Some(known) = available.get(&quote) else {
                continue;
            };
            if group.all {
                quotes.insert(
                    quote,
                    QuoteGroupSelection {
                        all: true,
                        bases: Vec::new(),
                    },
                );
                continue;
            }
            let bases: Vec<String> = group
                .bases
                .into_iter()
                .filter(|base| known.contains(base))
                .collect();
            if !bases.is_empty() {
                quotes.insert(quote, QuoteGroupSelection { all: false, bases });
            }
        }
        ExchangeMarketsConfig { quotes }
    }

    /// Valida una selección enviada desde el panel contra los mercados reales del exchange.
    pub fn validate_against(self, rules: &ExchangeInfo) -> Result<Self> {
        let normalized = self.normalized();
        if normalized.quotes.is_empty() {
            bail!("Selecciona al menos un mercado para operar.");
        }
        let available = available_bases_by_quote(rules);
        for (quote, group) in &normalized.quotes {
            let Some(known) = available.get(quote) else {
                bail!("El exchange no ofrece mercados con cotización {quote}.");
            };
            if !group.all && group.bases.is_empty() {
                bail!(
                    "Selecciona al menos una moneda para la cotización {quote}, o marca 'Todas'."
                );
            }
            if !group.all {
                if let Some(base) = group.bases.iter().find(|base| !known.contains(*base)) {
                    bail!("El mercado {base}-{quote} no está disponible en el exchange.");
                }
            }
        }
        Ok(normalized)
    }
}

fn available_bases_by_quote(rules: &ExchangeInfo) -> BTreeMap<String, HashSet<String>> {
    let mut available: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    for rule in rules.rules.values() {
        if rule.is_trading() {
            available
                .entry(rule.quote_asset.to_uppercase())
                .or_default()
                .insert(rule.base_asset.to_uppercase());
        }
    }
    available
}

/// Selección inicial a partir de `QUOTE_ASSET`/`QUOTE_ASSETS` y las exclusiones legacy.
pub fn default_markets_from_rules(
    rules: &ExchangeInfo,
    quote_assets: &[String],
    excluded_bases: &HashSet<String>,
    excluded_symbols: &HashSet<String>,
) -> ExchangeMarketsConfig {
    let mut quotes = BTreeMap::new();
    for quote in quote_assets {
        let mut bases: Vec<String> = rules
            .rules
            .values()
            .filter(|rule| {
                rule.is_trading()
                    && rule.quote_asset.eq_ignore_ascii_case(quote)
                    && !excluded_bases.contains(&rule.base_asset.to_uppercase())
                    && !excluded_symbols.contains(&rule.symbol.to_uppercase())
            })
            .map(|rule| rule.base_asset.to_uppercase())
            .collect();
        bases.sort();
        bases.dedup();
        if !bases.is_empty() {
            quotes.insert(
                quote.to_uppercase(),
                QuoteGroupSelection { all: false, bases },
            );
        }
    }
    ExchangeMarketsConfig { quotes }
}

/// Selección de fábrica: las cotizaciones y exclusiones por defecto de `Config`.
pub fn factory_default_markets(rules: &ExchangeInfo) -> ExchangeMarketsConfig {
    let defaults = Config::default();
    default_markets_from_rules(
        rules,
        &defaults.quote_assets,
        &defaults.excluded_bases,
        &defaults.excluded_symbols,
    )
}

pub fn exchange_markets_path(state_dir: &Path, mode: TradingMode, exchange: &str) -> PathBuf {
    state_dir
        .join(mode.as_str())
        .join("exchanges")
        .join(format!("{}.json", exchange.to_lowercase()))
}

pub async fn load_exchange_markets(path: &Path) -> Result<Option<ExchangeMarketsConfig>> {
    load_json_optional(path).await
}

pub async fn save_exchange_markets(path: &Path, selection: &ExchangeMarketsConfig) -> Result<()> {
    write_json_pretty_atomic(path, &selection.clone().normalized()).await
}

/// Campos que se pueden editar en caliente desde Configuración y su archivo persistente.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeConfig {
    pub scan_interval_secs: u64,
    pub sell_check_interval_secs: u64,
    pub heartbeat_interval_secs: u64,
    #[serde(default = "default_reconcile_interval_secs")]
    pub reconcile_interval_secs: u64,
    pub min_quote_volume: f64,
    pub max_candidates: usize,
    pub analysis_interval: String,
    pub analysis_candles: usize,
    pub min_score: f64,
    pub min_rsi: f64,
    pub max_rsi: f64,
    pub min_volume_ratio: f64,
    pub min_atr_pct: f64,
    pub max_atr_pct: f64,
    #[serde(default = "default_max_spread_pct")]
    pub max_spread_pct: f64,
    #[serde(default = "default_max_slippage_pct")]
    pub max_slippage_pct: f64,
    pub require_uptrend: bool,
    pub max_open_positions: usize,
    pub max_new_positions_per_scan: usize,
    pub risk_per_trade_pct: f64,
    pub max_position_pct: f64,
    pub min_order_quote: f64,
    pub buy_buffer_pct: f64,
    pub stop_atr_multiplier: f64,
    pub min_stop_pct: f64,
    pub max_stop_pct: f64,
    pub risk_reward_ratio: f64,
    pub trailing_stop_pct: f64,
    pub breakeven_at_r: f64,
    #[serde(default = "default_cooldown_after_stop_minutes")]
    pub cooldown_after_stop_minutes: u32,
    #[serde(default = "default_max_daily_loss_pct")]
    pub max_daily_loss_pct: f64,
    #[serde(default = "default_max_drawdown_pct")]
    pub max_drawdown_pct: f64,
    #[serde(default = "default_max_portfolio_exposure_pct")]
    pub max_portfolio_exposure_pct: f64,
    #[serde(default = "default_max_base_concentration_pct")]
    pub max_base_concentration_pct: f64,
    #[serde(default = "default_max_quote_concentration_pct")]
    pub max_quote_concentration_pct: f64,
    #[serde(default = "default_max_correlation")]
    pub max_correlation: f64,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

impl RuntimeConfig {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            scan_interval_secs: cfg.scan_interval_secs,
            sell_check_interval_secs: cfg.sell_check_interval_secs,
            heartbeat_interval_secs: cfg.heartbeat_interval_secs,
            reconcile_interval_secs: cfg.reconcile_interval_secs,
            min_quote_volume: cfg.min_quote_volume,
            max_candidates: cfg.max_candidates,
            analysis_interval: cfg.analysis_interval.clone(),
            analysis_candles: cfg.analysis_candles,
            min_score: cfg.min_score,
            min_rsi: cfg.min_rsi,
            max_rsi: cfg.max_rsi,
            min_volume_ratio: cfg.min_volume_ratio,
            min_atr_pct: cfg.min_atr_pct,
            max_atr_pct: cfg.max_atr_pct,
            max_spread_pct: cfg.max_spread_pct,
            max_slippage_pct: cfg.max_slippage_pct,
            require_uptrend: cfg.require_uptrend,
            max_open_positions: cfg.max_open_positions,
            max_new_positions_per_scan: cfg.max_new_positions_per_scan,
            risk_per_trade_pct: cfg.risk_per_trade_pct,
            max_position_pct: cfg.max_position_pct,
            min_order_quote: cfg.min_order_quote,
            buy_buffer_pct: cfg.buy_buffer_pct,
            stop_atr_multiplier: cfg.stop_atr_multiplier,
            min_stop_pct: cfg.min_stop_pct,
            max_stop_pct: cfg.max_stop_pct,
            risk_reward_ratio: cfg.risk_reward_ratio,
            trailing_stop_pct: cfg.trailing_stop_pct,
            breakeven_at_r: cfg.breakeven_at_r,
            cooldown_after_stop_minutes: cfg.cooldown_after_stop_minutes,
            max_daily_loss_pct: cfg.max_daily_loss_pct,
            max_drawdown_pct: cfg.max_drawdown_pct,
            max_portfolio_exposure_pct: cfg.max_portfolio_exposure_pct,
            max_base_concentration_pct: cfg.max_base_concentration_pct,
            max_quote_concentration_pct: cfg.max_quote_concentration_pct,
            max_correlation: cfg.max_correlation,
        }
    }

    pub fn normalized(mut self) -> Self {
        self.analysis_interval = self.analysis_interval.trim().to_string();
        if self.analysis_candles > MAX_ANALYSIS_CANDLES {
            self.analysis_candles = MAX_ANALYSIS_CANDLES;
        }
        self
    }

    pub fn apply_to(&self, cfg: &mut Config) {
        let normalized = self.clone().normalized();
        cfg.scan_interval_secs = normalized.scan_interval_secs;
        cfg.sell_check_interval_secs = normalized.sell_check_interval_secs;
        cfg.heartbeat_interval_secs = normalized.heartbeat_interval_secs;
        cfg.reconcile_interval_secs = normalized.reconcile_interval_secs;
        cfg.min_quote_volume = normalized.min_quote_volume;
        cfg.max_candidates = normalized.max_candidates;
        cfg.analysis_interval = normalized.analysis_interval;
        cfg.analysis_candles = normalized.analysis_candles;
        cfg.min_score = normalized.min_score;
        cfg.min_rsi = normalized.min_rsi;
        cfg.max_rsi = normalized.max_rsi;
        cfg.min_volume_ratio = normalized.min_volume_ratio;
        cfg.min_atr_pct = normalized.min_atr_pct;
        cfg.max_atr_pct = normalized.max_atr_pct;
        cfg.max_spread_pct = normalized.max_spread_pct;
        cfg.max_slippage_pct = normalized.max_slippage_pct;
        cfg.require_uptrend = normalized.require_uptrend;
        cfg.max_open_positions = normalized.max_open_positions;
        cfg.max_new_positions_per_scan = normalized.max_new_positions_per_scan;
        cfg.risk_per_trade_pct = normalized.risk_per_trade_pct;
        cfg.max_position_pct = normalized.max_position_pct;
        cfg.min_order_quote = normalized.min_order_quote;
        cfg.buy_buffer_pct = normalized.buy_buffer_pct;
        cfg.stop_atr_multiplier = normalized.stop_atr_multiplier;
        cfg.min_stop_pct = normalized.min_stop_pct;
        cfg.max_stop_pct = normalized.max_stop_pct;
        cfg.risk_reward_ratio = normalized.risk_reward_ratio;
        cfg.trailing_stop_pct = normalized.trailing_stop_pct;
        cfg.breakeven_at_r = normalized.breakeven_at_r;
        cfg.cooldown_after_stop_minutes = normalized.cooldown_after_stop_minutes;
        cfg.max_daily_loss_pct = normalized.max_daily_loss_pct;
        cfg.max_drawdown_pct = normalized.max_drawdown_pct;
        cfg.max_portfolio_exposure_pct = normalized.max_portfolio_exposure_pct;
        cfg.max_base_concentration_pct = normalized.max_base_concentration_pct;
        cfg.max_quote_concentration_pct = normalized.max_quote_concentration_pct;
        cfg.max_correlation = normalized.max_correlation;
    }

    pub fn preset(preset: ConfigPreset) -> Self {
        let mut rt = Self::default();
        match preset {
            ConfigPreset::Default => {}
            ConfigPreset::LowRisk => {
                rt.min_quote_volume = 25_000.0;
                rt.max_candidates = 8;
                rt.min_score = 75.0;
                rt.min_rsi = 50.0;
                rt.max_rsi = 65.0;
                rt.min_volume_ratio = 1.3;
                rt.min_atr_pct = 0.8;
                rt.max_atr_pct = 4.0;
                rt.max_spread_pct = 0.30;
                rt.max_slippage_pct = 0.25;
                rt.max_open_positions = 2;
                // 10 % de posición × 4 % de stop máximo = 0,40 % de riesgo real máximo.
                rt.risk_per_trade_pct = 0.4;
                rt.max_position_pct = 10.0;
                rt.buy_buffer_pct = 1.0;
                rt.max_stop_pct = 4.0;
                rt.trailing_stop_pct = 1.5;
                rt.breakeven_at_r = 0.5;
                rt.cooldown_after_stop_minutes = 120;
                rt.max_daily_loss_pct = 1.5;
                rt.max_drawdown_pct = 6.0;
                rt.max_portfolio_exposure_pct = 50.0;
                rt.max_base_concentration_pct = 25.0;
                rt.max_quote_concentration_pct = 50.0;
                rt.max_correlation = 0.75;
            }
            ConfigPreset::HighRisk => {
                rt.min_quote_volume = 5_000.0;
                rt.max_candidates = 25;
                rt.min_score = 55.0;
                rt.min_rsi = 40.0;
                rt.max_rsi = 75.0;
                rt.min_volume_ratio = 0.8;
                rt.min_atr_pct = 0.4;
                rt.max_atr_pct = 8.0;
                rt.max_spread_pct = 1.0;
                rt.max_slippage_pct = 0.8;
                // Se permite tendencia neutral, pero el filtro bloquea siempre la bajista.
                rt.require_uptrend = false;
                rt.max_open_positions = 5;
                rt.max_new_positions_per_scan = 2;
                rt.risk_per_trade_pct = 2.0;
                rt.max_position_pct = 40.0;
                rt.buy_buffer_pct = 1.0;
                rt.max_stop_pct = 8.0;
                rt.trailing_stop_pct = 2.5;
                rt.cooldown_after_stop_minutes = 30;
                rt.max_daily_loss_pct = 6.0;
                rt.max_drawdown_pct = 20.0;
                rt.max_portfolio_exposure_pct = 100.0;
                rt.max_base_concentration_pct = 60.0;
                rt.max_quote_concentration_pct = 100.0;
                rt.max_correlation = 0.95;
            }
        }
        rt.normalized()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigPreset {
    Default,
    LowRisk,
    HighRisk,
}

impl ConfigPreset {
    pub fn label(self) -> &'static str {
        match self {
            ConfigPreset::Default => "por defecto",
            ConfigPreset::LowRisk => "mínimo riesgo",
            ConfigPreset::HighRisk => "alto riesgo",
        }
    }
}

/// Petición de `POST /api/config`: un perfil completo o un conjunto completo de valores.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigUpdateRequest {
    pub preset: Option<ConfigPreset>,
    pub values: Option<RuntimeConfig>,
}

impl ConfigUpdateRequest {
    /// Valida la petición contra la configuración actual y devuelve el runtime normalizado,
    /// la configuración resultante y una descripción para el registro de eventos.
    pub fn resolve(&self, current: &Config) -> Result<(RuntimeConfig, Config, String)> {
        let (runtime, detail) = match (&self.preset, &self.values) {
            (Some(preset), None) => (
                RuntimeConfig::preset(*preset),
                format!("perfil {}", preset.label()),
            ),
            (None, Some(values)) => (values.clone().normalized(), "edición manual".to_string()),
            _ => bail!("Envía 'preset' o 'values', pero no ambos ni ninguno."),
        };
        let mut next = current.clone();
        runtime.apply_to(&mut next);
        next.validate()?;
        Ok((runtime, next, detail))
    }
}

async fn load_json_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match tokio::fs::read_to_string(path).await {
        Ok(raw) => Ok(Some(
            serde_json::from_str::<T>(&raw)
                .with_context(|| format!("JSON inválido en {}", path.display()))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("no se pudo leer {}", path.display())),
    }
}

async fn write_json_pretty_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    let body = format!("{}\n", serde_json::to_string_pretty(value)?);
    let tmp_path = path.with_extension("json.tmp");
    tokio::fs::write(&tmp_path, body)
        .await
        .with_context(|| format!("no se pudo escribir {}", tmp_path.display()))?;
    tokio::fs::rename(&tmp_path, path)
        .await
        .with_context(|| format!("no se pudo guardar {}", path.display()))?;
    Ok(())
}

pub async fn load_runtime_config(path: &Path) -> Result<Option<RuntimeConfig>> {
    load_json_optional(path).await
}

/// Contenido de `state/execution.json`: modo elegido para el próximo arranque y
/// comisión estimada del modo live.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SavedExecutionFile {
    #[serde(default)]
    pub trading_mode: Option<TradingMode>,
    #[serde(default)]
    pub live_fee_pct: Option<f64>,
    #[serde(default)]
    pub exchange: Option<String>,
}

pub fn execution_path(state_dir: &Path) -> PathBuf {
    state_dir.join("execution.json")
}

pub async fn load_saved_execution(path: &Path) -> Result<Option<SavedExecutionFile>> {
    load_json_optional(path).await
}

pub async fn save_saved_execution(
    path: &Path,
    trading_mode: TradingMode,
    live_fee_pct: f64,
    exchange: Option<&str>,
) -> Result<()> {
    let file = SavedExecutionFile {
        trading_mode: Some(trading_mode),
        live_fee_pct: Some(live_fee_pct),
        exchange: exchange.map(|value| value.trim().to_lowercase()),
    };
    write_json_pretty_atomic(path, &file).await
}

/// Ajustes del modo papel guardados desde el panel (saldo inicial y comisión).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PaperSettings {
    pub starting_quote: f64,
    pub fee_pct: f64,
    /// Saldo inicial por cotización (EUR, USDC...). Si falta una, se usa `starting_quote`.
    #[serde(default)]
    pub starting_quotes: BTreeMap<String, f64>,
}

impl Default for PaperSettings {
    fn default() -> Self {
        let cfg = Config::default();
        Self {
            starting_quote: cfg.paper_starting_quote,
            fee_pct: cfg.paper_fee_pct,
            starting_quotes: BTreeMap::new(),
        }
    }
}

impl PaperSettings {
    pub fn normalized(&self) -> Self {
        let mut starting_quotes = BTreeMap::new();
        for (quote, amount) in &self.starting_quotes {
            let quote = quote.trim().to_uppercase();
            if !quote.is_empty() {
                starting_quotes.insert(quote, *amount);
            }
        }
        Self {
            starting_quote: self.starting_quote,
            fee_pct: self.fee_pct,
            starting_quotes,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !self.starting_quote.is_finite() || self.starting_quote <= 0.0 {
            bail!("El dinero en cartera debe ser un número mayor que 0.");
        }
        if self.starting_quote > 1_000_000_000_000.0 {
            bail!("El dinero en cartera es demasiado grande.");
        }
        if !self.fee_pct.is_finite() || !(0.0..=5.0).contains(&self.fee_pct) {
            bail!("La comisión simulada debe estar entre 0 y 5 % por lado.");
        }
        for (quote, amount) in &self.starting_quotes {
            let quote = quote.trim();
            if quote.is_empty()
                || !quote
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                bail!("La cotización '{quote}' no es un código válido (usa EUR, USDC...).");
            }
            if !amount.is_finite() || *amount < 0.0 || *amount > 1_000_000_000_000.0 {
                bail!("El saldo de {quote} debe ser un número entre 0 y 1 billón.");
            }
        }
        if !self.starting_quotes.is_empty()
            && !self.starting_quotes.values().any(|amount| *amount > 0.0)
        {
            bail!("Al menos una cotización debe tener dinero en cartera.");
        }
        Ok(())
    }

    pub fn apply_to(&self, cfg: &mut Config) {
        let normalized = self.normalized();
        cfg.paper_starting_quote = normalized.starting_quote;
        cfg.paper_fee_pct = normalized.fee_pct;
        cfg.paper_starting_quotes = normalized.starting_quotes;
    }
}

pub fn paper_settings_path(state_dir: &Path) -> PathBuf {
    state_dir.join("paper").join("paper_settings.json")
}

pub async fn load_paper_settings(path: &Path) -> Result<Option<PaperSettings>> {
    load_json_optional(path).await
}

pub async fn save_paper_settings(path: &Path, settings: &PaperSettings) -> Result<()> {
    let normalized = settings.normalized();
    normalized.validate()?;
    write_json_pretty_atomic(path, &normalized).await
}

/// Credenciales privadas de Bitvavo para modo live. Nunca se exponen ni se registran.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LiveCredentials {
    pub api_key: String,
    pub api_secret: String,
    pub operator_id: i64,
}

impl fmt::Debug for LiveCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveCredentials")
            .field("api_key", &"<oculta>")
            .field("api_secret", &"<oculto>")
            .field("operator_id", &self.operator_id)
            .finish()
    }
}

impl LiveCredentials {
    pub fn validate(&self) -> Result<()> {
        if self.api_key.trim().is_empty() || self.api_secret.trim().is_empty() {
            bail!("La API key y el API secret de Bitvavo no pueden estar vacíos.");
        }
        if self.api_key.chars().any(char::is_whitespace)
            || self.api_secret.chars().any(char::is_whitespace)
        {
            bail!("La API key y el API secret no pueden contener espacios ni saltos de línea.");
        }
        if self.api_key.len() > 256 || self.api_secret.len() > 256 {
            bail!("La API key o el API secret son demasiado largos.");
        }
        if self.operator_id <= 0 {
            bail!("El operator ID debe ser un entero mayor que 0.");
        }
        Ok(())
    }

    pub fn masked_api_key(&self) -> Option<String> {
        let chars: Vec<char> = self.api_key.chars().collect();
        if chars.len() <= 4 {
            return Some("••••".to_string());
        }
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        Some(format!("••••{suffix}"))
    }
}

pub fn live_secrets_path(state_dir: &Path) -> PathBuf {
    state_dir.join("live").join("secrets.json")
}

/// Carga las credenciales live. Prioridad: archivo local guardado desde el panel y,
/// si no existe, variables de entorno `BITVAVO_API_KEY`, `BITVAVO_API_SECRET` y
/// `BITVAVO_OPERATOR_ID`.
pub async fn load_live_credentials(state_dir: &Path) -> Result<Option<LiveCredentials>> {
    let path = live_secrets_path(state_dir);
    if path.exists() {
        let raw = tokio::fs::read_to_string(&path)
            .await
            .with_context(|| format!("no se pudo leer {}", path.display()))?;
        let creds = serde_json::from_str::<LiveCredentials>(&raw)
            .with_context(|| format!("credenciales live inválidas en {}", path.display()))?;
        creds
            .validate()
            .with_context(|| format!("credenciales live inválidas en {}", path.display()))?;
        return Ok(Some(creds));
    }

    let api_key = env_opt("BITVAVO_API_KEY");
    let api_secret = env_opt("BITVAVO_API_SECRET");
    let operator_raw = env_opt("BITVAVO_OPERATOR_ID");
    if api_key.is_none() && api_secret.is_none() && operator_raw.is_none() {
        return Ok(None);
    }
    let (Some(api_key), Some(api_secret), Some(operator_raw)) = (api_key, api_secret, operator_raw)
    else {
        bail!(
            "Configuración live incompleta en el entorno: define BITVAVO_API_KEY, BITVAVO_API_SECRET y BITVAVO_OPERATOR_ID, o guárdala desde Configuración."
        );
    };
    let operator_id = operator_raw
        .parse::<i64>()
        .map_err(|_| anyhow!("BITVAVO_OPERATOR_ID debe ser un entero mayor que 0."))?;
    let creds = LiveCredentials {
        api_key,
        api_secret,
        operator_id,
    };
    creds.validate()?;
    Ok(Some(creds))
}

/// Guarda las credenciales live de forma atómica con permisos 0600 en sistemas Unix.
pub async fn save_live_credentials(state_dir: &Path, creds: &LiveCredentials) -> Result<()> {
    creds.validate()?;
    let path = live_secrets_path(state_dir);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    let body = format!("{}\n", serde_json::to_string_pretty(creds)?);
    let tmp_path = path.with_extension("json.tmp");
    write_private_file(&tmp_path, body.as_bytes())
        .with_context(|| format!("no se pudo escribir {}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, &path)
        .with_context(|| format!("no se pudo guardar {}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

pub async fn save_runtime_config(path: &Path, runtime: &RuntimeConfig) -> Result<()> {
    let normalized = runtime.clone().normalized();
    write_json_pretty_atomic(path, &normalized).await
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_env<T>(key: &str, default: T) -> Result<T>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    match env_opt(key) {
        None => Ok(default),
        Some(raw) => raw
            .parse::<T>()
            .map_err(|e| anyhow!("Valor inválido para {key}: '{raw}' ({e})")),
    }
}

fn parse_bool_env(key: &str, default: bool) -> Result<bool> {
    match env_opt(key) {
        None => Ok(default),
        Some(raw) => match raw.to_lowercase().as_str() {
            "1" | "true" | "yes" | "y" | "si" | "sí" | "on" => Ok(true),
            "0" | "false" | "no" | "n" | "off" => Ok(false),
            other => bail!("Valor inválido para {key}: '{other}' (usa true o false)."),
        },
    }
}

fn parse_csv_set(raw: &str) -> HashSet<String> {
    raw.split(',')
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_csv_vec(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_valid_interval(value: &str) -> bool {
    matches!(
        value,
        "1m" | "5m" | "15m" | "30m" | "1h" | "2h" | "4h" | "6h" | "8h" | "12h" | "1d"
    )
}

fn is_valid_base_url(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty() && !rest.starts_with('/') && !value.chars().any(char::is_whitespace)
}

/// Carga el archivo .env si existe. Las variables ya definidas en el entorno tienen prioridad.
pub fn load_dotenv() {
    match dotenvy::dotenv() {
        Ok(_) => {}
        Err(dotenvy::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("Aviso: no se pudo cargar .env: {error}"),
    }
}

/// Resumen seguro de la configuración (sin claves).
pub fn safe_summary(cfg: &Config) -> String {
    let base_url = if cfg.exchange == "bitvavo" {
        cfg.bitvavo_base_url.as_str()
    } else {
        catalog::base_url(&cfg.exchange).unwrap_or("")
    };
    format!(
        "exchange={} modo={} quote={} quotes={} url={} comisión_estimada={}% por lado scan={}s ventas={}s posiciones_max={} riesgo={}% score_min={} volumen_min={} dashboard=http://{}:{}",
        cfg.exchange,
        cfg.trading_mode,
        cfg.quote_asset,
        cfg.quote_assets.join(","),
        base_url,
        cfg.effective_fee_pct(),
        cfg.scan_interval_secs,
        cfg.sell_check_interval_secs,
        cfg.max_open_positions,
        cfg.risk_per_trade_pct,
        cfg.min_score,
        cfg.min_quote_volume,
        cfg.dashboard_host,
        cfg.dashboard_port
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_and_all_presets_are_valid() {
        Config::default().validate().expect("default válido");
        for preset in [
            ConfigPreset::Default,
            ConfigPreset::LowRisk,
            ConfigPreset::HighRisk,
        ] {
            let mut cfg = Config::default();
            RuntimeConfig::preset(preset).apply_to(&mut cfg);
            cfg.validate()
                .unwrap_or_else(|error| panic!("perfil {preset:?} inválido: {error}"));
        }
    }

    #[test]
    fn default_preset_restores_defaults() {
        assert_eq!(
            RuntimeConfig::preset(ConfigPreset::Default),
            RuntimeConfig::default()
        );
        let mut cfg = Config::default();
        RuntimeConfig::preset(ConfigPreset::HighRisk).apply_to(&mut cfg);
        RuntimeConfig::preset(ConfigPreset::Default).apply_to(&mut cfg);
        assert_eq!(RuntimeConfig::from_config(&cfg), RuntimeConfig::default());
    }

    #[test]
    fn presets_move_risk_in_the_expected_direction() {
        let low = RuntimeConfig::preset(ConfigPreset::LowRisk);
        let default = RuntimeConfig::default();
        let high = RuntimeConfig::preset(ConfigPreset::HighRisk);
        assert!(low.risk_per_trade_pct < default.risk_per_trade_pct);
        assert!(default.risk_per_trade_pct < high.risk_per_trade_pct);
        assert!(low.min_score > default.min_score);
        assert!(default.min_score > high.min_score);
        assert!(low.max_open_positions < default.max_open_positions);
        assert!(default.max_open_positions < high.max_open_positions);
        assert!(low.max_candidates < default.max_candidates);
        assert!(default.max_candidates < high.max_candidates);
        assert!(low.require_uptrend);
        assert!(!high.require_uptrend);
        assert!(low.max_spread_pct < default.max_spread_pct);
        assert!(default.max_spread_pct < high.max_spread_pct);
        assert!(low.max_slippage_pct < default.max_slippage_pct);
        assert!(default.max_slippage_pct < high.max_slippage_pct);
    }

    #[test]
    fn presets_align_nominal_risk_with_position_cap_and_max_stop() {
        for preset in [
            ConfigPreset::Default,
            ConfigPreset::LowRisk,
            ConfigPreset::HighRisk,
        ] {
            let mut cfg = Config::default();
            RuntimeConfig::preset(preset).apply_to(&mut cfg);
            let max_risk_pct = cfg.max_position_pct * cfg.max_stop_pct / 100.0;
            assert!(
                cfg.risk_per_trade_pct <= max_risk_pct + 1e-9,
                "{preset:?}: riesgo nominal {} > máximo por tope y stop {}",
                cfg.risk_per_trade_pct,
                max_risk_pct
            );
        }
        let low = RuntimeConfig::preset(ConfigPreset::LowRisk);
        assert!((low.risk_per_trade_pct - 0.4).abs() < 1e-12);
        assert!((low.max_position_pct * low.max_stop_pct / 100.0 - 0.4).abs() < 1e-12);
    }

    #[test]
    fn validate_rejects_scan_interval_below_safety_minimum() {
        let cfg = Config {
            scan_interval_secs: 10,
            ..Config::default()
        };
        let error = cfg.validate().unwrap_err().to_string();
        assert!(
            error.contains("SCAN_INTERVAL_SECS"),
            "error inesperado: {error}"
        );
        let valid = Config {
            scan_interval_secs: 60,
            ..Config::default()
        };
        valid.validate().expect("60 s debe ser válido");
        let request = ConfigUpdateRequest {
            preset: None,
            values: Some(RuntimeConfig {
                scan_interval_secs: 10,
                ..RuntimeConfig::default()
            }),
        };
        assert!(request.resolve(&Config::default()).is_err());
    }

    #[test]
    fn validate_rejects_nominal_risk_above_position_cap_times_max_stop() {
        let cfg = Config {
            risk_per_trade_pct: 1.0,
            max_position_pct: 10.0,
            max_stop_pct: 4.0,
            ..Config::default()
        };
        let error = cfg.validate().unwrap_err().to_string();
        assert!(
            error.contains("RISK_PER_TRADE_PCT"),
            "error inesperado: {error}"
        );

        let aligned = Config {
            risk_per_trade_pct: 0.4,
            ..cfg
        };
        aligned
            .validate()
            .expect("riesgo alineado con el tope debe ser válido");

        let bad_spread = Config {
            max_spread_pct: 0.0,
            ..aligned
        };
        let error = bad_spread.validate().unwrap_err().to_string();
        assert!(
            error.contains("MAX_SPREAD_PCT"),
            "error inesperado: {error}"
        );
    }

    #[test]
    fn runtime_config_defaults_new_limits_when_absent() {
        let mut value = serde_json::to_value(RuntimeConfig::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("max_spread_pct");
        object.remove("max_slippage_pct");
        let parsed: RuntimeConfig = serde_json::from_value(value).unwrap();
        assert!((parsed.max_spread_pct - 0.5).abs() < 1e-12);
        assert!((parsed.max_slippage_pct - 0.4).abs() < 1e-12);
    }

    #[test]
    fn update_request_accepts_preset_or_values_and_rejects_both() {
        let current = Config::default();
        let request: ConfigUpdateRequest =
            serde_json::from_str(r#"{"preset":"low_risk"}"#).unwrap();
        let (runtime, next, detail) = request.resolve(&current).unwrap();
        assert_eq!(runtime, RuntimeConfig::preset(ConfigPreset::LowRisk));
        assert_eq!(next.min_score, 75.0);
        assert_eq!(detail, "perfil mínimo riesgo");

        let values = RuntimeConfig {
            min_score: 70.0,
            ..RuntimeConfig::default()
        };
        let payload = serde_json::json!({ "values": values });
        let request: ConfigUpdateRequest = serde_json::from_value(payload).unwrap();
        let (runtime, next, detail) = request.resolve(&current).unwrap();
        assert_eq!(next.min_score, 70.0);
        assert_eq!(runtime.min_score, 70.0);
        assert_eq!(detail, "edición manual");

        let both: ConfigUpdateRequest = serde_json::from_str(
            r#"{"preset":"default","values":{"scan_interval_secs":300,"sell_check_interval_secs":10,"heartbeat_interval_secs":60,"min_quote_volume":10000.0,"max_candidates":20,"analysis_interval":"1h","analysis_candles":100,"min_score":65.0,"min_rsi":45.0,"max_rsi":70.0,"min_volume_ratio":1.0,"min_atr_pct":0.5,"max_atr_pct":6.0,"max_spread_pct":0.5,"max_slippage_pct":0.4,"require_uptrend":true,"max_open_positions":3,"max_new_positions_per_scan":1,"risk_per_trade_pct":1.0,"max_position_pct":25.0,"min_order_quote":10.0,"buy_buffer_pct":0.5,"stop_atr_multiplier":2.0,"min_stop_pct":1.5,"max_stop_pct":6.0,"risk_reward_ratio":2.0,"trailing_stop_pct":2.0,"breakeven_at_r":1.0}}"#,
        )
        .unwrap();
        assert!(both.resolve(&current).is_err());
    }

    #[test]
    fn update_request_rejects_invalid_values() {
        let current = Config::default();
        let values = RuntimeConfig {
            min_rsi: 80.0,
            max_rsi: 60.0,
            ..RuntimeConfig::default()
        };
        let request = ConfigUpdateRequest {
            preset: None,
            values: Some(values),
        };
        let error = request.resolve(&current).unwrap_err().to_string();
        assert!(error.contains("MIN_RSI"), "error inesperado: {error}");
    }

    #[test]
    fn runtime_config_round_trips_through_json() {
        let mut runtime = RuntimeConfig::preset(ConfigPreset::HighRisk);
        runtime.min_score = 61.5;
        let raw = serde_json::to_string(&runtime).unwrap();
        let parsed: RuntimeConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, runtime);
    }

    #[test]
    fn trading_mode_parses_paper_and_live_and_rejects_unknown() {
        assert_eq!("paper".parse::<TradingMode>().unwrap(), TradingMode::Paper);
        assert_eq!(" LIVE ".parse::<TradingMode>().unwrap(), TradingMode::Live);
        assert!("otro".parse::<TradingMode>().is_err());
        let mut cfg = Config {
            trading_mode: TradingMode::Live,
            live_fee_pct: 0.25,
            ..Config::default()
        };
        cfg.validate().expect("live con comisión estimada válida");
        assert_eq!(cfg.effective_fee_pct(), 0.25);
        cfg.live_fee_pct = 6.0;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn live_credentials_are_redacted_and_masked() {
        let creds = LiveCredentials {
            api_key: "clave-secreta-1234".to_string(),
            api_secret: "secreto-super-privado".to_string(),
            operator_id: 1001,
        };
        creds.validate().unwrap();
        assert_eq!(creds.masked_api_key().as_deref(), Some("••••1234"));
        let unicode = LiveCredentials {
            api_key: "clave-ñ-1234".to_string(),
            ..creds.clone()
        };
        assert_eq!(unicode.masked_api_key().as_deref(), Some("••••1234"));
        let debug = format!("{creds:?}");
        assert!(!debug.contains("secreto-super-privado"));
        assert!(!debug.contains("clave-secreta-1234"));
        let bad = LiveCredentials {
            operator_id: 0,
            ..creds
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn factory_default_markets_marks_only_default_usdc_bases() {
        use crate::exchange::SymbolRules;
        let mut rules = ExchangeInfo::default();
        for (symbol, base, quote) in [
            ("ADA-USDC", "ADA", "USDC"),
            ("BTC-USDC", "BTC", "USDC"),
            ("USDT-USDC", "USDT", "USDC"),
            ("ADA-EUR", "ADA", "EUR"),
        ] {
            rules.rules.insert(
                symbol.to_string(),
                SymbolRules {
                    symbol: symbol.to_string(),
                    base_asset: base.to_string(),
                    quote_asset: quote.to_string(),
                    status: "TRADING".to_string(),
                    tick_size: "0.01".to_string(),
                    step_size: "0.01".to_string(),
                    min_qty: 1.0,
                    max_qty: 1000.0,
                    min_notional: 5.0,
                    max_notional: None,
                },
            );
        }
        let defaults = factory_default_markets(&rules);
        assert_eq!(defaults.enabled_quotes(), vec!["USDC".to_string()]);
        assert!(defaults.is_selected("USDC", "ADA"));
        assert!(defaults.is_selected("USDC", "BTC"));
        assert!(!defaults.is_selected("USDC", "USDT"));
        assert!(!defaults.is_selected("EUR", "ADA"));
    }

    #[test]
    fn market_selection_supports_all_none_and_some_bases_per_quote() {
        use crate::exchange::SymbolRules;
        let mut rules = ExchangeInfo::default();
        for (symbol, base, quote) in [
            ("ADA-EUR", "ADA", "EUR"),
            ("BTC-EUR", "BTC", "EUR"),
            ("ADA-USDC", "ADA", "USDC"),
        ] {
            rules.rules.insert(
                symbol.to_string(),
                SymbolRules {
                    symbol: symbol.to_string(),
                    base_asset: base.to_string(),
                    quote_asset: quote.to_string(),
                    status: "TRADING".to_string(),
                    tick_size: "0.01".to_string(),
                    step_size: "0.01".to_string(),
                    min_qty: 1.0,
                    max_qty: 1000.0,
                    min_notional: 5.0,
                    max_notional: None,
                },
            );
        }
        let mut selection = ExchangeMarketsConfig::default();
        selection.quotes.insert(
            "EUR".to_string(),
            QuoteGroupSelection {
                all: true,
                bases: Vec::new(),
            },
        );
        selection.quotes.insert(
            "USDC".to_string(),
            QuoteGroupSelection {
                all: false,
                bases: vec![" ada ".to_string()],
            },
        );
        let selection = selection.validate_against(&rules).unwrap();
        assert!(selection.is_selected("EUR", "ADA"));
        assert!(selection.is_selected("EUR", "BTC"));
        assert!(selection.is_selected("USDC", "ADA"));
        assert!(!selection.is_selected("USDC", "BTC"));
        assert_eq!(selection.enabled_quotes(), vec!["EUR", "USDC"]);

        let mut cfg = Config::default();
        cfg.apply_market_selection(selection, &rules).unwrap();
        assert_eq!(
            cfg.quote_assets,
            vec!["EUR".to_string(), "USDC".to_string()]
        );
        assert_eq!(cfg.quote_asset, "USDC");
        assert!(cfg.is_market_enabled(rules.get("ADA-EUR").unwrap()));
        assert!(cfg.is_market_enabled(rules.get("ADA-USDC").unwrap()));

        let empty = ExchangeMarketsConfig::default();
        assert!(empty.validate_against(&rules).is_err());
        let unknown = ExchangeMarketsConfig {
            quotes: BTreeMap::from([(
                "BTC".to_string(),
                QuoteGroupSelection {
                    all: true,
                    bases: Vec::new(),
                },
            )]),
        };
        assert!(unknown.validate_against(&rules).is_err());
    }

    #[test]
    fn validates_bitvavo_base_url() {
        assert!(is_valid_base_url("https://api.bitvavo.com/v2"));
        assert!(is_valid_base_url("http://127.0.0.1:8080"));
        assert!(!is_valid_base_url("httpx://api.bitvavo.com/v2"));
        assert!(!is_valid_base_url("https://"));
        assert!(!is_valid_base_url("https:///v2"));
        assert!(!is_valid_base_url(
            "https://api.bitvavo.com/v2 con espacios"
        ));
    }
}
