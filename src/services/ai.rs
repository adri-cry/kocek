//! Tahap 3: Layanan AI fleksibel (OpenAI-compatible: 9router, OpenRouter, Gemini, OpenAI, Ollama)
//! dilengkapi fallback Parser Bahasa Indonesia Lokal & Analis Keuangan Lokal agar fitur tetap jalan 0ms
//! walaupun endpoint AI eksternal belum diatur.

use crate::db::{get_setting_cents, get_setting_str};
use crate::error::{AppError, AppResult};
use crate::routes::settings::{KEY_AI_KEY, KEY_AI_MODEL, KEY_AI_URL, KEY_GAJI};
use crate::services::{insights, ledger};
use crate::time::{current_month_wib, parse_ymd, today_wib};
use crate::views::rupiah;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct AiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

impl AiConfig {
    pub fn is_ready(&self) -> bool {
        !self.base_url.is_empty() && !self.model.is_empty()
    }
}

pub async fn load_ai_config(db: &SqlitePool, uid: i64) -> AiConfig {
    let base_url = get_setting_str(db, uid, KEY_AI_URL)
        .await
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string();
    let model = get_setting_str(db, uid, KEY_AI_MODEL)
        .await
        .unwrap_or_default()
        .trim()
        .to_string();
    let api_key = get_setting_str(db, uid, KEY_AI_KEY)
        .await
        .unwrap_or_default()
        .trim()
        .to_string();
    AiConfig {
        base_url,
        model,
        api_key,
    }
}

struct TempPayload {
    path: PathBuf,
}

impl Drop for TempPayload {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn write_temp_payload(bytes: &[u8]) -> AppResult<TempPayload> {
    let path = std::env::temp_dir().join(format!("kocek-ai-{}.json", uuid::Uuid::new_v4()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| AppError::internal(e.to_string()))?;
        std::io::Write::write_all(&mut f, bytes).map_err(|e| AppError::internal(e.to_string()))?;
    }
    #[cfg(not(unix))]
    {
        tokio::fs::write(&path, bytes)
            .await
            .map_err(|e| AppError::internal(e.to_string()))?;
    }
    Ok(TempPayload { path })
}

/// Panggil endpoint `/chat/completions` OpenAI-compatible menggunakan `curl -K -`
/// sehingga API key tidak pernah muncul di daftar argumen proses OS.
pub async fn call_openai_compatible(cfg: &AiConfig, payload: &Value) -> AppResult<String> {
    if !cfg.is_ready() {
        return Err(AppError::bad(
            "Endpoint & Model AI belum diatur di halaman Pengaturan.",
        ));
    }
    let endpoint = format!("{}/chat/completions", cfg.base_url);
    let body_bytes = serde_json::to_vec(payload).map_err(|e| AppError::internal(e.to_string()))?;
    let temp = write_temp_payload(&body_bytes).await?;

    let mut curl_cfg = format!(
        "url = \"{}\"\nheader = \"Content-Type: application/json\"\n",
        endpoint.replace('"', "")
    );
    if !cfg.api_key.is_empty() {
        curl_cfg.push_str(&format!(
            "header = \"Authorization: Bearer {}\"\n",
            cfg.api_key.replace(['"', '\r', '\n'], "")
        ));
    }

    let mut child = Command::new("curl")
        .arg("-sS")
        .arg("--max-time")
        .arg("35")
        .arg("--data-binary")
        .arg(format!("@{}", temp.path.display()))
        .arg("-K")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| AppError::internal(format!("gagal menjalankan curl: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(curl_cfg.as_bytes()).await;
    }

    let out = child
        .wait_with_output()
        .await
        .map_err(|e| AppError::internal(format!("curl gagal selesai: {e}")))?;

    if !out.status.success() {
        let err_txt = String::from_utf8_lossy(&out.stderr);
        return Err(AppError::bad(format!(
            "Gagal menghubungi server AI ({}). Pastikan Base URL & layanan aktif.",
            err_txt.lines().next().unwrap_or("koneksi ditolak")
        )));
    }

    let parsed: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        AppError::bad("Respons dari endpoint AI bukan JSON valid. Periksa Base URL di Pengaturan.")
    })?;

