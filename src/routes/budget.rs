use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::routes::dashboard::{selected_month, BulanQuery};
use crate::services::ledger;
use crate::state::AppState;
use crate::time::valid_month;
use crate::views::{base_ctx, render};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<BulanQuery>,
) -> AppResult<axum::response::Html<String>> {
    let bulan_aktif = selected_month(&q);
    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("bulan".into(), json!(bulan_aktif));
    if let Ok(y) = bulan_aktif[..4].parse::<i32>() {
        ctx.insert("tahun".into(), json!(y));
    }

    let kategori: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT id, nama, warna FROM categories WHERE user_id=? AND kind='pengeluaran' ORDER BY nama",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;
    ctx.insert(
        "kategori".into(),
        json!(kategori
            .into_iter()
            .map(|(id, nama, warna)| json!({ "id": id, "nama": nama, "warna": warna }))
            .collect::<Vec<_>>()),
    );

    let budget: Vec<(i64, String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT b.id, c.nama, c.warna, b.bulan, b.limit_cents, \
                COALESCE((SELECT SUM(t.jumlah_cents) FROM transactions t \
                          WHERE t.user_id=b.user_id AND t.kategori_id=b.kategori_id \
                            AND substr(t.tanggal,1,7)=b.bulan AND t.kind='pengeluaran'),0) \
         FROM budgets b JOIN categories c ON c.id=b.kategori_id AND c.user_id=b.user_id \
         WHERE b.user_id=? ORDER BY b.bulan DESC, c.nama",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;

    let mut total_limit_cents: i64 = 0;
    let mut total_terpakai_cents: i64 = 0;
    let budget_json: Vec<_> = budget
        .into_iter()
        .map(|(id, nama_kategori, warna, bulan, limit_cents, terpakai_cents)| {
            if bulan == bulan_aktif {
                total_limit_cents += limit_cents;
                total_terpakai_cents += terpakai_cents;
            }
            json!({
                "id": id, "nama_kategori": nama_kategori, "warna": warna, "bulan": bulan,
                "limit_cents": limit_cents, "terpakai_cents": terpakai_cents,
            })
        })
        .collect();
    let gaji_cents = crate::db::get_setting_cents(&state.db, uid, "gaji_cents", 350_000_000).await;

    ctx.insert("budget".into(), json!(budget_json));
    ctx.insert("gaji_cents".into(), json!(gaji_cents));
    ctx.insert("total_limit_cents".into(), json!(total_limit_cents));
    ctx.insert("total_terpakai_cents".into(), json!(total_terpakai_cents));
    ctx.insert(
        "insights".into(),
        crate::services::insights::compute_user_insights(&state.db, uid).await?,
    );

    render(&state, "budget.html", ctx)
}

#[derive(Deserialize)]
pub struct BudgetForm {
    #[serde(default)]
    pub ref_key: String,
    #[serde(default, deserialize_with = "ledger::de_i64_or_zero")]
    pub kategori_id: i64,
    pub bulan: String,
    #[serde(alias = "limit_cents")]
    pub limit: String,
}

pub async fn simpan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<BudgetForm>,
) -> AppResult<Response> {
    if !valid_month(&form.bulan) {
        return Err(AppError::bad("Bulan tidak valid."));
    }
    let limit_cents = ledger::parse_cents(&form.limit)?;
    if limit_cents < 0 {
        return Err(AppError::bad("Limit tidak boleh negatif."));
    }
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/budget").into_response());
    };

    let own: Option<(i64,)> = sqlx::query_as("SELECT id FROM categories WHERE id=? AND user_id=?")
        .bind(form.kategori_id)
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?;
    if own.is_none() {
        return Err(AppError::bad("Kategori tidak ditemukan."));
    }
    sqlx::query(
        "INSERT INTO budgets (user_id, kategori_id, bulan, limit_cents) VALUES (?, ?, ?, ?) \
         ON CONFLICT(user_id, kategori_id, bulan) DO UPDATE SET limit_cents=excluded.limit_cents",
    )
    .bind(uid)
    .bind(form.kategori_id)
    .bind(&form.bulan)
    .bind(limit_cents)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Redirect::to("/budget").into_response())
}

pub async fn hapus(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/budget").into_response());
    };
    sqlx::query("DELETE FROM budgets WHERE id=? AND user_id=?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/budget").into_response())
}

#[derive(Deserialize)]
pub struct RefForm {
    #[serde(default)]
    pub ref_key: String,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman).post(simpan))
        .route("/{id}/delete", post(hapus))
}
