use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

/// Buffer circular em memória para exibir logs recentes na aba administrativa.
#[derive(Clone)]
pub struct LogBuffer {
    lines: Arc<Mutex<VecDeque<String>>>,
    capacity: usize,
}

impl LogBuffer {
    /// Cria um buffer circular com capacidade máxima de `capacity` linhas.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            lines: Arc::new(Mutex::new(VecDeque::with_capacity(capacity))),
            capacity: capacity.max(1),
        }
    }

    /// Registra uma linha no buffer circular.
    pub fn push(&self, line: String) {
        if let Ok(mut guard) = self.lines.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(line);
        }
    }

    /// Retorna as últimas `tail` linhas armazenadas.
    #[must_use]
    pub fn tail(&self, count: usize) -> Vec<String> {
        let Ok(guard) = self.lines.lock() else {
            return Vec::new();
        };
        let len = guard.len();
        let skip = len.saturating_sub(count);
        guard.iter().skip(skip).cloned().collect()
    }
}

/// Layer `tracing` que replica eventos formatados para o `LogBuffer`.
pub struct LogBufferLayer {
    buffer: LogBuffer,
}

impl LogBufferLayer {
    /// Cria layer conectado a `buffer`.
    #[must_use]
    pub fn new(buffer: LogBuffer) -> Self {
        Self { buffer }
    }
}

struct MessageVisitor {
    message: String,
    fields: Vec<String>,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }
}

impl<S: Subscriber> Layer<S> for LogBufferLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor {
            message: String::new(),
            fields: Vec::new(),
        };
        event.record(&mut visitor);
        let meta = event.metadata();
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let extra = if visitor.fields.is_empty() {
            String::new()
        } else {
            format!(" ({})", visitor.fields.join(", "))
        };
        let line = format!(
            "[{ts}] [{}] {}{extra}",
            meta.level(),
            visitor.message.trim_matches('"')
        );
        self.buffer.push(line);
    }
}