    if let Some(err_msg) = parsed
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(|v| v.as_str())
    {
        return Err(AppError::bad(format!("Endpoint AI menolak permintaan: {err_msg}")));
    }

    let content = parsed["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| AppError::bad("Respons AI tidak berisi teks jawaban."))?;
    Ok(content.trim().to_string())
}

fn strip_code_fence(raw: &str) -> &str {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.strip_prefix("json").unwrap_or(rest).trim_start();
        if let Some(end) = rest.rfind("```") {
            return rest[..end].trim();
        }
    }
    t
}

/// Ekstrak nominal Rupiah dari teks bahasa Indonesia sehari-hari:
/// mendukung "45rb", "45k", "45 ribu", "1,5jt", "1.5 juta", "45.000", "45000".
pub fn extract_rupiah_from_text(text: &str) -> Option<(i64, String)> {
    let lower = text.to_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();

    for (idx, &tok) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ',' && c != '.');
        if clean.is_empty() || !clean.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }

        // Pisahkan bagian angka di depan dan akhiran huruf (rb/k/jt/ribu/juta)
        let split_pos = clean
            .find(|c: char| !c.is_ascii_digit() && c != ',' && c != '.')
            .unwrap_or(clean.len());
        let num_part = &clean[..split_pos];
        let mut unit = &clean[split_pos..];
        let mut consumed_next = false;

        if unit.is_empty() && idx + 1 < tokens.len() {
            let next_clean = tokens[idx + 1].trim_matches(|c: char| !c.is_ascii_alphabetic());
            if matches!(next_clean, "rb" | "ribu" | "k" | "jt" | "juta") {
                unit = next_clean;
                consumed_next = true;
            }
        }

        let multiplier: f64 = match unit {
            "rb" | "ribu" | "k" => 1_000.0,
            "jt" | "juta" => 1_000_000.0,
            "" => 1.0,
            _ => continue,
        };

        let amount_rp = if multiplier > 1.0 {
            let normalized = num_part.replace(',', ".");
            normalized.parse::<f64>().ok().map(|v| (v * multiplier).round() as i64)
        } else {
            let digits_only: String = num_part.chars().filter(|c| c.is_ascii_digit()).collect();
            digits_only.parse::<i64>().ok()
        };

        if let Some(rp) = amount_rp
            && rp > 0
        {
            let mut remaining = Vec::new();
            for (j, orig_tok) in text.split_whitespace().enumerate() {
                if j == idx || (consumed_next && j == idx + 1) {
                    continue;
                }
                if orig_tok.eq_ignore_ascii_case("rp") {
                    continue;
                }
                remaining.push(orig_tok);
            }
            return Some((rp, remaining.join(" ")));
        }
    }
    None
}

