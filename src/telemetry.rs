use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

/// Eventos de telemetria publicados pelo worker, baixador e pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TelemetryEvent {
    Idle,
    Downloading {
        model: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        pct: u8,
    },
    Processing {
        user_id: String,
        filename: String,
        stage: String,
        pct: u8,
    },
    Completed {
        user_id: String,
        filename: String,
    },
    Failed {
        user_id: String,
        filename: String,
        error: String,
    },
}

/// Canal compartilhado de telemetria em tempo real (SSE) com filtro por usuária.
#[derive(Clone)]
pub struct TelemetryHub {
    tx: broadcast::Sender<TelemetryEvent>,
    latest_tx: watch::Sender<TelemetryEvent>,
    latest_rx: watch::Receiver<TelemetryEvent>,
}

impl TelemetryHub {
    /// Cria um hub com capacidade de buffer `capacity` para eventos em stream.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        let (latest_tx, latest_rx) = watch::channel(TelemetryEvent::Idle);
        Self {
            tx,
            latest_tx,
            latest_rx,
        }
    }

    /// Publica um novo evento para assinantes e atualiza o estado atual.
    pub fn publish(&self, event: TelemetryEvent) {
        let _ = self.latest_tx.send(event.clone());
        let _ = self.tx.send(event);
    }

    /// Retorna um receptor broadcast para consumo SSE.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<TelemetryEvent> {
        self.tx.subscribe()
    }

    /// Retorna o último estado registrado.
    #[must_use]
    pub fn latest(&self) -> TelemetryEvent {
        self.latest_rx.borrow().clone()
    }

    /// Determina se um evento pode ser exibido para `viewer_user_id` sem vazar dados de outras usuárias.
    #[must_use]
    pub fn is_visible_to(&self, event: &TelemetryEvent, viewer_user_id: &str) -> bool {
        match event {
            TelemetryEvent::Idle | TelemetryEvent::Downloading { .. } => true,
            TelemetryEvent::Processing { user_id, .. }
            | TelemetryEvent::Completed { user_id, .. }
            | TelemetryEvent::Failed { user_id, .. } => user_id == viewer_user_id,
        }
    }
}
