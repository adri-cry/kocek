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

/// Ambil setting sebagai i64 cents; default jika belum ada.
pub async fn get_setting_cents(db: &SqlitePool, user_id: i64, key: &str, default: i64) -> i64 {
    let row: Option<(String,)> = match sqlx::query_as("SELECT nilai FROM settings WHERE user_id = ? AND kunci = ?")
        .bind(user_id).bind(key).fetch_optional(db).await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, key, "gagal membaca setting, pakai nilai default");
            None
        }
    };
    row.and_then(|(v,)| v.parse().ok()).unwrap_or(default)
}
