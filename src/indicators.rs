//! Indicadores técnicos puros (sin dependencias del exchange) y funciones auxiliares.

/// Media móvil exponencial. Devuelve la serie desde el primer valor válido (SMA inicial).
pub fn ema(values: &[f64], period: usize) -> Vec<f64> {
    if period == 0 || values.len() < period {
        return Vec::new();
    }
    let k = 2.0 / (period as f64 + 1.0);
    let seed = values[..period].iter().sum::<f64>() / period as f64;
    let mut out = Vec::with_capacity(values.len() - period + 1);
    out.push(seed);
    for &value in &values[period..] {
        let prev = *out.last().unwrap_or(&seed);
        out.push(value * k + prev * (1.0 - k));
    }
    out
}

/// RSI de Wilder para el último cierre disponible.
pub fn rsi(closes: &[f64], period: usize) -> Option<f64> {
    if period == 0 || closes.len() <= period {
        return None;
    }
    let mut gains = 0.0;
    let mut losses = 0.0;
    for i in 1..=period {
        let change = closes[i] - closes[i - 1];
        if change >= 0.0 {
            gains += change;
        } else {
            losses -= change;
        }
    }
    let mut avg_gain = gains / period as f64;
    let mut avg_loss = losses / period as f64;

    for i in (period + 1)..closes.len() {
        let change = closes[i] - closes[i - 1];
        let (gain, loss) = if change >= 0.0 {
            (change, 0.0)
        } else {
            (0.0, -change)
        };
        avg_gain = (avg_gain * (period as f64 - 1.0) + gain) / period as f64;
        avg_loss = (avg_loss * (period as f64 - 1.0) + loss) / period as f64;
    }

    if avg_gain == 0.0 && avg_loss == 0.0 {
        return Some(50.0);
    }
    if avg_loss == 0.0 {
        return Some(100.0);
    }
    let rs = avg_gain / avg_loss;
    Some(100.0 - 100.0 / (1.0 + rs))
}

/// Average True Range de Wilder para las velas dadas.
pub fn atr(candles: &[CandleOhlc], period: usize) -> Option<f64> {
    if period == 0 || candles.len() <= period {
        return None;
    }
    let trs: Vec<f64> = candles
        .windows(2)
        .map(|w| true_range(&w[0], &w[1]))
        .collect();
    if trs.len() < period {
        return None;
    }
    let mut value = trs[..period].iter().sum::<f64>() / period as f64;
    for &tr in &trs[period..] {
        value = (value * (period as f64 - 1.0) + tr) / period as f64;
    }
    Some(value)
}

#[derive(Debug, Clone, Copy)]
pub struct CandleOhlc {
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

fn true_range(prev: &CandleOhlc, current: &CandleOhlc) -> f64 {
    let high_low = current.high - current.low;
    let high_prev_close = (current.high - prev.close).abs();
    let low_prev_close = (current.low - prev.close).abs();
    high_low.max(high_prev_close).max(low_prev_close)
}

/// Media simple de una ventana.
pub fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(values.iter().sum::<f64>() / values.len() as f64)
}

/// Puntuación técnica 0..=100 y texto de motivos. Función pura para poder probarla.
pub struct ScoreInput {
    pub price: f64,
    pub ema_fast: f64,
    pub ema_fast_prev: f64,
    pub ema_slow: f64,
    pub ema_trend: f64,
    pub rsi: f64,
    pub atr_pct: f64,
    pub volume_ratio: f64,
    pub momentum_pct: f64,
}

pub struct ScoreResult {
    pub score: f64,
    pub bullish_trend: bool,
    pub reasons: Vec<String>,
}