/// Parser lokal instan (0ms, tanpa internet) untuk kalimat transaksi bahasa Indonesia.
pub fn parse_natural_local(
    text: &str,
    accounts: &[Value],
    categories: &[Value],
    today: &str,
    default_akun_id: Option<i64>,
) -> Value {
    let trimmed = text.trim();
    let lower = trimmed.to_lowercase();

    let kind = if lower.contains("transfer") || lower.contains("pindah saldo") {
        "transfer"
    } else if ["gaji", "pemasukan", "terima", "bonus", " THR ", "cair", "dibayar"]
        .iter()
        .any(|w| lower.contains(&w.to_lowercase()))
    {
        "pemasukan"
    } else {
        "pengeluaran"
    };

    let (rupiah_val, rest_note) = extract_rupiah_from_text(trimmed).unwrap_or((0, trimmed.to_string()));

    // Cocokkan nama akun sumber & tujuan
    let mut matched_accounts: Vec<(usize, i64, String)> = Vec::new();
    for a in accounts {
        if let (Some(id), Some(nama)) = (a["id"].as_i64(), a["nama"].as_str()) {
            let n_low = nama.to_lowercase();
            if !n_low.is_empty()
                && let Some(pos) = lower.find(&n_low)
            {
                matched_accounts.push((pos, id, nama.to_string()));
            }
        }
    }
    matched_accounts.sort_by_key(|(pos, ..)| *pos);

    let akun_id = matched_accounts
        .first()
        .map(|(_, id, _)| *id)
        .or(default_akun_id)
        .or_else(|| accounts.first().and_then(|a| a["id"].as_i64()));
    let akun_tujuan_id = if kind == "transfer" && matched_accounts.len() >= 2 {
        Some(matched_accounts[1].1)
    } else {
        None
    };

    // Cocokkan kategori langsung atau lewat sinonim populer Indonesia
    let mut kategori_id: Option<i64> = None;
    if kind != "transfer" {
        for c in categories {
            if c["kind"].as_str() == Some(kind)
                && let (Some(id), Some(nama)) = (c["id"].as_i64(), c["nama"].as_str())
                && lower.contains(&nama.to_lowercase())
            {
                kategori_id = Some(id);
                break;
            }
        }
        if kategori_id.is_none() {
            let synonyms: &[(&str, &[&str])] = &[
                ("makan", &["kopi", "soto", "nasi", "ayam", "bakso", "mie", "sarapan", "siang", "malam", "jajan", "gofood", "grabfood", "resto", "warung", "minum", "teh", "roti"]),
                ("transport", &["bensin", "pertalite", "pertamax", "parkir", "tol", "ojol", "gojek", "grab", "krl", "mrt", "bus", "kereta", "taksi"]),
                ("rumah", &["listrik", "token", "air", "pdam", "wifi", "internet", "indihome", "kos", "sewa", "kontrakan", "sabun", "galon", "gas"]),
                ("hiburan", &["nonton", "bioskop", "game", "netflix", "spotify", "liburan", "nongkrong", "tiket"]),
                ("kesehatan", &["obat", "apotek", "dokter", "klinik", "vitamin", "rs", "rumah sakit"]),
                ("gaji", &["gaji", "upah", "bonus", "thr", "insentif"]),
            ];
            'outer: for (target_cat, words) in synonyms {
                if words.iter().any(|w| lower.contains(w)) {
                    for c in categories {
                        if c["kind"].as_str() == Some(kind)
                            && c["nama"]
                                .as_str()
                                .is_some_and(|n| n.to_lowercase().contains(target_cat))
                        {
                            kategori_id = Some(c["id"].as_i64().unwrap_or(0));
                            break 'outer;
                        }
                    }
                }
            }
        }
    }

    // Bersihkan kata penghubung akun ("pakai bca", "via gopay", "dari kas") dari catatan
    let mut clean_words: Vec<&str> = Vec::new();
    let raw_words: Vec<&str> = rest_note.split_whitespace().collect();
    let mut skip_next = false;
    for (i, &w) in raw_words.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let wl = w.to_lowercase();
        if matches!(wl.as_str(), "catat" | "tolong") && i == 0 {
            continue;
        }
        if matches!(wl.as_str(), "pakai" | "pake" | "via" | "lewat" | "dari" | "ke")
            && i + 1 < raw_words.len()
        {
            let next_l = raw_words[i + 1].to_lowercase();
            if matched_accounts
                .iter()
                .any(|(_, _, aname)| aname.to_lowercase() == next_l)
            {
                skip_next = true;
                continue;
            }
        }
        clean_words.push(w);
    }
    let final_note = clean_words.join(" ").trim().to_string();

    json!({
        "kind": kind,
        "jumlah_rupiah": rupiah_val,
        "jumlah_cents": rupiah_val.saturating_mul(100),
        "tanggal": today,
        "akun_id": akun_id,
        "akun_tujuan_id": akun_tujuan_id,
        "kategori_id": kategori_id,
        "catatan": if final_note.is_empty() { trimmed.to_string() } else { final_note },
        "source": "lokal",
    })
}

