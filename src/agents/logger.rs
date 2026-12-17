use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::fs::OpenOptions;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast::{error::RecvError, Receiver};

use crate::events::{Agent, Event, EventLevel, TradingEvent, WeakEventBus};

/// Las marcas de precio se escriben como máximo una vez por símbolo y minuto en el JSONL.
const POSITION_MARKED_LOG_INTERVAL: Duration = Duration::from_secs(60);
/// Evita repetir el mismo aviso al dashboard en cada evento si el disco sigue fallando.
const INTERNAL_ERROR_REPORT_INTERVAL: Duration = Duration::from_secs(60);

/// Agente 6: recibe todos los eventos del bus y los guarda en consola y en JSONL diario.
pub struct LoggerAgent {
    log_dir: PathBuf,
    rx: Receiver<TradingEvent>,
    bus: WeakEventBus,
    last_internal_error: Option<Instant>,
}

impl LoggerAgent {
    pub fn new(log_dir: PathBuf, rx: Receiver<TradingEvent>, bus: WeakEventBus) -> Self {
        Self {
            log_dir,
            rx,
            bus,
            last_internal_error: None,
        }
    }

    fn report_internal_error(&mut self, context: String, error: String) {
        eprintln!("[logger] {context}: {error}");
        let now = Instant::now();
        if self
            .last_internal_error
            .is_none_or(|last| now.duration_since(last) >= INTERNAL_ERROR_REPORT_INTERVAL)
        {
            self.last_internal_error = Some(now);
            self.bus.emit(
                Agent::Logger,
                EventLevel::Error,
                Event::AgentError { context, error },
            );
        }
    }

    pub async fn run(mut self) {
        if let Err(error) = tokio::fs::create_dir_all(&self.log_dir).await {
            let dir = self.log_dir.display().to_string();
            self.report_internal_error(
                "no se pudo crear la carpeta de logs".to_string(),
                format!("{dir}: {error}"),
            );
        }

        let mut current_date = String::new();
        let mut file: Option<tokio::fs::File> = None;
        let mut last_mark_logged: HashMap<String, Instant> = HashMap::new();

        loop {
            let event = match self.rx.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(skipped)) => {
                    self.report_internal_error(
                        "logger: eventos perdidos".to_string(),
                        format!("se perdieron {skipped} eventos por lentitud del logger"),
                    );
                    continue;
                }
                Err(RecvError::Closed) => break,
            };

            let marked_symbol = match &event.event {
                Event::PositionMarked { symbol, .. } => Some(symbol.clone()),
                _ => None,
            };
            let now = Instant::now();

            // Consola: una línea legible por evento. Se usa UTC para que la hora coincida
            // con la fecha del archivo JSONL; el dashboard convierte a la hora local.
            // Las marcas de precio van al JSONL, pero no ensucian la consola.
            if marked_symbol.is_none() {
                println!(
                    "{} {:<12} {:<5} {}",
                    event.ts.format("%H:%M:%SZ"),
                    event.agent.as_str(),
                    event.level.label(),
                    event.summary()
                );
            }

            // El JSONL guarda como máximo una marca por símbolo cada minuto para no crecer sin límite.
            if let Some(symbol) = &marked_symbol {
                last_mark_logged
                    .retain(|_, last| now.duration_since(*last) < POSITION_MARKED_LOG_INTERVAL);
                if last_mark_logged
                    .get(symbol)
                    .is_some_and(|last| now.duration_since(*last) < POSITION_MARKED_LOG_INTERVAL)
                {
                    continue;
                }
            }

            // Archivo: JSONL (marcas limitadas), un archivo por día UTC.
            let date = event.ts.format("%Y-%m-%d").to_string();
            if file.is_none() || date != current_date {
                let path = self.log_dir.join(format!("trading-{date}.jsonl"));
                match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .await
                {
                    Ok(opened) => {
                        file = Some(opened);
                        current_date = date;
                    }
                    Err(error) => {
                        self.report_internal_error(
                            format!("no se pudo abrir {}", path.display()),
                            error.to_string(),
                        );
                        file = None;
                    }
                }
            }

            let mut wrote = false;
            if let Some(handle) = file.as_mut() {
                match serde_json::to_string(&event) {
                    Ok(line) => {
                        if let Err(error) = handle.write_all(format!("{line}\n").as_bytes()).await {
                            self.report_internal_error(
                                "error escribiendo JSONL".to_string(),
                                error.to_string(),
                            );
                            file = None;
                        } else if let Err(error) = handle.flush().await {
                            self.report_internal_error(
                                "error vaciando JSONL".to_string(),
                                error.to_string(),
                            );
                            file = None;
                        } else {
                            wrote = true;
                        }
                    }
                    Err(error) => self.report_internal_error(
                        "no se pudo serializar el evento".to_string(),
                        error.to_string(),
                    ),
                }
            }
            if wrote {
                if let Some(symbol) = marked_symbol {
                    last_mark_logged.insert(symbol, Instant::now());
                }
            }
        }

        if let Some(handle) = file.as_mut() {
            let _ = handle.flush().await;
        }
    }
}
