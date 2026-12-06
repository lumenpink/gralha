use std::path::Path;
use std::sync::Mutex;

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::chunking::{
    cosine_similarity, decode_f32_le, encode_f32_le, l2_normalize, AudioChunk,
};
use crate::domain::job::{next_state_after_failure, JobStatus};

/// Erros da camada de persistência SQLite.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("erro SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("erro de I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("lock interno do banco corrompido")]
    LockPoisoned,
}

/// Registro de usuária persistido no SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub dominant_speaker_label: String,
    pub created_at: String,
}

/// Registro de job na fila global de GPU.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: i64,
    pub user_id: String,
    pub filename: String,
    pub status: JobStatus,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub mocambo_sha256: Option<String>,
}

/// Metadados de aula processada pertencente a uma usuária.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LessonRecord {
    pub user_id: String,
    pub stem: String,
    pub audio_filename: String,
    pub duration_secs: Option<f64>,
    pub has_summary: bool,
    pub processed_at: String,
    pub mocambo_sha256: Option<String>,
}

/// Resultado de busca semântica para um chunk específico.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub chunk_id: String,
    pub arquivo_audio: String,
    pub inicio_seg: f64,
    pub fim_seg: f64,
    pub falante_principal: String,
    pub texto: String,
    pub score: f32,
}