/// Parse kalimat natural: pakai AI bila sudah diatur, otomatis fallback ke parser lokal instan.
pub async fn parse_natural_smart(db: &SqlitePool, uid: i64, text: &str) -> AppResult<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad("Kalimat transaksi masih kosong."));
    }
    let today = today_wib();
    let accounts = ledger::user_accounts_json(db, uid).await?;
    let categories = ledger::user_categories_json(db, uid).await?;
    let def_acc = ledger::default_account_id(db, uid).await?;

    let local = parse_natural_local(trimmed, &accounts, &categories, &today, def_acc);
    let cfg = load_ai_config(db, uid).await;
    if !cfg.is_ready() {
        return Ok(local);
    }

    let prompt = format!(
        "Ubah kalimat transaksi keuangan Indonesia berikut menjadi objek JSON murni tanpa penjelasan.\n\
         Hari ini (WIB): {today}\n\
         Daftar akun user: {accounts:?}\n\
         Daftar kategori user: {categories:?}\n\
         Format JSON wajib: {{\"kind\":\"pengeluaran|pemasukan|transfer\",\"jumlah_rupiah\":integer,\"tanggal\":\"YYYY-MM-DD\",\"akun_id\":integer|null,\"akun_tujuan_id\":integer|null,\"kategori_id\":integer|null,\"catatan\":\"string singkat\"}}\n\
         Kalimat: {trimmed}"
    );
    let payload = json!({
        "model": cfg.model,
        "temperature": 0.1,
        "messages": [
            { "role": "system", "content": "Kamu ekstraktor transaksi keuangan Indonesia. Jawab HANYA JSON valid." },
            { "role": "user", "content": prompt }
        ]
    });

    if let Ok(raw) = call_openai_compatible(&cfg, &payload).await
        && let Ok(v) = serde_json::from_str::<Value>(strip_code_fence(&raw))
    {
        let rp = v["jumlah_rupiah"].as_i64().unwrap_or(local["jumlah_rupiah"].as_i64().unwrap_or(0));
        let kind = v["kind"]
            .as_str()
            .filter(|k| matches!(*k, "pengeluaran" | "pemasukan" | "transfer"))
            .unwrap_or_else(|| local["kind"].as_str().unwrap_or("pengeluaran"));
        let tgl = v["tanggal"]
            .as_str()
            .filter(|d| parse_ymd(d).is_some())
            .unwrap_or(&today);
        return Ok(json!({
            "kind": kind,
            "jumlah_rupiah": rp,
            "jumlah_cents": rp.saturating_mul(100),
            "tanggal": tgl,
            "akun_id": v["akun_id"].as_i64().or(local["akun_id"].as_i64()),
            "akun_tujuan_id": v["akun_tujuan_id"].as_i64().or(local["akun_tujuan_id"].as_i64()),
            "kategori_id": v["kategori_id"].as_i64().or(local["kategori_id"].as_i64()),
            "catatan": v["catatan"].as_str().unwrap_or_else(|| local["catatan"].as_str().unwrap_or(trimmed)),
            "source": "ai",
        }));
    }

    Ok(local)
}

