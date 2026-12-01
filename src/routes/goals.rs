use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::routes::budget::RefForm;
use crate::services::ledger;
use crate::state::AppState;
use crate::time::{now_utc_iso, parse_ymd, today_wib};
use crate::views::{base_ctx, render};
use axum::extract::{Path, Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
pub struct NoticeQuery {
    pub notice: Option<String>,
}

fn goal_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("reached") => Some("Tujuan ini sudah mencapai target."),
        Some("clamped") => Some("Top up disesuaikan ke target."),
        _ => None,
    }
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<NoticeQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("notice".into(), json!(goal_notice(q.notice.as_deref())));

    let rows: Vec<(i64, String, i64, i64, Option<String>, String)> = sqlx::query_as(
        "SELECT id, nama, target_cents, terkumpul_cents, target_tanggal, catatan \
         FROM goals WHERE user_id=? ORDER BY id DESC",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;
    let goals: Vec<_> = rows
        .into_iter()
        .map(|(id, nama, target_cents, terkumpul_cents, target_tanggal, catatan)| {
            let persen = if target_cents > 0 {
                (terkumpul_cents.saturating_mul(100) / target_cents).clamp(0, 100)
            } else {
                0
            };
            json!({
                "id": id, "nama": nama, "target_cents": target_cents,
                "terkumpul_cents": terkumpul_cents, "target_tanggal": target_tanggal,
                "catatan": catatan, "persen": persen,
            })
        })
        .collect();
    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    ctx.insert("goals".into(), json!(goals));
    ctx.insert("akun".into(), json!(akun));
    render(&state, "goals.html", ctx)
}

#[derive(Deserialize)]
pub struct GoalForm {
    #[serde(default)]
    pub ref_key: String,
    pub nama: String,
    #[serde(alias = "target_cents")]
    pub target: String,
    #[serde(default)]
    pub target_tanggal: Option<String>,
    #[serde(default)]
    pub catatan: Option<String>,
}

pub async fn buat(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<GoalForm>,
) -> AppResult<Response> {
    let nama = form.nama.trim();
    if nama.is_empty() {
        return Err(AppError::bad("Nama tujuan wajib diisi."));
    }
    let target_cents = ledger::parse_cents(&form.target)?;
    if target_cents <= 0 {
        return Err(AppError::bad("Target harus lebih dari nol."));
    }
    let target_tanggal = form.target_tanggal.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(t) = target_tanggal
        && parse_ymd(t).is_none()
    {
        return Err(AppError::bad("Tanggal target tidak valid."));
    }
    let catatan = form.catatan.as_deref().unwrap_or("").trim();
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/goals").into_response());
    };
    sqlx::query(
        "INSERT INTO goals (user_id, nama, target_cents, terkumpul_cents, target_tanggal, catatan, created_at) \
         VALUES (?, ?, ?, 0, ?, ?, ?)",
    )
    .bind(uid)
    .bind(nama)
    .bind(target_cents)
    .bind(target_tanggal)
    .bind(catatan)
    .bind(now_utc_iso())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Redirect::to("/goals").into_response())
}

#[derive(Deserialize)]
pub struct TopupForm {
    #[serde(default)]
    pub ref_key: String,
    #[serde(alias = "jumlah_cents")]
    pub jumlah: String,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
}

pub async fn topup(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<TopupForm>,
) -> AppResult<Response> {
    let amount = ledger::parse_cents(&form.jumlah)?;
    if amount <= 0 {
        return Err(AppError::bad("Jumlah top up harus lebih dari nol."));
    }
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/goals").into_response());
    };
    let goal: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT target_cents, terkumpul_cents, nama FROM goals WHERE id=? AND user_id=?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((target_cents, terkumpul_cents, goal_nama)) = goal else {
        return Err(AppError::NotFound);
    };
    let baru = terkumpul_cents.saturating_add(amount).min(target_cents);
    let added = baru - terkumpul_cents;
    if added <= 0 {
        tx.commit().await?;
        return Ok(Redirect::to("/goals?notice=reached").into_response());
    }
    let clamp = baru < terkumpul_cents.saturating_add(amount);
    sqlx::query("UPDATE goals SET terkumpul_cents=? WHERE id=? AND user_id=?")
        .bind(baru)
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;

    if let Some(acc) = form.akun_id {
        ledger::ensure_account(&mut tx, uid, acc).await?;
        ledger::apply_balance(&mut tx, uid, acc, -added).await?;
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
             VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(today_wib())
        .bind(-added)
        .bind(acc)
        .bind(format!("Tabung tujuan: {}", goal_nama))
        .bind(now_utc_iso())
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    let redirect = if clamp {
        Redirect::to("/goals?notice=clamped")
    } else {
        Redirect::to("/goals")
    };
    Ok(redirect.into_response())
}

pub async fn hapus(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/goals").into_response());
    };
    sqlx::query("DELETE FROM goals WHERE id=? AND user_id=?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/goals").into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman).post(buat))
        .route("/{id}/topup", post(topup))
        .route("/{id}/delete", post(hapus))
}
