use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Una llamada HTTP real al exchange.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiCallRecord {
    pub ts: DateTime<Utc>,
    pub endpoint: String,
    pub resource: Option<String>,
    pub latency_ms: f64,
    pub http_status: Option<u16>,
    pub ok: bool,
    pub bytes: usize,
    pub error: Option<String>,
    pub rate_limit_remaining: Option<i64>,
    pub rate_limit_limit: Option<i64>,
    pub rate_limit_reset_at: Option<i64>,
}

/// Estadísticas agregadas de un endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointMetrics {
    pub endpoint: String,
    pub calls: u64,
    pub ok: u64,
    pub errors: u64,
    pub error_rate_pct: f64,
    pub avg_ms: f64,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub last_ms: f64,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
    pub total_bytes: u64,
    pub avg_bytes: f64,
    pub last_called_at: DateTime<Utc>,
    pub rate_limit_remaining: Option<i64>,
    pub rate_limit_limit: Option<i64>,
    pub rate_limit_reset_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiMetricsSnapshot {
    pub since: DateTime<Utc>,
    pub total_calls: u64,
    pub total_errors: u64,
    pub error_rate_pct: f64,
    pub endpoints: Vec<EndpointMetrics>,
    /// Llamadas más recientes primero.
    pub recent: Vec<ApiCallRecord>,
}

#[derive(Debug, Default, Clone)]
struct Accumulator {
    calls: u64,
    errors: u64,
    total_latency_ms: f64,
    min_ms: f64,
    max_ms: f64,
    last_ms: f64,
    last_status: Option<u16>,
    last_error: Option<String>,
    last_called_at: Option<DateTime<Utc>>,
    total_bytes: u64,
    latencies: Vec<f64>,
    rate_limit_remaining: Option<i64>,
    rate_limit_limit: Option<i64>,
    rate_limit_reset_at: Option<i64>,
}

#[derive(Debug)]
struct Inner {
    since: DateTime<Utc>,
    total_calls: u64,
    total_errors: u64,
    endpoints: HashMap<String, Accumulator>,
    endpoint_order: Vec<String>,
    recent: VecDeque<ApiCallRecord>,
}

const MAX_RECENT: usize = 200;
const MAX_LATENCY_SAMPLES: usize = 5000;

/// Registro compartido de latencias, errores y límites de la API.
#[derive(Debug, Clone)]
pub struct ApiMetrics {
    inner: Arc<Mutex<Inner>>,
}