/// Ekstrak nominal, tanggal, kategori, dan nama merchant dari foto struk via Vision LLM.
pub async fn scan_receipt(db: &SqlitePool, uid: i64, image_data_url: &str) -> AppResult<Value> {
    if !image_data_url.starts_with("data:image/") {
        return Err(AppError::bad("Format gambar struk tidak dikenali."));
    }
    if image_data_url.len() > 4_000_000 {
        return Err(AppError::bad("Ukuran gambar terlalu besar (maksimal ~3 MB)."));
    }
    let cfg = load_ai_config(db, uid).await;
    if !cfg.is_ready() {
        return Err(AppError::bad(
            "Untuk scan foto struk, atur dulu Endpoint & Model AI Vision (misal Gemini Flash / 9router) di halaman Pengaturan.",
        ));
    }

    let today = today_wib();
    let categories = ledger::user_categories_json(db, uid).await?;
    let def_acc = ledger::default_account_id(db, uid).await?;

    let prompt = format!(
        "Baca foto struk belanja ini dan kembalikan JSON murni tanpa teks tambahan.\n\
         Tanggal hari ini (jika tidak terbaca di struk): {today}\n\
         Daftar kategori pengeluaran user: {categories:?}\n\
         Format JSON wajib: {{\"jumlah_rupiah\":integer_total_akhir,\"tanggal\":\"YYYY-MM-DD\",\"kategori_id\":integer|null,\"catatan\":\"Nama Toko · item utama\"}}"
    );

    let payload = json!({
        "model": cfg.model,
        "temperature": 0.1,
        "messages": [
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": prompt },
                    { "type": "image_url", "image_url": { "url": image_data_url } }
                ]
            }
        ]
    });

    let raw = call_openai_compatible(&cfg, &payload).await?;
    let v: Value = serde_json::from_str(strip_code_fence(&raw))
        .map_err(|_| AppError::bad("Model AI belum mengembalikan pembacaan struk yang terbaca. Coba foto lebih jelas."))?;

    let rp = v["jumlah_rupiah"].as_i64().unwrap_or(0);
    if rp <= 0 {
        return Err(AppError::bad("Total nominal pada struk tidak terbaca."));
    }
    let tgl = v["tanggal"]
        .as_str()
        .filter(|d| parse_ymd(d).is_some())
        .unwrap_or(&today);

    Ok(json!({
        "kind": "pengeluaran",
        "jumlah_rupiah": rp,
        "jumlah_cents": rp.saturating_mul(100),
        "tanggal": tgl,
        "akun_id": def_acc,
        "kategori_id": v["kategori_id"].as_i64(),
        "catatan": v["catatan"].as_str().unwrap_or("Struk belanja"),
        "source": "vision",
    }))
}

/// Analis lokal bawaan ketika endpoint LLM belum disambungkan.
fn local_analyst_reply(question: &str, snap: &Value) -> String {
    let q = question.to_lowercase();
    let saldo = snap["saldo_rupiah"].as_str().unwrap_or("Rp 0");
    let masuk = snap["masuk_bulan_rupiah"].as_str().unwrap_or("Rp 0");
    let keluar = snap["keluar_bulan_rupiah"].as_str().unwrap_or("Rp 0");
    let aman_hari = snap["aman_hari_ini_rupiah"].as_str().unwrap_or("Rp 0");
    let skor = snap["skor_kesehatan"].as_i64().unwrap_or(0);
    let predikat = snap["predikat_kesehatan"].as_str().unwrap_or("-");
    let saran = snap["saran_kesehatan"].as_str().unwrap_or("");

    if q.contains("boros") || q.contains("kategori") || q.contains("terbesar") || q.contains("bocor") {
        if let Some(top) = snap["top_kategori"].as_array().filter(|a| !a.is_empty()) {
            let list: Vec<String> = top
                .iter()
                .take(3)
                .map(|k| format!("• {}: {}", k["nama"].as_str().unwrap_or("-"), k["rupiah"].as_str().unwrap_or("Rp 0")))
                .collect();
            return format!(
                "Pengeluaran terbesarmu bulan ini ada di:\n{}\nTotal keluar bulan ini {}. Batas aman jajan hari ini: {}.",
                list.join("\n"),
                keluar,
                aman_hari
            );
        }
        return format!("Belum ada pengeluaran berkategori yang tercatat bulan ini (total keluar: {keluar}).");
    }

    if q.contains("aman") || q.contains("jatah") || q.contains("hari ini") || q.contains("budget") {
        return format!(
            "Batas aman belanja hari ini adalah {aman_hari} ({} hari tersisa menuju tanggal gajian). Total keluar bulan berjalan: {keluar}.",
            snap["sisa_hari_gajian"].as_i64().unwrap_or(0)
        );
    }

    if q.contains("cicilan") || q.contains("utang") || q.contains("paylater") {
        return format!(
            "Total sisa kewajiban cicilanmu saat ini {}, dengan {} angsuran jatuh tempo dekat/lewat. Pastikan saldo akun ({saldo}) cukup sebelum tanggal jatuh tempo.",
            snap["sisa_utang_rupiah"].as_str().unwrap_or("Rp 0"),
            snap["jatuh_tempo_dekat"].as_i64().unwrap_or(0)
        );
    }

    format!(
        "Ringkasan kondisi keuanganmu saat ini:\n\
         • Total saldo akun: {saldo}\n\
         • Bulan ini: Masuk {masuk} · Keluar {keluar}\n\
         • Aman dibelanjakan hari ini: {aman_hari}\n\
         • Skor kesehatan: {skor}/100 ({predikat}) — {saran}\n\n\
         Tips: Ketik kalimat seperti \"catat kopi 25rb pakai bca\" untuk langsung membuat draf transaksi, atau sambungkan model LLM di Pengaturan untuk diskusi bebas."
    )
}

