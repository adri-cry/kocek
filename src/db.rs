use crate::error::AppResult;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use std::str::FromStr;
use std::time::Duration;

pub async fn init_pool(path: &str) -> AppResult<SqlitePool> {
    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path))?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;

    sqlx::raw_sql(include_str!("../schema.sql")).execute(&pool).await?;
    run_migrations(&pool).await?;

    // Bersihkan sesi kedaluwarsa dan request_keys > 30 hari agar tabel tidak tumbuh terus.
    let now = crate::time::now_utc_iso();
    let _ = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(&now)
        .execute(&pool)
        .await;
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let _ = sqlx::query("DELETE FROM request_keys WHERE created_at <= ?")
        .bind(&cutoff)
        .execute(&pool)
        .await;

    Ok(pool)
}

/// Migrasi aditif non-destruktif untuk basis data `kocek.db` yang sudah ada.
pub async fn run_migrations(pool: &SqlitePool) -> AppResult<()> {
    let cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(categories)")
            .fetch_all(pool)
            .await?;
    let has_bucket = cols.iter().any(|(_, name, ..)| name == "bucket");
    if !has_bucket {
        sqlx::query(
            "ALTER TABLE categories ADD COLUMN bucket TEXT NOT NULL DEFAULT 'kebutuhan' \
             CHECK (bucket IN ('kebutuhan','keinginan','tabungan'))",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "UPDATE categories SET bucket = 'keinginan' \
             WHERE kind = 'pengeluaran' AND LOWER(nama) IN ('hiburan','lainnya','jajan','kopi','liburan','hobi','belanja')",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "UPDATE categories SET bucket = 'tabungan' \
             WHERE LOWER(nama) IN ('tabungan','investasi','dana darurat')",
        )
        .execute(pool)
        .await?;
    }

    let sess_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(sessions)")
            .fetch_all(pool)
            .await?;
    let has_active_space = sess_cols.iter().any(|(_, name, ..)| name == "active_space_id");
    if !has_active_space {
        sqlx::query(
            "ALTER TABLE sessions ADD COLUMN active_space_id INTEGER REFERENCES couple_spaces(id) ON DELETE SET NULL",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Ambil setting sebagai i64 cents; default jika belum ada.
pub async fn get_setting_cents(db: &SqlitePool, user_id: i64, key: &str, default: i64) -> i64 {
    get_setting_str(db, user_id, key)
        .await
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Ambil setting string milik user; `None` jika belum diatur.
pub async fn get_setting_str(db: &SqlitePool, user_id: i64, key: &str) -> Option<String> {
    let row: Option<(String,)> = match sqlx::query_as("SELECT nilai FROM settings WHERE user_id = ? AND kunci = ?")
        .bind(user_id)
        .bind(key)
        .fetch_optional(db)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, key, "gagal membaca setting");
            None
        }
    };
    row.map(|(v,)| v)
}

/// Simpan satu pasangan kunci-nilai ke tabel `settings` dalam executor/transaksi.
pub async fn upsert_setting<'e, E>(executor: E, user_id: i64, key: &str, value: &str) -> AppResult<()>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "INSERT INTO settings (user_id, kunci, nilai) VALUES (?, ?, ?) \
         ON CONFLICT(user_id, kunci) DO UPDATE SET nilai = excluded.nilai",
    )
    .bind(user_id)
    .bind(key)
    .bind(value)
    .execute(executor)
    .await?;
    Ok(())
}
