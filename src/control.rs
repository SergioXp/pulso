use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// Control compartido de pausa. En pausa se detienen los escaneos y las compras nuevas;
/// el vigilante de ventas sigue activo para gestionar las posiciones abiertas.
#[derive(Clone, Default)]
pub struct BotControl {
    paused: Arc<AtomicBool>,
    resume_seq: Arc<AtomicU64>,
}

impl BotControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Cambia el estado de pausa. Devuelve `true` si hubo cambio.
    pub fn set_paused(&self, paused: bool) -> bool {
        let previous = self.paused.swap(paused, Ordering::SeqCst);
        if previous && !paused {
            self.resume_seq.fetch_add(1, Ordering::SeqCst);
        }
        previous != paused
    }

    /// Secuencia que aumenta en cada reanudación; el scanner la usa para escanear de inmediato.
    pub fn resume_seq(&self) -> u64 {
        self.resume_seq.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_and_resume_track_changes_and_resume_sequence() {
        let control = BotControl::new();
        assert!(!control.is_paused());
        let seq = control.resume_seq();

        assert!(control.set_paused(true));
        assert!(!control.set_paused(true));
        assert!(control.is_paused());
        assert_eq!(control.resume_seq(), seq);

        assert!(control.set_paused(false));
        assert!(!control.is_paused());
        assert_eq!(control.resume_seq(), seq + 1);
    }
}