/// Camada única de acesso SQLite (`users`, `jobs`, `lessons`, `chunks`).
pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    /// Abre (ou cria) o banco SQLite em `path` e executa as migrações embutidas.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let p = path.as_ref();
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(p)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.migrate()?;
        Ok(db)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, DbError> {
        self.conn.lock().map_err(|_| DbError::LockPoisoned)
    }

    fn migrate(&self) -> Result<(), DbError> {
        let conn = self.lock()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS users (
                id TEXT PRIMARY KEY,
                display_name TEXT,
                email TEXT,
                dominant_speaker_label TEXT NOT NULL DEFAULT 'Professora',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id TEXT NOT NULL,
                filename TEXT NOT NULL,
                status TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                mocambo_sha256 TEXT,
                FOREIGN KEY(user_id) REFERENCES users(id)
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_status_id ON jobs(status, id);
            CREATE INDEX IF NOT EXISTS idx_jobs_user_file ON jobs(user_id, filename, status);

            CREATE TABLE IF NOT EXISTS lessons (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id TEXT NOT NULL,
                stem TEXT NOT NULL,
                audio_filename TEXT NOT NULL,
                duration_secs REAL,
                has_summary INTEGER NOT NULL DEFAULT 0,
                processed_at TEXT NOT NULL,
                mocambo_sha256 TEXT,
                UNIQUE(user_id, stem),
                FOREIGN KEY(user_id) REFERENCES users(id)
            );

            CREATE TABLE IF NOT EXISTS chunks (
                id TEXT NOT NULL,
                user_id TEXT NOT NULL,
                arquivo_audio TEXT NOT NULL,
                inicio_seg REAL NOT NULL,
                fim_seg REAL NOT NULL,
                falante_principal TEXT NOT NULL,
                texto TEXT NOT NULL,
                embedding BLOB NOT NULL,
                PRIMARY KEY(user_id, id),
                FOREIGN KEY(user_id) REFERENCES users(id)
            );
            CREATE INDEX IF NOT EXISTS idx_chunks_user ON chunks(user_id);",
        )?;
        Self::ensure_column(&conn, "jobs", "mocambo_sha256", "TEXT")?;
        Self::ensure_column(&conn, "lessons", "mocambo_sha256", "TEXT")?;
        Ok(())
    }

    fn ensure_column(
        conn: &Connection,
        table: &str,
        column: &str,
        col_type: &str,
    ) -> Result<(), DbError> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let exists = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .any(|name| name.as_deref() == Ok(column));
        if !exists {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {col_type}"),
                [],
            )?;
        }
        Ok(())
    }

    /// Garante existência da usuária, atualizando display_name/email se informados.
    pub fn ensure_user(
        &self,
        user_id: &str,
        display_name: Option<&str>,
        email: Option<&str>,
        default_speaker_label: &str,
    ) -> Result<UserRecord, DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO users (id, display_name, email, dominant_speaker_label, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               display_name = COALESCE(excluded.display_name, users.display_name),
               email = COALESCE(excluded.email, users.email)",
            params![user_id, display_name, email, default_speaker_label, now],
        )?;
        Self::get_user_locked(&conn, user_id)?
            .ok_or(DbError::Sql(rusqlite::Error::QueryReturnedNoRows))
    }

    /// Busca registro de usuária pelo ID.
    pub fn get_user(&self, user_id: &str) -> Result<Option<UserRecord>, DbError> {
        let conn = self.lock()?;
        Self::get_user_locked(&conn, user_id)
    }

    fn get_user_locked(conn: &Connection, user_id: &str) -> Result<Option<UserRecord>, DbError> {
        let row = conn
            .query_row(
                "SELECT id, display_name, email, dominant_speaker_label, created_at
                 FROM users WHERE id = ?1",
                params![user_id],
                |r| {
                    Ok(UserRecord {
                        id: r.get(0)?,
                        display_name: r.get(1)?,
                        email: r.get(2)?,
                        dominant_speaker_label: r.get(3)?,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Atualiza o rótulo do falante dominante para uma usuária específica.
    pub fn update_speaker_label(&self, user_id: &str, label: &str) -> Result<(), DbError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE users SET dominant_speaker_label = ?1 WHERE id = ?2",
            params![label, user_id],
        )?;
        Ok(())
    }

    /// Enfileira um áudio para processamento (idempotente se já estiver pendente/processando).
    pub fn enqueue_job(&self, user_id: &str, filename: &str) -> Result<i64, DbError> {
        self.enqueue_job_internal(user_id, filename, None)
    }

    /// Enfileira um áudio referenciado por SHA-256 no Mocambo.
    pub fn enqueue_mocambo_job(
        &self,
        user_id: &str,
        filename: &str,
        mocambo_sha256: &str,
    ) -> Result<i64, DbError> {
        self.enqueue_job_internal(user_id, filename, Some(mocambo_sha256))
    }

    fn enqueue_job_internal(
        &self,
        user_id: &str,
        filename: &str,
        mocambo_sha256: Option<&str>,
    ) -> Result<i64, DbError> {
        let conn = self.lock()?;
        if let Some(existing_id) = conn
            .query_row(
                "SELECT id FROM jobs
                 WHERE user_id = ?1 AND filename = ?2 AND status IN ('pending', 'processing')
                 LIMIT 1",
                params![user_id, filename],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(existing_id);
        }

        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO jobs (user_id, filename, status, attempts, last_error, created_at, updated_at, mocambo_sha256)
             VALUES (?1, ?2, 'pending', 0, NULL, ?3, ?3, ?4)",
            params![user_id, filename, now, mocambo_sha256],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Recupera jobs que estavam em `processing` quando o processo caiu, voltando-os para `pending`.
    pub fn recover_interrupted_jobs(&self) -> Result<usize, DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE jobs SET status = 'pending', updated_at = ?1 WHERE status = 'processing'",
            params![now],
        )?;
        Ok(changed)
    }

    /// Reserva o próximo job `pending` em ordem FIFO marcando-o como `processing`.
    pub fn claim_next_job(&self) -> Result<Option<JobRecord>, DbError> {
        let conn = self.lock()?;
        let next = conn
            .query_row(
                "SELECT id, user_id, filename, status, attempts, last_error, created_at, updated_at, mocambo_sha256
                 FROM jobs WHERE status = 'pending' ORDER BY id ASC LIMIT 1",
                [],
                Self::map_job_row,
            )
            .optional()?;

        let Some(mut job) = next else {
            return Ok(None);
        };

        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE jobs SET status = 'processing', updated_at = ?1 WHERE id = ?2",
            params![now, job.id],
        )?;
        job.status = JobStatus::Processing;
        job.updated_at = now;
        Ok(Some(job))
    }

    /// Marca um job como concluído.
    pub fn mark_job_done(&self, job_id: i64) -> Result<(), DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock()?;
        conn.execute(
            "UPDATE jobs SET status = 'done', last_error = NULL, updated_at = ?1 WHERE id = ?2",
            params![now, job_id],
        )?;
        Ok(())
    }

    /// Registra uma falha e devolve o novo estado (`Pending` ou `Quarantined` após 3 falhas).
    pub fn record_job_failure(&self, job_id: i64, error_msg: &str) -> Result<JobStatus, DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock()?;
        let current_attempts: u32 = conn.query_row(
            "SELECT attempts FROM jobs WHERE id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        let attempts = current_attempts.saturating_add(1);
        let next_status = next_state_after_failure(attempts);
        conn.execute(
            "UPDATE jobs SET status = ?1, attempts = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?5",
            params![next_status.as_str(), attempts, error_msg, now, job_id],
        )?;
        Ok(next_status)
    }

    /// Lista jobs recentes da fila global (para painel admin).
    pub fn list_jobs(&self) -> Result<Vec<JobRecord>, DbError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, user_id, filename, status, attempts, last_error, created_at, updated_at, mocambo_sha256
             FROM jobs ORDER BY id DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([], Self::map_job_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    fn map_job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
        let status_raw: String = r.get(3)?;
        Ok(JobRecord {
            id: r.get(0)?,
            user_id: r.get(1)?,
            filename: r.get(2)?,
            status: JobStatus::parse(&status_raw).unwrap_or(JobStatus::Pending),
            attempts: r.get(4)?,
            last_error: r.get(5)?,
            created_at: r.get(6)?,
            updated_at: r.get(7)?,
            mocambo_sha256: r.get(8)?,
        })
    }

    /// Registra ou atualiza metadados de uma aula pertencente a `user_id` (fluxo local).
    pub fn upsert_lesson(
        &self,
        user_id: &str,
        stem: &str,
        audio_filename: &str,
        duration_secs: Option<f64>,
        has_summary: bool,
    ) -> Result<(), DbError> {
        self.upsert_lesson_with_mocambo(
            user_id,
            stem,
            audio_filename,
            duration_secs,
            has_summary,
            None,
        )
    }

    /// Registra ou atualiza metadados de uma aula pertencente a `user_id`, opcionalmente referenciando o hash no Mocambo.
    pub fn upsert_lesson_with_mocambo(
        &self,
        user_id: &str,
        stem: &str,
        audio_filename: &str,
        duration_secs: Option<f64>,
        has_summary: bool,
        mocambo_sha256: Option<&str>,
    ) -> Result<(), DbError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO lessons (user_id, stem, audio_filename, duration_secs, has_summary, processed_at, mocambo_sha256)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(user_id, stem) DO UPDATE SET
               audio_filename = excluded.audio_filename,
               duration_secs = COALESCE(excluded.duration_secs, lessons.duration_secs),
               has_summary = excluded.has_summary,
               processed_at = excluded.processed_at,
               mocambo_sha256 = COALESCE(excluded.mocambo_sha256, lessons.mocambo_sha256)",
            params![
                user_id,
                stem,
                audio_filename,
                duration_secs,
                i32::from(has_summary),
                now,
                mocambo_sha256
            ],
        )?;
        Ok(())
    }

    /// Busca metadados de uma aula pelo nome do arquivo de áudio dentro do escopo de `user_id`.
    pub fn get_lesson_by_audio_filename(
        &self,
        user_id: &str,
        audio_filename: &str,
    ) -> Result<Option<LessonRecord>, DbError> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT user_id, stem, audio_filename, duration_secs, has_summary, processed_at, mocambo_sha256
                 FROM lessons WHERE user_id = ?1 AND audio_filename = ?2 LIMIT 1",
                params![user_id, audio_filename],
                Self::map_lesson_row,
            )
            .optional()?;
        Ok(row)
    }

    fn map_lesson_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LessonRecord> {
        let has_sum: i32 = r.get(4)?;
        Ok(LessonRecord {
            user_id: r.get(0)?,
            stem: r.get(1)?,
            audio_filename: r.get(2)?,
            duration_secs: r.get(3)?,
            has_summary: has_sum != 0,
            processed_at: r.get(5)?,
            mocambo_sha256: r.get(6)?,
        })
    }

    /// Lista todas as aulas pertencentes exclusivamente a `user_id`.
    pub fn list_lessons_for_user(&self, user_id: &str) -> Result<Vec<LessonRecord>, DbError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT user_id, stem, audio_filename, duration_secs, has_summary, processed_at, mocambo_sha256
             FROM lessons WHERE user_id = ?1 ORDER BY processed_at DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![user_id], Self::map_lesson_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Lista IDs de todas as usuárias registradas no banco.
    pub fn list_user_ids(&self) -> Result<Vec<String>, DbError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT id FROM users ORDER BY id ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Insere ou atualiza chunks e embeddings L2-normalizados para `user_id`.
    pub fn upsert_chunks(
        &self,
        user_id: &str,
        items: &[(AudioChunk, Vec<f32>)],
    ) -> Result<(), DbError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO chunks (id, user_id, arquivo_audio, inicio_seg, fim_seg, falante_principal, texto, embedding)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(user_id, id) DO UPDATE SET
                   arquivo_audio = excluded.arquivo_audio,
                   inicio_seg = excluded.inicio_seg,
                   fim_seg = excluded.fim_seg,
                   falante_principal = excluded.falante_principal,
                   texto = excluded.texto,
                   embedding = excluded.embedding",
            )?;
            for (chunk, emb) in items {
                let mut norm_emb = emb.clone();
                l2_normalize(&mut norm_emb);
                let blob = encode_f32_le(&norm_emb);
                stmt.execute(params![
                    chunk.id,
                    user_id,
                    chunk.arquivo_audio,
                    chunk.inicio_seg,
                    chunk.fim_seg,
                    chunk.falante_principal,
                    chunk.texto,
                    blob
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Busca os `limit` chunks mais próximos semanticamente dentro do acervo de `user_id`.
    pub fn search_chunks_for_user(
        &self,
        user_id: &str,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<SearchHit>, DbError> {
        let mut q = query_embedding.to_vec();
        l2_normalize(&mut q);

        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, arquivo_audio, inicio_seg, fim_seg, falante_principal, texto, embedding
             FROM chunks WHERE user_id = ?1",
        )?;
        let rows = stmt.query_map(params![user_id], |r| {
            let blob: Vec<u8> = r.get(6)?;
            let emb = decode_f32_le(&blob);
            let score = cosine_similarity(&q, &emb);
            Ok(SearchHit {
                chunk_id: r.get(0)?,
                arquivo_audio: r.get(1)?,
                inicio_seg: r.get(2)?,
                fim_seg: r.get(3)?,
                falante_principal: r.get(4)?,
                texto: r.get(5)?,
                score,
            })
        })?;

        let mut hits = Vec::new();
        for row in rows {
            hits.push(row?);
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit);
        Ok(hits)
    }
}
