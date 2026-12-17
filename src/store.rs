use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::sync::Mutex;

use crate::domain::Position;

/// Resultado de quitar una posición del almacén.
#[derive(Debug)]
pub enum RemoveResult {
    /// Se quitó y se guardó correctamente.
    Removed,
    /// No existía.
    NotFound,
    /// Se quitó de memoria y la venta ya ocurrió, pero falló el guardado en disco.
    PersistFailed { error: String },
}

#[derive(Debug, Clone)]
pub struct LevelUpdate {
    pub old_stop_loss: f64,
    pub new_stop_loss: f64,
    pub highest_price: f64,
}

/// Almacén persistente de posiciones abiertas en JSON (con escritura atómica).
pub struct PositionStore {
    path: PathBuf,
    positions: Mutex<Vec<Position>>,
}

impl PositionStore {
    pub async fn load(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("no se pudo crear {}", parent.display()))?;
        }
        let positions = if path.exists() {
            let data = tokio::fs::read_to_string(&path)
                .await
                .with_context(|| format!("no se pudo leer {}", path.display()))?;
            if data.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str::<Vec<Position>>(&data).with_context(|| {
                    format!("archivo de posiciones inválido: {}", path.display())
                })?
            }
        } else {
            Vec::new()
        };

        validate_loaded_positions(&positions, &path)?;

        let store = Self {
            path,
            positions: Mutex::new(positions),
        };
        if !store.path.exists() {
            let snapshot = store.positions.lock().await.clone();
            persist_positions(&store.path, &snapshot).await?;
        }
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn snapshot(&self) -> Vec<Position> {
        self.positions.lock().await.clone()
    }

    pub async fn len(&self) -> usize {
        self.positions.lock().await.len()
    }

    pub async fn contains_symbol(&self, symbol: &str) -> bool {
        self.positions
            .lock()
            .await
            .iter()
            .any(|position| position.symbol == symbol)
    }

    /// Añade una posición nueva. Si el símbolo ya existe, devuelve error.
    pub async fn insert(&self, position: Position) -> Result<()> {
        let mut guard = self.positions.lock().await;
        if guard.iter().any(|p| p.symbol == position.symbol) {
            bail!("ya existe una posición abierta para {}", position.symbol);
        }
        let mut next = guard.clone();
        next.push(position);
        persist_positions_with_retry(&self.path, &next).await?;
        *guard = next;
        Ok(())
    }

    /// Actualiza el máximo favorable y, opcionalmente, el stop. Solo aplica cambios si se guardan.
    pub async fn update_levels(
        &self,
        symbol: &str,
        highest_price: f64,
        new_stop_loss: Option<f64>,
    ) -> Result<Option<LevelUpdate>> {
        let mut guard = self.positions.lock().await;
        let Some(index) = guard.iter().position(|p| p.symbol == symbol) else {
            return Ok(None);
        };
        let old_stop_loss = guard[index].stop_loss;
        let new_stop_loss = new_stop_loss.unwrap_or(old_stop_loss);
        let old_highest = guard[index].highest_price;
        if highest_price <= old_highest && new_stop_loss <= old_stop_loss {
            return Ok(None);
        }

        let mut next = guard.clone();
        next[index].highest_price = next[index].highest_price.max(highest_price);
        next[index].stop_loss = next[index].stop_loss.max(new_stop_loss);
        let actual = next[index].clone();
        persist_positions_with_retry(&self.path, &next).await?;
        *guard = next;
        Ok(Some(LevelUpdate {
            old_stop_loss,
            new_stop_loss: actual.stop_loss,
            highest_price: actual.highest_price,
        }))
    }

    /// Vacía todas las posiciones abiertas y guarda el archivo vacío.
    pub async fn clear(&self) -> Result<()> {
        let mut guard = self.positions.lock().await;
        persist_positions_with_retry(&self.path, &[]).await?;
        guard.clear();
        Ok(())
    }

    /// Quita una posición. Si el guardado falla, la posición ya no está en memoria para evitar
    /// una segunda venta en el mismo proceso.
    pub async fn remove(&self, symbol: &str) -> RemoveResult {
        let mut guard = self.positions.lock().await;
        let Some(index) = guard.iter().position(|p| p.symbol == symbol) else {
            return RemoveResult::NotFound;
        };
        guard.remove(index);
        match persist_positions_with_retry(&self.path, &guard).await {
            Ok(()) => RemoveResult::Removed,
            Err(error) => RemoveResult::PersistFailed {
                error: format!("{error:#}"),
            },
        }
    }

    /// Reduce una posición tras una venta parcial. La memoria se actualiza aunque falle el
    /// guardado para no volver a vender en el mismo proceso la parte ya vendida.
    pub async fn resize_position(
        &self,
        symbol: &str,
        quantity: f64,
        quote_invested: f64,
        entry_fee_quote: f64,
    ) -> Result<(), String> {
        let mut guard = self.positions.lock().await;
        let Some(index) = guard.iter().position(|p| p.symbol == symbol) else {
            return Err(format!("no existe una posición abierta para {symbol}"));
        };
        guard[index].quantity = quantity;
        guard[index].quote_invested = quote_invested;
        guard[index].entry_fee_quote = entry_fee_quote;
        let snapshot = guard.clone();
        persist_positions_with_retry(&self.path, &snapshot)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    /// Guarda el id y precio de la orden de protección nativa de una posición.
    pub async fn set_protection(
        &self,
        symbol: &str,
        order_id: &str,
        price: f64,
    ) -> Result<(), String> {
        let mut guard = self.positions.lock().await;
        let Some(index) = guard.iter().position(|p| p.symbol == symbol) else {
            return Err(format!("no existe una posición abierta para {symbol}"));
        };
        guard[index].protection_order_id = Some(order_id.to_string());
        guard[index].protection_price = Some(price);
        let snapshot = guard.clone();
        persist_positions_with_retry(&self.path, &snapshot)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    /// Borra la orden de protección nativa registrada en una posición.
    pub async fn clear_protection(&self, symbol: &str) -> Result<(), String> {
        let mut guard = self.positions.lock().await;
        let Some(index) = guard.iter().position(|p| p.symbol == symbol) else {
            return Ok(());
        };
        guard[index].protection_order_id = None;
        guard[index].protection_price = None;
        let snapshot = guard.clone();
        persist_positions_with_retry(&self.path, &snapshot)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    /// Reintenta guardar el estado actual en memoria (por ejemplo tras un cierre de posición).
    pub async fn retry_persist(&self) -> Result<(), String> {
        let snapshot = self.snapshot().await;
        persist_positions_with_retry(&self.path, &snapshot)
            .await
            .map_err(|error| format!("{error:#}"))
    }
}

fn validate_loaded_positions(positions: &[Position], path: &Path) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for position in positions {
        if !seen.insert(position.symbol.clone()) {
            bail!(
                "hay más de una posición para {} en {}; corrige el archivo antes de arrancar",
                position.symbol,
                path.display()
            );
        }
        if !position_is_valid(position) {
            bail!(
                "posición inválida para {} en {}; corrige el archivo antes de arrancar",
                position.symbol,
                path.display()
            );
        }
    }
    Ok(())
}

fn position_is_valid(position: &Position) -> bool {
    let positive = [
        position.quantity,
        position.entry_price,
        position.initial_stop_loss,
        position.stop_loss,
        position.take_profit,
        position.highest_price,
    ];
    let finite = [
        position.stop_loss_pct,
        position.take_profit_pct,
        position.trailing_stop_pct,
        position.breakeven_at_r,
        position.quote_invested,
        position.entry_fee_quote,
        position.entry_slippage_pct,
        position.entry_spread_pct,
        position.entry_reference_price,
        position.score,
    ];
    positive.iter().all(|v| v.is_finite() && *v > 0.0) && finite.iter().all(|v| v.is_finite())
}

async fn persist_positions_with_retry(path: &Path, positions: &[Position]) -> Result<()> {
    let mut last_error = String::new();
    for attempt in 0..3 {
        match persist_positions(path, positions).await {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = format!("{error:#}");
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
    bail!("{last_error}")
}

async fn persist_positions(path: &Path, positions: &[Position]) -> Result<()> {
    let tmp_path = path.with_extension("json.tmp");
    let data = serde_json::to_string_pretty(positions)?;
    tokio::fs::write(&tmp_path, data)
        .await
        .with_context(|| format!("no se pudo escribir {}", tmp_path.display()))?;
    tokio::fs::rename(&tmp_path, path)
        .await
        .with_context(|| format!("no se pudo reemplazar {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn sample_position() -> Position {
        Position {
            id: "pos-test".to_string(),
            symbol: "TEST-USDC".to_string(),
            base_asset: "TEST".to_string(),
            quantity: 1.0,
            entry_price: 100.0,
            initial_stop_loss: 90.0,
            stop_loss: 90.0,
            take_profit: 120.0,
            highest_price: 100.0,
            stop_loss_pct: 10.0,
            take_profit_pct: 20.0,
            trailing_stop_pct: 2.0,
            breakeven_at_r: 1.0,
            opened_at: Utc::now(),
            score: 70.0,
            entry_order_id: "order-test".to_string(),
            entry_client_order_id: "client-test".to_string(),
            quote_invested: 100.05,
            reasons: Vec::new(),
            entry_fee_quote: 0.05,
            entry_slippage_pct: 0.0,
            entry_spread_pct: 0.1,
            entry_reference_price: 100.0,
            protection_order_id: None,
            protection_price: None,
        }
    }

    #[test]
    fn rejects_non_finite_or_non_positive_levels() {
        let base = sample_position();
        assert!(position_is_valid(&base));

        let mut bad = base.clone();
        bad.quantity = f64::NAN;
        assert!(!position_is_valid(&bad));

        let mut bad = base.clone();
        bad.entry_price = f64::INFINITY;
        assert!(!position_is_valid(&bad));

        let mut bad = base.clone();
        bad.stop_loss = 0.0;
        assert!(!position_is_valid(&bad));

        let mut bad = base.clone();
        bad.take_profit = f64::NAN;
        assert!(!position_is_valid(&bad));

        let mut bad = base.clone();
        bad.highest_price = -1.0;
        assert!(!position_is_valid(&bad));

        let mut bad = base;
        bad.trailing_stop_pct = f64::NAN;
        assert!(!position_is_valid(&bad));
    }

    #[test]
    fn rejects_duplicate_symbols() {
        let position = sample_position();
        let error =
            validate_loaded_positions(&[position.clone(), position], Path::new("positions.json"))
                .unwrap_err();
        assert!(error.to_string().contains("más de una posición"));
    }

    #[tokio::test]
    async fn reloads_open_positions_and_native_protection_after_restart() {
        let root =
            std::env::temp_dir().join(format!("pulso-store-restart-{}", uuid::Uuid::new_v4()));
        let path = root.join("positions.json");
        {
            let store = PositionStore::load(path.clone()).await.expect("store");
            let mut position = sample_position();
            position.protection_order_id = Some("stop-123".to_string());
            position.protection_price = Some(90.0);
            store.insert(position).await.expect("insertar");
        }
        let reloaded = PositionStore::load(path).await.expect("recargar");
        let positions = reloaded.snapshot().await;
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].symbol, "TEST-USDC");
        assert_eq!(
            positions[0].protection_order_id.as_deref(),
            Some("stop-123")
        );
        assert_eq!(positions[0].protection_price, Some(90.0));
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn resize_persist_failure_updates_memory_and_retry_recovers_file() {
        let root =
            std::env::temp_dir().join(format!("pulso-store-resize-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.expect("dir");
        let path = root.join("positions.json");
        let store = PositionStore::load(path.clone()).await.expect("store");
        store.insert(sample_position()).await.expect("insertar");
        // Se sustituye la carpeta por un archivo para forzar el fallo de guardado.
        tokio::fs::remove_dir_all(&root).await.expect("borrar dir");
        tokio::fs::write(&root, b"bloqueado")
            .await
            .expect("bloquear");

        let error = store
            .resize_position("TEST-USDC", 0.6, 60.03, 0.03)
            .await
            .expect_err("debe fallar el guardado");
        assert!(error.contains("no se pudo"), "error={error}");
        let positions = store.snapshot().await;
        assert!((positions[0].quantity - 0.6).abs() < 1e-12);
        assert!((positions[0].quote_invested - 60.03).abs() < 1e-12);
        assert!(store.retry_persist().await.is_err());

        tokio::fs::remove_file(&root).await.expect("desbloquear");
        tokio::fs::create_dir_all(&root).await.expect("recrear dir");
        store.retry_persist().await.expect("reintento");
        let reloaded = PositionStore::load(path).await.expect("recargar");
        let positions = reloaded.snapshot().await;
        assert!((positions[0].quantity - 0.6).abs() < 1e-12);
        assert!((positions[0].quote_invested - 60.03).abs() < 1e-12);
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn remove_persist_failure_removes_from_memory_and_can_retry_persist() {
        let root =
            std::env::temp_dir().join(format!("pulso-store-remove-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.expect("dir");
        let path = root.join("positions.json");
        let store = PositionStore::load(path.clone()).await.expect("store");
        store.insert(sample_position()).await.expect("insertar");
        tokio::fs::remove_dir_all(&root).await.expect("borrar dir");
        tokio::fs::write(&root, b"bloqueado")
            .await
            .expect("bloquear");

        let result = store.remove("TEST-USDC").await;
        assert!(matches!(result, RemoveResult::PersistFailed { .. }));
        assert_eq!(
            store.len().await,
            0,
            "no debe quedar en memoria para no revender"
        );
        assert!(store.retry_persist().await.is_err());

        tokio::fs::remove_file(&root).await.expect("desbloquear");
        tokio::fs::create_dir_all(&root).await.expect("recrear dir");
        store.retry_persist().await.expect("reintento");
        let reloaded = PositionStore::load(path).await.expect("recargar");
        assert!(reloaded.snapshot().await.is_empty());
        let _ = tokio::fs::remove_dir_all(&root).await;
    }
}
