use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::routes::budget::RefForm;
use crate::routes::goals::NoticeQuery;
use crate::services::ledger;
use crate::state::AppState;
use crate::views::{base_ctx, render};
use axum::extract::{Path, Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::{Value, json};

type CatRow = (i64, String, String, String, String, i64, i64);

fn category_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("created") => Some("Kategori baru berhasil ditambahkan."),
        Some("updated") => Some("Kategori berhasil diperbarui."),
        Some("deleted") => Some("Kategori dihapus. Transaksi lama tetap aman tanpa kategori."),
        _ => None,
    }
}

fn clean_hex_color(raw: &str) -> AppResult<String> {
    let c = raw.trim();
    if c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit()) {
        Ok(c.to_ascii_lowercase())
    } else {
        Err(AppError::bad("Warna harus berformat kode hex, misalnya #c8f169."))
    }
}

fn validate_cat_input<'a>(
    nama: &'a str,
    kind: &'a str,
    warna: &str,
    bucket: Option<&'a str>,
) -> AppResult<(&'a str, &'a str, String, &'a str)> {
    let nama = nama.trim();
    if nama.is_empty() || nama.chars().count() > 50 {
        return Err(AppError::bad("Nama kategori wajib diisi (maksimal 50 karakter)."));
    }
    let kind = kind.trim();
    if kind != "pengeluaran" && kind != "pemasukan" {
        return Err(AppError::bad("Jenis kategori harus pengeluaran atau pemasukan."));
    }
    let bucket = bucket
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("kebutuhan");
    if !matches!(bucket, "kebutuhan" | "keinginan" | "tabungan") {
        return Err(AppError::bad("Pos 50/30/20 tidak valid."));
    }
    let hex = clean_hex_color(warna)?;
    Ok((nama, kind, hex, bucket))
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<NoticeQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    let rows: Vec<CatRow> = sqlx::query_as(
        "SELECT c.id, c.nama, c.warna, c.kind, c.bucket, \
                (SELECT COUNT(*) FROM transactions t WHERE t.user_id = c.user_id AND t.kategori_id = c.id), \
                (SELECT COUNT(*) FROM budgets b WHERE b.user_id = c.user_id AND b.kategori_id = c.id) \
         FROM categories c WHERE c.user_id = ? ORDER BY c.kind DESC, c.nama COLLATE NOCASE",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;

    let mut pengeluaran: Vec<Value> = Vec::new();
    let mut pemasukan: Vec<Value> = Vec::new();
    for (id, nama, warna, kind, bucket, tx_count, budget_count) in rows {
        let item = json!({
            "id": id,
            "nama": nama,
            "warna": warna,
            "kind": kind,
            "bucket": bucket,
            "tx_count": tx_count,
            "budget_count": budget_count,
        });
        if kind == "pemasukan" {
            pemasukan.push(item);
        } else {
            pengeluaran.push(item);
        }
    }

    ctx.insert("notice".into(), json!(category_notice(q.notice.as_deref())));
    ctx.insert("pengeluaran_list".into(), json!(pengeluaran));
    ctx.insert("pemasukan_list".into(), json!(pemasukan));
    render(&state, "kategori.html", ctx)
}

#[derive(Debug, Deserialize)]
pub struct CategoryForm {
    #[serde(default)]
    pub ref_key: String,
    pub nama: String,
    pub kind: String,
    #[serde(default = "default_color")]
    pub warna: String,
    #[serde(default)]
    pub bucket: Option<String>,
}

fn default_color() -> String {
    "#c8f169".to_string()
}

pub async fn buat(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<CategoryForm>,
) -> AppResult<Response> {
    let (nama, kind, warna, bucket) =
        validate_cat_input(&form.nama, &form.kind, &form.warna, form.bucket.as_deref())?;
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/kategori").into_response());
    };

    let dup: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM categories WHERE user_id = ? AND LOWER(nama) = LOWER(?) AND kind = ?",
    )
    .bind(uid)
    .bind(nama)
    .bind(kind)
    .fetch_optional(&mut *tx)
    .await?;
    if dup.is_some() {
        return Err(AppError::bad("Kategori dengan nama dan jenis tersebut sudah ada."));
    }

    sqlx::query("INSERT INTO categories (user_id, nama, warna, kind, bucket) VALUES (?, ?, ?, ?, ?)")
        .bind(uid)
        .bind(nama)
        .bind(&warna)
        .bind(kind)
        .bind(bucket)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(Redirect::to("/kategori?notice=created").into_response())
}

pub async fn ubah(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<CategoryForm>,
) -> AppResult<Response> {
    let (nama, kind, warna, bucket) =
        validate_cat_input(&form.nama, &form.kind, &form.warna, form.bucket.as_deref())?;
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/kategori").into_response());
    };

    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM categories WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    if exists.is_none() {
        return Err(AppError::NotFound);
    }

    let dup: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM categories WHERE user_id = ? AND LOWER(nama) = LOWER(?) AND kind = ? AND id != ?",
    )
    .bind(uid)
    .bind(nama)
    .bind(kind)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if dup.is_some() {
        return Err(AppError::bad("Kategori lain dengan nama dan jenis tersebut sudah ada."));
    }

    sqlx::query(
        "UPDATE categories SET nama = ?, warna = ?, kind = ?, bucket = ? WHERE id = ? AND user_id = ?",
    )
    .bind(nama)
    .bind(&warna)
    .bind(kind)
    .bind(bucket)
    .bind(id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Redirect::to("/kategori?notice=updated").into_response())
}

pub async fn hapus(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/kategori").into_response());
    };

    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM categories WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    if exists.is_none() {
        return Err(AppError::NotFound);
    }

    sqlx::query("UPDATE transactions SET kategori_id = NULL WHERE user_id = ? AND kategori_id = ?")
        .bind(uid)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE recurring SET kategori_id = NULL WHERE user_id = ? AND kategori_id = ?")
        .bind(uid)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM categories WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(Redirect::to("/kategori?notice=deleted").into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman).post(buat))
        .route("/{id}/edit", post(ubah))
        .route("/{id}/delete", post(hapus))
}