/// Jawab pertanyaan keuangan user + siapkan draf transaksi bila pesan meminta pencatatan.
pub async fn chat_with_kocek_ai(
    db: &SqlitePool,
    uid: i64,
    question: &str,
) -> AppResult<(String, Option<Value>, bool)> {
    let trimmed = question.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad("Pesan tidak boleh kosong."));
    }

    let lower = trimmed.to_lowercase();
    let wants_draft = lower.starts_with("catat ")
        || lower.starts_with("tambah ")
        || lower.starts_with("beli ")
        || lower.starts_with("bayar ");
    let mut maybe_draft: Option<Value> = None;
    if wants_draft {
        let d = parse_natural_smart(db, uid, trimmed).await?;
        if d["jumlah_cents"].as_i64().unwrap_or(0) > 0 {
            maybe_draft = Some(d);
        }
    }

    let bulan = current_month_wib();
    let ins = insights::compute_user_insights(db, uid).await?;
    let (masuk_bln, keluar_bln, _): (i64, i64, i64) =
        crate::routes::dashboard::month_totals(db, uid, &bulan).await?;
    let top_kat = crate::routes::dashboard::kategori(db, uid, &bulan).await?;
    let top_kat_fmt: Vec<Value> = top_kat
        .iter()
        .take(5)
        .map(|k| {
            json!({
                "nama": k["nama"],
                "rupiah": rupiah(k["jumlah_cents"].as_i64().unwrap_or(0)),
            })
        })
        .collect();
    let accounts = ledger::user_accounts_json(db, uid).await?;
    let gaji = get_setting_cents(db, uid, KEY_GAJI, 350_000_000).await;
    let (due_soon,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM installments WHERE user_id = ? AND paid_cents < jumlah_cents AND jatuh_tempo <= date('now', '+7 days')",
    )
    .bind(uid)
    .fetch_one(db)
    .await?;

    let snapshot = json!({
        "bulan": bulan,
        "patokan_gaji_rupiah": rupiah(gaji),
        "saldo_rupiah": rupiah(ins["kas_likuid_cents"].as_i64().unwrap_or(0)),
        "sisa_utang_rupiah": rupiah(ins["sisa_utang_cents"].as_i64().unwrap_or(0)),
        "kekayaan_bersih_rupiah": rupiah(ins["net_worth_cents"].as_i64().unwrap_or(0)),
        "masuk_bulan_rupiah": rupiah(masuk_bln),
        "keluar_bulan_rupiah": rupiah(keluar_bln),
        "aman_hari_ini_rupiah": rupiah(ins["sisa_hari_ini_cents"].as_i64().unwrap_or(0)),
        "sisa_hari_gajian": ins["days_left"],
        "skor_kesehatan": ins["health"]["total"],
        "predikat_kesehatan": ins["health"]["predikat"],
        "saran_kesehatan": ins["health"]["saran"],
        "jatuh_tempo_dekat": due_soon,
        "akun": accounts,
        "top_kategori": top_kat_fmt,
    });

    if let Some(ref d) = maybe_draft {
        let rp = rupiah(d["jumlah_cents"].as_i64().unwrap_or(0));
        let note = d["catatan"].as_str().unwrap_or("-");
        let kind = d["kind"].as_str().unwrap_or("pengeluaran");
        return Ok((
            format!("Siap, draf {kind} sebesar {rp} (\"{note}\") sudah saya siapkan di bawah. Ketuk Konfirmasi Simpan untuk membukukan ke akunmu."),
            maybe_draft,
            false,
        ));
    }

    let cfg = load_ai_config(db, uid).await;
    if cfg.is_ready() {
        let sys = format!(
            "Kamu adalah Kocek AI, asisten keuangan pribadi berbahasa Indonesia yang tajam, ringkas, ramah, dan jujur.\n\
             Gunakan data nyata buku kas pengguna berikut (jangan mengarang angka di luar data ini):\n{snapshot}"
        );
        let payload = json!({
            "model": cfg.model,
            "temperature": 0.3,
            "messages": [
                { "role": "system", "content": sys },
                { "role": "user", "content": trimmed }
            ]
        });
        if let Ok(reply) = call_openai_compatible(&cfg, &payload).await {
            return Ok((reply, None, true));
        }
    }

    Ok((local_analyst_reply(trimmed, &snapshot), None, false))
}

