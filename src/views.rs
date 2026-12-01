use crate::error::{AppError, AppResult};
use crate::state::AppState;
use axum::response::Html;
use chrono::Datelike;
use serde_json::{json, Map, Value};

/// Context dasar yang dipakai semua halaman: identitas user + bulan & tanggal WIB berjalan.
pub async fn base_ctx(state: &AppState, user_id: i64) -> AppResult<Map<String, Value>> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT email, COALESCE(NULLIF(username, ''), email) FROM users WHERE id = ?"
    ).bind(user_id).fetch_optional(&state.db).await?;
    let (email, nama) = row.ok_or(AppError::Unauthorized)?;
    crate::services::ledger::ensure_default_categories(&state.db, user_id).await?;
    let mut ctx = Map::new();
    ctx.insert("user".into(), json!({ "id": user_id, "email": email, "nama": nama }));
    ctx.insert("bulan".into(), json!(crate::time::current_month_wib()));
    ctx.insert("tahun".into(), json!(crate::time::now_wib().year()));
    ctx.insert("today".into(), json!(crate::time::today_wib()));
    ctx.insert(
        "quick_akun".into(),
        json!(crate::services::ledger::user_accounts_json(&state.db, user_id).await?),
    );
    ctx.insert(
        "quick_kategori".into(),
        json!(crate::services::ledger::user_categories_json(&state.db, user_id).await?),
    );
    ctx.insert(
        "quick_recent_kat".into(),
        json!(crate::services::ledger::recent_categories_json(&state.db, user_id).await?),
    );
    ctx.insert(
        "quick_default_akun_id".into(),
        json!(crate::services::ledger::default_account_id(&state.db, user_id).await?),
    );
    let (inbox_count,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM inbox_drafts WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&state.db)
            .await
            .unwrap_or((0,));
    ctx.insert("inbox_count".into(), json!(inbox_count));

    // Cek apakah konteks aktif saat ini adalah Ruang Couple atau Dompet Pribadi yang punya Ruang Couple.
    let active_couple: Option<(i64, String)> =
        sqlx::query_as("SELECT id, nama FROM couple_spaces WHERE ledger_user_id = ?")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    let couple_ctx = if let Some((space_id, space_nama)) = active_couple {
        let members: Vec<(String,)> = sqlx::query_as(
            "SELECT COALESCE(NULLIF(u.username, ''), u.email) \
             FROM couple_members cm JOIN users u ON u.id = cm.user_id \
             WHERE cm.space_id = ? ORDER BY cm.joined_at",
        )
        .bind(space_id)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
        let label = members
            .into_iter()
            .map(|(n,)| n)
            .collect::<Vec<_>>()
            .join(" & ");
        ctx.insert(
            "user".into(),
            json!({ "id": user_id, "email": label, "nama": space_nama }),
        );
        json!({
            "has_space": true,
            "is_active": true,
            "id": space_id,
            "nama": space_nama,
            "members_label": label,
        })
    } else {
        let owned_space: Option<(i64, String)> = sqlx::query_as(
            "SELECT cs.id, cs.nama FROM couple_members cm \
             JOIN couple_spaces cs ON cs.id = cm.space_id \
             WHERE cm.user_id = ? ORDER BY cs.id LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&state.db)
        .await?;
        if let Some((space_id, space_nama)) = owned_space {
            json!({
                "has_space": true,
                "is_active": false,
                "id": space_id,
                "nama": space_nama,
                "members_label": "",
            })
        } else {
            json!({
                "has_space": false,
                "is_active": false,
                "id": null,
                "nama": "",
                "members_label": "",
            })
        }
    };
    ctx.insert("couple".into(), couple_ctx);
    Ok(ctx)
}

pub fn render(state: &AppState, name: &str, ctx: Map<String, Value>) -> AppResult<Html<String>> {
    let template = state.templates.get_template(name).map_err(|e| AppError::internal(e.to_string()))?;
    let html = template.render(minijinja::value::Serde(ctx)).map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html))
}

/// Konversi cents ke integer rupiah (untuk prefill `<input>` tanpa `.0`).
pub fn rupiah_int(cents: i64) -> i64 {
    cents / 100
}

/// Format cents -> "Rp 1.234.567" (tanpa desimal, dibulatkan ke rupiah terdekat).
pub fn rupiah(cents: i64) -> String {
    let neg = cents < 0;
    let rupiah = cents.unsigned_abs().saturating_add(50) / 100;
    let mut s = rupiah.to_string();
    let mut out = String::new();
    while s.len() > 3 {
        let len = s.len();
        out.insert_str(0, &format!(".{}", &s[len - 3..]));
        s.truncate(len - 3);
    }
    let result = format!("Rp {}{}", s, out);
    if neg { format!("-{}", result) } else { result }
}

/// Versi pendek: 1.5jt, 2rb, 3M. Input juga cents.
pub fn rupiah_short(cents: i64) -> String {
    let neg = cents < 0;
    let v = cents.unsigned_abs().saturating_add(50) / 100;
    let (n, suffix) = if v >= 1_000_000_000 { (v as f64 / 1e9, "M") }
        else if v >= 1_000_000 { (v as f64 / 1e6, "jt") }
        else if v >= 1_000 { (v as f64 / 1e3, "rb") }
        else { (v as f64, "") };
    let formatted = format!("{:.1}", n);
    let text = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{}{}{}", if neg { "-" } else { "" }, text, suffix)
}