impl Default for ApiMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl ApiMetrics {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                since: Utc::now(),
                total_calls: 0,
                total_errors: 0,
                endpoints: HashMap::new(),
                endpoint_order: Vec::new(),
                recent: VecDeque::with_capacity(MAX_RECENT),
            })),
        }
    }

    pub fn record(&self, record: ApiCallRecord) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.total_calls += 1;
        if !record.ok {
            inner.total_errors += 1;
        }

        if !inner.endpoints.contains_key(&record.endpoint) {
            inner.endpoint_order.push(record.endpoint.clone());
        }
        let endpoint = inner.endpoints.entry(record.endpoint.clone()).or_default();
        endpoint.calls += 1;
        if !record.ok {
            endpoint.errors += 1;
            endpoint.last_error = record.error.clone();
        }
        endpoint.total_latency_ms += record.latency_ms;
        endpoint.min_ms = if endpoint.calls == 1 {
            record.latency_ms
        } else {
            endpoint.min_ms.min(record.latency_ms)
        };
        endpoint.max_ms = if endpoint.calls == 1 {
            record.latency_ms
        } else {
            endpoint.max_ms.max(record.latency_ms)
        };
        endpoint.last_ms = record.latency_ms;
        endpoint.last_status = record.http_status;
        endpoint.last_called_at = Some(record.ts);
        endpoint.total_bytes += record.bytes as u64;
        endpoint.latencies.push(record.latency_ms);
        if endpoint.latencies.len() > MAX_LATENCY_SAMPLES {
            endpoint.latencies.drain(0..1000);
        }
        if record.rate_limit_remaining.is_some() {
            endpoint.rate_limit_remaining = record.rate_limit_remaining;
        }
        if record.rate_limit_limit.is_some() {
            endpoint.rate_limit_limit = record.rate_limit_limit;
        }
        if record.rate_limit_reset_at.is_some() {
            endpoint.rate_limit_reset_at = record.rate_limit_reset_at;
        }

        if inner.recent.len() >= MAX_RECENT {
            inner.recent.pop_front();
        }
        inner.recent.push_back(record);
    }

    pub fn snapshot(&self) -> ApiMetricsSnapshot {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut endpoints: Vec<EndpointMetrics> = inner
            .endpoint_order
            .iter()
            .filter_map(|name| inner.endpoints.get(name).map(|acc| (name, acc)))
            .map(|(name, acc)| {
                let mut latencies = acc.latencies.clone();
                latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let calls = acc.calls.max(1);
                EndpointMetrics {
                    endpoint: name.clone(),
                    calls: acc.calls,
                    ok: acc.calls.saturating_sub(acc.errors),
                    errors: acc.errors,
                    error_rate_pct: round2(acc.errors as f64 / calls as f64 * 100.0),
                    avg_ms: round2(acc.total_latency_ms / calls as f64),
                    min_ms: round2(acc.min_ms),
                    p50_ms: round2(percentile(&latencies, 0.50)),
                    p95_ms: round2(percentile(&latencies, 0.95)),
                    p99_ms: round2(percentile(&latencies, 0.99)),
                    max_ms: round2(acc.max_ms),
                    last_ms: round2(acc.last_ms),
                    last_status: acc.last_status,
                    last_error: acc.last_error.clone(),
                    total_bytes: acc.total_bytes,
                    avg_bytes: round2(acc.total_bytes as f64 / calls as f64),
                    last_called_at: acc.last_called_at.unwrap_or(inner.since),
                    rate_limit_remaining: acc.rate_limit_remaining,
                    rate_limit_limit: acc.rate_limit_limit,
                    rate_limit_reset_at: acc.rate_limit_reset_at,
                }
            })
            .collect();
        endpoints.sort_by(|a, b| {
            b.calls
                .cmp(&a.calls)
                .then_with(|| a.endpoint.cmp(&b.endpoint))
        });
        let recent: Vec<ApiCallRecord> = inner.recent.iter().rev().cloned().collect();
        ApiMetricsSnapshot {
            since: inner.since,
            total_calls: inner.total_calls,
            total_errors: inner.total_errors,
            error_rate_pct: if inner.total_calls > 0 {
                round2(inner.total_errors as f64 / inner.total_calls as f64 * 100.0)
            } else {
                0.0
            },
            endpoints,
            recent,
        }
    }

    /// Guarda una foto de las métricas (agregados y llamadas recientes) en JSON.
    pub async fn persist(&self, path: &Path) -> Result<()> {
        let snapshot = self.snapshot();
        #[derive(Serialize)]
        struct File<'a> {
            saved_at: DateTime<Utc>,
            #[serde(flatten)]
            snapshot: &'a ApiMetricsSnapshot,
        }
        let file = File {
            saved_at: Utc::now(),
            snapshot: &snapshot,
        };
        let data = serde_json::to_string_pretty(&file)?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("no se pudo crear {}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        tokio::fs::write(&tmp, data)
            .await
            .with_context(|| format!("no se pudo escribir {}", tmp.display()))?;
        tokio::fs::rename(&tmp, path)
            .await
            .with_context(|| format!("no se pudo guardar {}", path.display()))?;
        Ok(())
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let position = (sorted.len() - 1) as f64 * p.clamp(0.0, 1.0);
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    if lower == upper {
        sorted[lower]
    } else {
        let weight = position - lower as f64;
        sorted[lower] * (1.0 - weight) + sorted[upper] * weight
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// Convierte una duración en milisegundos con precisión de microsegundos.
pub fn duration_ms(duration: Duration) -> f64 {
    round2(duration.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(endpoint: &str, latency: f64, ok: bool) -> ApiCallRecord {
        ApiCallRecord {
            ts: Utc::now(),
            endpoint: endpoint.to_string(),
            resource: Some("BTC-USDC".to_string()),
            latency_ms: latency,
            http_status: Some(if ok { 200 } else { 500 }),
            ok,
            bytes: 100,
            error: (!ok).then(|| "fallo".to_string()),
            rate_limit_remaining: Some(900),
            rate_limit_limit: Some(1000),
            rate_limit_reset_at: None,
        }
    }

    #[test]
    fn percentiles_and_error_stats() {
        let metrics = ApiMetrics::new();
        for value in [10.0, 20.0, 30.0, 40.0, 50.0] {
            metrics.record(record("GET /ticker/price", value, true));
        }
        metrics.record(record("GET /ticker/price", 500.0, false));
        let snap = metrics.snapshot();
        assert_eq!(snap.total_calls, 6);
        assert_eq!(snap.total_errors, 1);
        let endpoint = &snap.endpoints[0];
        assert_eq!(endpoint.calls, 6);
        assert_eq!(endpoint.errors, 1);
        assert!(
            (endpoint.p50_ms - 35.0).abs() < 0.01,
            "p50={}",
            endpoint.p50_ms
        );
        assert!(endpoint.p95_ms > 300.0, "p95={}", endpoint.p95_ms);
        assert!((endpoint.max_ms - 500.0).abs() < 0.01);
        assert_eq!(endpoint.last_status, Some(500));
        assert_eq!(endpoint.last_error.as_deref(), Some("fallo"));
        assert_eq!(snap.recent[0].latency_ms, 500.0);
    }
}