#[cfg(test)]
mod tests {
    use super::{extract_rupiah_from_text, parse_natural_local};
    use serde_json::json;

    #[test]
    fn extracts_indonesian_shorthand_amounts() {
        let (rp1, note1) = extract_rupiah_from_text("makan siang soto 35rb").unwrap();
        assert_eq!(rp1, 35_000);
        assert_eq!(note1, "makan siang soto");

        let (rp2, _) = extract_rupiah_from_text("gaji masuk 5,5jt").unwrap();
        assert_eq!(rp2, 5_500_000);

        let (rp3, _) = extract_rupiah_from_text("beli bensin 50 ribu").unwrap();
        assert_eq!(rp3, 50_000);

        let (rp4, _) = extract_rupiah_from_text("kopi Rp 28.500").unwrap();
        assert_eq!(rp4, 28_500);
    }

    #[test]
    fn local_parser_matches_account_category_and_transfer() {
        let accs = vec![
            json!({ "id": 1, "nama": "BCA" }),
            json!({ "id": 2, "nama": "GoPay" }),
        ];
        let cats = vec![
            json!({ "id": 10, "nama": "Makan", "kind": "pengeluaran" }),
            json!({ "id": 11, "nama": "Transport", "kind": "pengeluaran" }),
            json!({ "id": 12, "nama": "Gaji", "kind": "pemasukan" }),
        ];

        let d1 = parse_natural_local("beli kopi 25rb pakai gopay", &accs, &cats, "2026-12-01", Some(1));
        assert_eq!(d1["kind"], "pengeluaran");
        assert_eq!(d1["jumlah_cents"], 2_500_000);
        assert_eq!(d1["akun_id"], 2);
        assert_eq!(d1["kategori_id"], 10);
        assert_eq!(d1["catatan"], "beli kopi");

        let d2 = parse_natural_local("transfer 200rb dari bca ke gopay", &accs, &cats, "2026-12-01", Some(1));
        assert_eq!(d2["kind"], "transfer");
        assert_eq!(d2["akun_id"], 1);
        assert_eq!(d2["akun_tujuan_id"], 2);
    }
}
