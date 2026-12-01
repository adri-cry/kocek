use crate::auth::{self, RealSession};
use crate::error::{AppError, AppResult};
use crate::routes::auth::find_valid_invite;
use crate::routes::budget::RefForm;
use crate::routes::goals::NoticeQuery;
use crate::services::ledger;
use crate::state::AppState;
use crate::time::{now_utc_iso, now_wib};
use crate::views::{base_ctx, render};
use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

fn couple_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("created") => Some("Ruang Bersama berhasil dibuat! Bagikan kode 6 digit ke pasanganmu."),
        Some("joined") => Some("Berhasil bergabung ke Ruang Bersama pasangan!"),
        Some("code_refreshed") => Some("Kode undangan 6 digit baru berlaku 7 hari ke depan."),
        Some("renamed") => Some("Nama Ruang Bersama diperbarui."),
        Some("left") => Some("Kamu keluar dari Ruang Bersama dan kembali ke Dompet Pribadi."),
        _ => None,
    }
}

fn generate_6digit_code() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    let num = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 900_000 + 100_000;
    format!("{:06}", num)
}

fn invite_expiry_iso() -> String {
    (now_wib() + chrono::Duration::days(7))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn safe_return(raw: Option<&str>, fallback: &str) -> String {
    match raw.map(str::trim) {
        Some(p) if p.starts_with('/') && !p.starts_with("//") && !p.contains(['\r', '\n']) => {
            p.to_string()
        }
        _ => fallback.to_string(),
    }
}

type SpaceRow = (i64, String, Option<String>, Option<String>, String);

pub async fn halaman(
    State(state): State<AppState>,
    sess: RealSession,
    Query(q): Query<NoticeQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, sess.effective_ledger_id).await?;
    ctx.insert("notice".into(), json!(couple_notice(q.notice.as_deref())));

    let space_row: Option<SpaceRow> = sqlx::query_as(
        "SELECT cs.id, cs.nama, cs.invite_code, cs.invite_expires, cm.role \
         FROM couple_members cm \
         JOIN couple_spaces cs ON cs.id = cm.space_id \
         WHERE cm.user_id = ? ORDER BY cs.id LIMIT 1",
    )
    .bind(sess.real_user_id)
    .fetch_optional(&state.db)
    .await?;

    if let Some((space_id, nama, invite_code, invite_expires, my_role)) = space_row {
        let now = now_utc_iso();
        let active_code = match (&invite_code, &invite_expires) {
            (Some(c), Some(exp)) if exp.as_str() > now.as_str() => Some(c.clone()),
            _ => None,
        };
        let member_rows: Vec<(i64, String, String, String, String)> = sqlx::query_as(
            "SELECT u.id, COALESCE(NULLIF(u.username, ''), u.email), u.email, cm.role, cm.joined_at \
             FROM couple_members cm JOIN users u ON u.id = cm.user_id \
             WHERE cm.space_id = ? ORDER BY cm.joined_at",
        )
        .bind(space_id)
        .fetch_all(&state.db)
        .await?;

        let members: Vec<Value> = member_rows
            .into_iter()
            .map(|(id, m_nama, email, role, joined_at)| {
                json!({
                    "id": id,
                    "nama": m_nama,
                    "email": email,
                    "role": role,
                    "joined_at": joined_at,
                    "is_me": id == sess.real_user_id,
                })
            })
            .collect();

        ctx.insert(
            "space_detail".into(),
            json!({
                "id": space_id,
                "nama": nama,
                "my_role": my_role,
                "is_active": sess.active_space_id == Some(space_id),
                "invite_code": active_code,
                "invite_expires": invite_expires,
                "member_count": members.len(),
                "members": members,
            }),
        );
    } else {
        ctx.insert("space_detail".into(), Value::Null);
    }

    render(&state, "couple.html", ctx)
}

#[derive(Deserialize)]
pub struct CreateSpaceForm {
    #[serde(default)]
    pub ref_key: String,
    pub nama: String,
}