pub fn score_technical(input: &ScoreInput) -> ScoreResult {
    let mut score: f64 = 0.0;
    let mut reasons: Vec<String> = Vec::new();

    // Tendencia (máximo 35)
    let bullish_stack = input.ema_fast > input.ema_slow && input.ema_slow > input.ema_trend;
    if input.ema_fast > input.ema_slow {
        score += 15.0;
    }
    if input.price > input.ema_fast {
        score += 5.0;
    }
    if input.ema_fast > input.ema_trend {
        score += 10.0;
    }
    if input.ema_fast > input.ema_fast_prev {
        score += 5.0;
    }
    if bullish_stack {
        reasons.push("tendencia alcista (EMA rápida > EMA lenta > EMA de tendencia)".to_string());
    } else if input.ema_fast > input.ema_slow {
        reasons.push("sesgo alcista parcial (EMA rápida > EMA lenta)".to_string());
    } else {
        reasons.push("sin tendencia alcista clara en las EMAs".to_string());
    }

    // Momentum de las últimas 10 velas (máximo 25)
    if input.momentum_pct > 0.0 {
        score += 5.0;
    }
    if input.momentum_pct >= 1.0 {
        score += 10.0;
    }
    if input.momentum_pct >= 3.0 {
        score += 10.0;
    }
    if input.momentum_pct > 0.0 {
        reasons.push(format!("momentum 10 velas {:+.2}%", input.momentum_pct));
    }

    // RSI (máximo 20)
    if (50.0..=68.0).contains(&input.rsi) {
        score += 20.0;
        reasons.push(format!("RSI {:.1} en zona saludable", input.rsi));
    } else if (45.0..=72.0).contains(&input.rsi) {
        score += 12.0;
        reasons.push(format!("RSI {:.1} aceptable", input.rsi));
    } else if (40.0..=78.0).contains(&input.rsi) {
        score += 5.0;
        reasons.push(format!("RSI {:.1} fuera de la zona ideal", input.rsi));
    } else {
        reasons.push(format!("RSI {:.1} extremo", input.rsi));
    }

    // Volumen (máximo 10)
    if input.volume_ratio >= 1.5 {
        score += 10.0;
        reasons.push(format!("volumen x{:.2} sobre la media", input.volume_ratio));
    } else if input.volume_ratio >= 1.2 {
        score += 7.0;
        reasons.push(format!("volumen x{:.2} sobre la media", input.volume_ratio));
    } else if input.volume_ratio >= 1.0 {
        score += 4.0;
    }

    // Volatilidad (máximo 10): ni muerta ni explosiva
    if (0.8..=4.0).contains(&input.atr_pct) {
        score += 10.0;
        reasons.push(format!("volatilidad ATR {:.2}% adecuada", input.atr_pct));
    } else if (0.4..=6.0).contains(&input.atr_pct) {
        score += 5.0;
        reasons.push(format!("volatilidad ATR {:.2}% aceptable", input.atr_pct));
    } else {
        reasons.push(format!(
            "volatilidad ATR {:.2}% fuera de rango",
            input.atr_pct
        ));
    }

    ScoreResult {
        score: score.clamp(0.0, 100.0),
        bullish_trend: bullish_stack,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() < eps
    }

    #[test]
    fn ema_of_constant_series_is_constant() {
        let values = vec![42.0; 30];
        let series = ema(&values, 9);
        assert_eq!(series.len(), 30 - 9 + 1);
        assert!(series.iter().all(|v| approx(*v, 42.0, 1e-9)));
    }

    #[test]
    fn rsi_extremes_and_neutral() {
        let up: Vec<f64> = (0..30).map(|i| 100.0 + i as f64).collect();
        assert!(approx(rsi(&up, 14).unwrap(), 100.0, 1e-9));
        let down: Vec<f64> = (0..30).map(|i| 100.0 - i as f64).collect();
        assert!(approx(rsi(&down, 14).unwrap(), 0.0, 1e-9));
        let flat = vec![100.0; 30];
        assert!(approx(rsi(&flat, 14).unwrap(), 50.0, 1e-9));
    }

    #[test]
    fn rsi_known_value() {
        // Serie clásica de Wilder: RSI(14) ~= 70.53 en el punto 15.
        let closes = [
            44.34, 44.09, 44.15, 43.61, 44.33, 44.83, 45.10, 45.42, 45.84, 46.08, 45.89, 46.03,
            45.61, 46.28, 46.28,
        ];
        let value = rsi(&closes, 14).unwrap();
        assert!(approx(value, 70.53, 0.1), "rsi={value}");
    }

    #[test]
    fn atr_constant_range() {
        let candles: Vec<CandleOhlc> = (0..30)
            .map(|i| CandleOhlc {
                high: 102.0 + i as f64 * 0.1,
                low: 100.0 + i as f64 * 0.1,
                close: 101.0 + i as f64 * 0.1,
            })
            .collect();
        let value = atr(&candles, 14).unwrap();
        assert!(approx(value, 2.0, 1e-9), "atr={value}");
    }
}