pub async fn buat_ruang(
    State(state): State<AppState>,
    sess: RealSession,
    Form(form): Form<CreateSpaceForm>,
) -> AppResult<Response> {
    let nama = form.nama.trim();
    if nama.is_empty() || nama.chars().count() > 50 {
        return Err(AppError::bad("Nama ruang bersama wajib diisi (maksimal 50 karakter)."));
    }

    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT space_id FROM couple_members WHERE user_id = ? LIMIT 1")
            .bind(sess.real_user_id)
            .fetch_optional(&state.db)
            .await?;
    if existing.is_some() {
        return Err(AppError::bad("Kamu sudah tergabung dalam Ruang Bersama."));
    }

    let Some(mut tx) = ledger::begin_idempotent(&state.db, sess.real_user_id, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/couple").into_response());
    };

    let now = now_utc_iso();
    let virtual_email = format!("couple+{}@kocek.local", Uuid::new_v4().simple());
    let ledger_res = sqlx::query(
        "INSERT INTO users (email, username, password_hash, created_at) VALUES (?, ?, '!', ?)",
    )
    .bind(&virtual_email)
    .bind(format!("couple_{}", &Uuid::new_v4().simple().to_string()[..10]))
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    let ledger_uid = ledger_res.last_insert_rowid();

    let code = generate_6digit_code();
    let expires = invite_expiry_iso();
    let space_res = sqlx::query(
        "INSERT INTO couple_spaces (ledger_user_id, nama, invite_code, invite_expires, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(ledger_uid)
    .bind(nama)
    .bind(&code)
    .bind(&expires)
    .bind(sess.real_user_id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    let space_id = space_res.last_insert_rowid();

    sqlx::query(
        "INSERT INTO couple_members (space_id, user_id, role, joined_at) VALUES (?, ?, 'owner', ?)",
    )
    .bind(space_id)
    .bind(sess.real_user_id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    // Siapkan 1 akun awal di Ruang Bersama agar langsung siap mencatat.
    sqlx::query(
        "INSERT INTO accounts (user_id, nama, saldo_cents, created_at, updated_at) \
         VALUES (?, 'Kas Bersama', 0, ?, ?)",
    )
    .bind(ledger_uid)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    ledger::ensure_default_categories(&state.db, ledger_uid).await?;
    auth::set_session_space(&state.db, &sess.raw_token, Some(space_id)).await?;

    Ok(Redirect::to("/couple?notice=created").into_response())
}

#[derive(Deserialize)]
pub struct JoinForm {
    #[serde(default)]
    pub ref_key: String,
    pub kode: String,
}

pub async fn gabung_ruang(
    State(state): State<AppState>,
    sess: RealSession,
    Form(form): Form<JoinForm>,
) -> AppResult<Response> {
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT space_id FROM couple_members WHERE user_id = ? LIMIT 1")
            .bind(sess.real_user_id)
            .fetch_optional(&state.db)
            .await?;
    if existing.is_some() {
        return Err(AppError::bad("Kamu sudah berada di dalam Ruang Bersama."));
    }

    let Some((space_id, _, _)) = find_valid_invite(&state.db, Some(&form.kode)).await? else {
        return Err(AppError::bad("Kode undangan 6 digit tidak valid, penuh, atau sudah kedaluwarsa."));
    };

    let Some(mut tx) = ledger::begin_idempotent(&state.db, sess.real_user_id, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/couple").into_response());
    };
    sqlx::query(
        "INSERT INTO couple_members (space_id, user_id, role, joined_at) VALUES (?, ?, 'member', ?)",
    )
    .bind(space_id)
    .bind(sess.real_user_id)
    .bind(now_utc_iso())
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE couple_spaces SET invite_code = NULL, invite_expires = NULL WHERE id = ?")
        .bind(space_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    auth::set_session_space(&state.db, &sess.raw_token, Some(space_id)).await?;
    Ok(Redirect::to("/couple?notice=joined").into_response())
}

#[derive(Deserialize)]
pub struct SwitchForm {
    pub mode: String,
    pub return_to: Option<String>,
}

pub async fn pindah_mode(
    State(state): State<AppState>,
    sess: RealSession,
    Form(form): Form<SwitchForm>,
) -> AppResult<Response> {
    let dest = safe_return(form.return_to.as_deref(), "/");
    if form.mode.trim() == "couple" {
        let member: Option<(i64,)> =
            sqlx::query_as("SELECT space_id FROM couple_members WHERE user_id = ? LIMIT 1")
                .bind(sess.real_user_id)
                .fetch_optional(&state.db)
                .await?;
        let Some((space_id,)) = member else {
            return Ok(Redirect::to("/couple").into_response());
        };
        auth::set_session_space(&state.db, &sess.raw_token, Some(space_id)).await?;
    } else {
        auth::set_session_space(&state.db, &sess.raw_token, None).await?;
    }
    Ok(Redirect::to(&dest).into_response())
}

pub async fn segarkan_kode(
    State(state): State<AppState>,
    sess: RealSession,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, sess.real_user_id, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/couple").into_response());
    };
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT cs.id, (SELECT COUNT(*) FROM couple_members m WHERE m.space_id = cs.id) \
         FROM couple_members cm JOIN couple_spaces cs ON cs.id = cm.space_id \
         WHERE cm.user_id = ? LIMIT 1",
    )
    .bind(sess.real_user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((space_id, cnt)) = row else {
        return Err(AppError::NotFound);
    };
    if cnt >= 2 {
        return Err(AppError::bad("Ruang Bersama sudah berisi 2 anggota."));
    }

    let code = generate_6digit_code();
    let exp = invite_expiry_iso();
    sqlx::query("UPDATE couple_spaces SET invite_code = ?, invite_expires = ? WHERE id = ?")
        .bind(&code)
        .bind(&exp)
        .bind(space_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/couple?notice=code_refreshed").into_response())
}

pub async fn ubah_nama(
    State(state): State<AppState>,
    sess: RealSession,
    Form(form): Form<CreateSpaceForm>,
) -> AppResult<Response> {
    let nama = form.nama.trim();
    if nama.is_empty() || nama.chars().count() > 50 {
        return Err(AppError::bad("Nama ruang bersama wajib diisi (maksimal 50 karakter)."));
    }
    let Some(mut tx) = ledger::begin_idempotent(&state.db, sess.real_user_id, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/couple").into_response());
    };
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT space_id FROM couple_members WHERE user_id = ? LIMIT 1")
            .bind(sess.real_user_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((space_id,)) = row else {
        return Err(AppError::NotFound);
    };
    sqlx::query("UPDATE couple_spaces SET nama = ? WHERE id = ?")
        .bind(nama)
        .bind(space_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/couple?notice=renamed").into_response())
}

pub async fn keluar_ruang(
    State(state): State<AppState>,
    sess: RealSession,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, sess.real_user_id, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/couple").into_response());
    };
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT cs.id, cs.ledger_user_id FROM couple_members cm \
         JOIN couple_spaces cs ON cs.id = cm.space_id \
         WHERE cm.user_id = ? LIMIT 1",
    )
    .bind(sess.real_user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((space_id, ledger_uid)) = row else {
        return Ok(Redirect::to("/couple").into_response());
    };

    sqlx::query("DELETE FROM couple_members WHERE space_id = ? AND user_id = ?")
        .bind(space_id)
        .bind(sess.real_user_id)
        .execute(&mut *tx)
        .await?;

    let (rem,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM couple_members WHERE space_id = ?")
            .bind(space_id)
            .fetch_one(&mut *tx)
            .await?;
    if rem == 0 {
        sqlx::query("DELETE FROM couple_spaces WHERE id = ?")
            .bind(space_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM users WHERE id = ? AND password_hash = '!'")
            .bind(ledger_uid)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    auth::set_session_space(&state.db, &sess.raw_token, None).await?;
    Ok(Redirect::to("/couple?notice=left").into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman))
        .route("/create", post(buat_ruang))
        .route("/join", post(gabung_ruang))
        .route("/switch", post(pindah_mode))
        .route("/invite", post(segarkan_kode))
        .route("/rename", post(ubah_nama))
        .route("/leave", post(keluar_ruang))
}
