//! Layanan AI OpenAI-compatible (Sumopod, 9router, OpenRouter, Gemini, OpenAI, Ollama)
//! dilengkapi parser lokal 0ms untuk transaksi & cicilan Indonesia serta analis keuangan lokal.

use crate::db::{get_setting_cents, get_setting_str};
use crate::error::{AppError, AppResult};
use crate::routes::settings::{KEY_AI_KEY, KEY_AI_MODEL, KEY_AI_URL, KEY_GAJI};
use crate::services::{insights, ledger};
use crate::time::{add_months_clamped, current_month_wib, now_wib, parse_ymd, today_wib};
use crate::views::rupiah;
use chrono::{Datelike, Duration, NaiveDate};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

type ReasoningMap = HashMap<(String, String), Option<&'static str>>;
type AudioModelMap = HashMap<(String, String), String>;

static REASONING_MODE_CACHE: OnceLock<RwLock<ReasoningMap>> = OnceLock::new();
static AUDIO_MODEL_CACHE: OnceLock<RwLock<AudioModelMap>> = OnceLock::new();

fn reasoning_cache() -> &'static RwLock<ReasoningMap> {
    REASONING_MODE_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn audio_model_cache() -> &'static RwLock<AudioModelMap> {
    AUDIO_MODEL_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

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

async fn curl_post_json(
    cfg: &AiConfig,
    payload: &Value,
    max_secs: u64,
) -> AppResult<(u16, Vec<u8>)> {
    let endpoint = format!("{}/chat/completions", cfg.base_url);
    let body_bytes = serde_json::to_vec(payload).map_err(|e| AppError::internal(e.to_string()))?;
    let temp = write_temp_payload(&body_bytes).await?;

    let mut curl_cfg = format!(
        "url = \"{}\"\nheader = \"Content-Type: application/json\"\n",
        endpoint.replace(['"', '\r', '\n'], "")
    );
    if !cfg.api_key.is_empty() {
        curl_cfg.push_str(&format!(
            "header = \"Authorization: Bearer {}\"\n",
            cfg.api_key.replace(['"', '\r', '\n'], "")
        ));
    }

    let mut child = Command::new("curl")
        .arg("-sS")
        .arg("--compressed")
        .arg("--connect-timeout")
        .arg("8")
        .arg("--max-time")
        .arg(max_secs.to_string())
        .arg("-w")
        .arg("\n%{http_code}")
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
        let first_line = err_txt.lines().next().unwrap_or("koneksi ditolak");
        tracing::warn!(endpoint = %endpoint, err = %first_line, "kocek ai curl gagal");
        return Err(AppError::bad(format!(
            "Gagal menghubungi server AI ({first_line}). Pastikan Base URL & layanan aktif."
        )));
    }

    let stdout = out.stdout;
    let split_idx = stdout.iter().rposition(|&b| b == b'\n');
    let (body, code_bytes) = match split_idx {
        Some(pos) => (&stdout[..pos], &stdout[pos + 1..]),
        None => (&stdout[..], &b"0"[..]),
    };
    let status = std::str::from_utf8(code_bytes)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, body.to_vec()))
}

fn extract_message_text(parsed: &Value) -> Option<String> {
    let content = &parsed["choices"][0]["message"]["content"];
    if let Some(s) = content.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    } else if let Some(arr) = content.as_array() {
        let joined: String = arr
            .iter()
            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("");
        let t = joined.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    None
}

async fn curl_get_json(cfg: &AiConfig, path: &str, max_secs: u64) -> AppResult<(u16, Vec<u8>)> {
    let endpoint = format!("{}{}", cfg.base_url, path);
    let mut curl_cfg = format!("url = \"{}\"\n", endpoint.replace(['"', '\r', '\n'], ""));
    if !cfg.api_key.is_empty() {
        curl_cfg.push_str(&format!(
            "header = \"Authorization: Bearer {}\"\n",
            cfg.api_key.replace(['"', '\r', '\n'], "")
        ));
    }
    let mut child = Command::new("curl")
        .arg("-sS")
        .arg("--compressed")
        .arg("--connect-timeout")
        .arg("5")
        .arg("--max-time")
        .arg(max_secs.to_string())
        .arg("-w")
        .arg("\n%{http_code}")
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
        return Err(AppError::bad("Gagal membaca daftar model endpoint AI."));
    }
    let stdout = out.stdout;
    let split_idx = stdout.iter().rposition(|&b| b == b'\n');
    let (body, code_bytes) = match split_idx {
        Some(pos) => (&stdout[..pos], &stdout[pos + 1..]),
        None => (&stdout[..], &b"0"[..]),
    };
    let status = std::str::from_utf8(code_bytes)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, body.to_vec()))
}

fn apply_reasoning_mode(payload: &Value, mode: Option<&'static str>) -> Value {
    let mut req = payload.clone();
    if let Some(obj) = req.as_object_mut() {
        match mode {
            Some(m) => {
                obj.insert("reasoning_effort".into(), json!(m));
            }
            None => {
                obj.remove("reasoning_effort");
            }
        }
    }
    req
}

/// Panggil endpoint `/chat/completions` OpenAI-compatible menggunakan `curl -K -`
/// sehingga API key tidak pernah muncul di daftar argumen proses OS.
/// Otomatis memilih `reasoning_effort` tercepat yang didukung model (`"none"` -> `"low"` -> tanpa field)
/// lalu men-cache mode per `(base_url, model)` agar request berikutnya langsung cepat tanpa retry.
pub async fn call_openai_compatible_with_timeout(
    cfg: &AiConfig,
    payload: &Value,
    max_secs: u64,
) -> AppResult<String> {
    if !cfg.is_ready() {
        return Err(AppError::bad(
            "Endpoint & Model AI belum diatur di halaman Pengaturan.",
        ));
    }

    let model_name = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(&cfg.model)
        .to_string();
    let cache_key = (cfg.base_url.clone(), model_name.clone());
    let has_explicit_effort = payload
        .as_object()
        .is_some_and(|o| o.contains_key("reasoning_effort"));

    let candidates: Vec<Option<&'static str>> = if has_explicit_effort {
        vec![None]
    } else if let Some(cached) = reasoning_cache()
        .read()
        .ok()
        .and_then(|m| m.get(&cache_key).copied())
    {
        vec![cached]
    } else {
        vec![Some("none"), Some("low"), None]
    };

    let mut status = 0u16;
    let mut body = Vec::new();

    for (idx, mode) in candidates.iter().enumerate() {
        let req = if has_explicit_effort {
            payload.clone()
        } else {
            apply_reasoning_mode(payload, *mode)
        };
        let (st, b) = curl_post_json(cfg, &req, max_secs).await?;
        status = st;
        body = b;

        if matches!(status, 400 | 422) && idx + 1 < candidates.len() {
            continue;
        }
        if (200..300).contains(&status)
            && !has_explicit_effort
            && let Ok(mut guard) = reasoning_cache().write()
        {
            guard.insert(cache_key, *mode);
        }
        break;
    }

    let parsed: Value = serde_json::from_slice(&body).map_err(|_| {
        tracing::warn!(status, model = %model_name, "respons endpoint AI bukan JSON valid");
        AppError::bad(format!(
            "Endpoint AI merespons HTTP {status} (bukan JSON valid). Periksa Base URL di Pengaturan."
        ))
    })?;

    if let Some(err_msg) = parsed
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(|v| v.as_str())
    {
        tracing::warn!(status, model = %model_name, err = %err_msg, "endpoint AI menolak permintaan");
        return Err(AppError::bad(format!("Endpoint AI menolak permintaan: {err_msg}")));
    }

    if status >= 400 {
        tracing::warn!(status, model = %model_name, "endpoint AI mengembalikan HTTP error");
        return Err(AppError::bad(format!(
            "Endpoint AI mengembalikan status HTTP {status}."
        )));
    }

    extract_message_text(&parsed).ok_or_else(|| {
        let finish = parsed["choices"][0]["finish_reason"]
            .as_str()
            .unwrap_or("unknown");
        tracing::warn!(model = %model_name, finish, "respons AI kosong");
        AppError::bad("Respons AI kosong atau terpotong sebelum selesai menjawab.")
    })
}

pub async fn call_openai_compatible(cfg: &AiConfig, payload: &Value) -> AppResult<String> {
    call_openai_compatible_with_timeout(cfg, payload, 25).await
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.strip_prefix("json").unwrap_or(rest).trim_start();
        if let Some(end) = rest.rfind("```") {
            let inner = rest[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    if t.starts_with('{') && t.ends_with('}') {
        return Some(t);
    }
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    (end > start).then_some(&t[start..=end])
}

fn month_from_id(word: &str) -> Option<u32> {
    match word {
        "jan" | "januari" | "january" => Some(1),
        "feb" | "februari" | "february" | "peb" => Some(2),
        "mar" | "maret" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "mei" | "may" => Some(5),
        "jun" | "juni" | "june" => Some(6),
        "jul" | "juli" | "july" => Some(7),
        "agu" | "ags" | "agustus" | "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "okt" | "oktober" | "oct" | "october" => Some(10),
        "nov" | "november" | "nop" => Some(11),
        "des" | "desember" | "dec" | "december" => Some(12),
        _ => None,
    }
}

fn infer_year_for_month(today_date: NaiveDate, month: u32) -> i32 {
    let ty = today_date.year();
    let tm = today_date.month() as i32;
    let m = month as i32;
    if m + 6 < tm {
        ty + 1
    } else if m > tm + 6 {
        ty - 1
    } else {
        ty
    }
}

fn clean_alpha(s: &str) -> String {
    s.trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_lowercase()
}

/// Ekstrak tanggal Indonesia dari teks:
/// mendukung `12 des`, `tanggal 12 desember 2026`, `tgl 5 jan`, `jatuh tempo 12 des`,
/// `kemarin`, `hari ini`, `besok`, `lusa`, `2026-12-12`, `12/12`, `12/12/2026`.
/// Mengembalikan `(YYYY-MM-DD, is_due_date, sisa_teks_tanpa_tanggal)`.
pub fn extract_date_from_text(text: &str, today: &str) -> Option<(String, bool, String)> {
    let today_date = parse_ymd(today)?;
    let orig: Vec<&str> = text.split_whitespace().collect();
    if orig.is_empty() {
        return None;
    }
    let low: Vec<String> = orig.iter().map(|t| clean_alpha(t)).collect();

    let mut matched: Option<(usize, usize, NaiveDate)> = None;

    for i in 0..orig.len() {
        let tok_raw = orig[i].trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '/');
        let w = low[i].as_str();

        // 1. YYYY-MM-DD
        if tok_raw.len() == 10
            && let Some(d) = parse_ymd(tok_raw)
        {
            matched = Some((i, i + 1, d));
            break;
        }

        // 2. DD/MM(/YYYY) atau DD-MM-YYYY
        let sep = if tok_raw.contains('/') {
            Some('/')
        } else if tok_raw.contains('-') {
            Some('-')
        } else {
            None
        };
        if let Some(ch) = sep {
            let parts: Vec<&str> = tok_raw.split(ch).collect();
            if parts.len() == 3
                && let (Ok(d), Ok(m), Ok(y)) = (
                    parts[0].parse::<u32>(),
                    parts[1].parse::<u32>(),
                    parts[2].parse::<i32>(),
                )
                && (2000..=2100).contains(&y)
                && let Some(dt) = NaiveDate::from_ymd_opt(y, m, d)
            {
                matched = Some((i, i + 1, dt));
                break;
            }
            if parts.len() == 2
                && ch == '/'
                && let (Ok(d), Ok(m)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>())
                && (1..=31).contains(&d)
                && (1..=12).contains(&m)
            {
                let y = infer_year_for_month(today_date, m);
                if let Some(dt) = NaiveDate::from_ymd_opt(y, m, d) {
                    matched = Some((i, i + 1, dt));
                    break;
                }
            }
        }

        // 3. Kata relatif: hari ini, kemarin, besok, lusa
        if w == "hari" && i + 1 < low.len() && low[i + 1] == "ini" {
            matched = Some((i, i + 2, today_date));
            break;
        }
        if matches!(w, "kemarin" | "kmrn") {
            matched = Some((i, i + 1, today_date - Duration::days(1)));
            break;
        }
        if w == "besok" {
            matched = Some((i, i + 1, today_date + Duration::days(1)));
            break;
        }
        if w == "lusa" {
            matched = Some((i, i + 1, today_date + Duration::days(2)));
            break;
        }

        // 4. "<hari> <nama_bulan> [<tahun>]"
        if let Ok(day) = w.parse::<u32>()
            && (1..=31).contains(&day)
            && i + 1 < low.len()
            && let Some(month) = month_from_id(&low[i + 1])
        {
            let mut end = i + 2;
            let year = if end < low.len()
                && let Ok(y) = low[end].parse::<i32>()
                && (2000..=2100).contains(&y)
            {
                end += 1;
                y
            } else {
                infer_year_for_month(today_date, month)
            };
            if let Some(dt) = NaiveDate::from_ymd_opt(year, month, day) {
                matched = Some((i, end, dt));
                break;
            }
        }

        // 5. "tanggal/tgl/jt <hari>" tanpa nama bulan
        if matches!(w, "tanggal" | "tgl" | "jt")
            && i + 1 < low.len()
            && let Ok(day) = low[i + 1].parse::<u32>()
            && (1..=31).contains(&day)
        {
            let next_is_unit_or_month = i + 2 < low.len()
                && (month_from_id(&low[i + 2]).is_some()
                    || matches!(
                        low[i + 2].as_str(),
                        "rb" | "ribu" | "k" | "jt" | "juta" | "bulan" | "bln" | "kali" | "x"
                    ));
            if !next_is_unit_or_month {
                let y = today_date.year();
                let m = today_date.month();
                let dt = NaiveDate::from_ymd_opt(y, m, day).or_else(|| {
                    // Clamp ke akhir bulan berjalan jika tanggal mis. 31 di bulan 30 hari
                    let first = format!("{y:04}-{m:02}-01");
                    parse_ymd(&add_months_clamped(&first, 1)).map(|n| n - Duration::days(1))
                });
                if let Some(dt) = dt {
                    matched = Some((i + 1, i + 2, dt));
                    break;
                }
            }
        }
    }

    let (mut start, end, dt) = matched?;
    let mut is_due_date = false;

    // Tarik kata pengantar tanggal di depan match ("mulai", "tanggal", "tgl", "jatuh tempo", "jt", "pada", "per")
    loop {
        if start >= 2 && low[start - 2] == "jatuh" && low[start - 1] == "tempo" {
            start -= 2;
            is_due_date = true;
            continue;
        }
        if start >= 1 {
            match low[start - 1].as_str() {
                "jt" | "due" => {
                    start -= 1;
                    is_due_date = true;
                    continue;
                }
                "tanggal" | "tgl" | "mulai" | "pada" | "per" => {
                    start -= 1;
                    continue;
                }
                _ => {}
            }
        }
        break;
    }

    let remaining: Vec<&str> = orig
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx < start || *idx >= end)
        .map(|(_, tok)| *tok)
        .collect();

    Some((dt.format("%Y-%m-%d").to_string(), is_due_date, remaining.join(" ")))
}

/// Parse satu token nominal rupiah, mis. "68613", "68.613", "45rb", "1,5jt", "200k".
fn parse_rupiah_atom(tok: &str, next_tok: Option<&str>) -> Option<(i64, bool)> {
    let clean = tok
        .to_lowercase()
        .trim_start_matches("rp")
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ',' && c != '.')
        .to_string();
    if clean.is_empty() || !clean.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }

    let split_pos = clean
        .find(|c: char| !c.is_ascii_digit() && c != ',' && c != '.')
        .unwrap_or(clean.len());
    let num_part = &clean[..split_pos];
    let mut unit = &clean[split_pos..];
    let mut consumed_next = false;

    if unit.is_empty()
        && let Some(nxt) = next_tok
    {
        let next_clean = nxt.to_lowercase();
        let next_clean = next_clean.trim_matches(|c: char| !c.is_ascii_alphabetic());
        if matches!(next_clean, "rb" | "ribu" | "k" | "jt" | "juta") {
            unit = match next_clean {
                "rb" => "rb",
                "ribu" => "ribu",
                "k" => "k",
                "jt" => "jt",
                "juta" => "juta",
                _ => "",
            };
            consumed_next = true;
        }
    }

    let multiplier: f64 = match unit {
        "rb" | "ribu" | "k" => 1_000.0,
        "jt" | "juta" => 1_000_000.0,
        "" => 1.0,
        _ => return None,
    };

    let amount_rp = if multiplier > 1.0 {
        let normalized = num_part.replace(',', ".");
        normalized
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * multiplier).round() as i64)
    } else {
        let digits_only: String = num_part.chars().filter(|c| c.is_ascii_digit()).collect();
        digits_only.parse::<i64>().ok()
    };

    amount_rp.filter(|&rp| rp > 0).map(|rp| (rp, consumed_next))
}

/// Ekstrak nominal Rupiah dari teks bahasa Indonesia sehari-hari:
/// mendukung "45rb", "45k", "45 ribu", "1,5jt", "1.5 juta", "45.000", "45000", "Rp25.000".
pub fn extract_rupiah_from_text(text: &str) -> Option<(i64, String)> {
    let orig_tokens: Vec<&str> = text.split_whitespace().collect();

    for (idx, &tok) in orig_tokens.iter().enumerate() {
        let next_tok = orig_tokens.get(idx + 1).copied();
        if let Some((rp, consumed_next)) = parse_rupiah_atom(tok, next_tok) {
            let mut remaining = Vec::new();
            for (j, orig_tok) in orig_tokens.iter().enumerate() {
                if j == idx || (consumed_next && j == idx + 1) {
                    continue;
                }
                if orig_tok.eq_ignore_ascii_case("rp") || orig_tok.eq_ignore_ascii_case("rp.") {
                    continue;
                }
                remaining.push(*orig_tok);
            }
            return Some((rp, remaining.join(" ")));
        }
    }
    None
}

fn is_question_text(lower: &str) -> bool {
    let trimmed = lower.trim();
    if trimmed.ends_with('?') {
        return true;
    }
    let prefixes = [
        "berapa ",
        "apa ",
        "apakah ",
        "kenapa ",
        "mengapa ",
        "bagaimana ",
        "gimana ",
        "evaluasi ",
        "analisa ",
        "analisis ",
        "cek ",
        "ringkasan ",
        "rekap ",
        "saran ",
        "tips ",
        "bandingkan ",
        "prediksi ",
        "kapan ",
        "mana ",
        "siapa ",
        "bulan ini ",
        "minggu ini ",
        "hari ini ",
    ];
    prefixes.iter().any(|p| trimmed.starts_with(p))
}

fn split_mul_token(tok: &str) -> Option<(&str, &str)> {
    for sep in ['x', 'X', '×', '*'] {
        if let Some(pos) = tok.find(sep) {
            let left = &tok[..pos];
            let right = &tok[pos + sep.len_utf8()..];
            if !left.is_empty()
                && !right.is_empty()
                && left.chars().next().is_some_and(|c| c.is_ascii_digit() || c == 'r' || c == 'R')
                && right.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                return Some((left, right));
            }
        }
    }
    None
}

fn pick_per_bulan_and_tenor(a: i64, b: i64) -> Option<(i64, i64)> {
    if (1..=600).contains(&b) && a >= 500 && a > b {
        Some((a, b))
    } else if (1..=600).contains(&a) && b >= 500 && b > a {
        Some((b, a))
    } else {
        None
    }
}

fn prettify_loan_name(raw: &str, existing_names: &[String]) -> String {
    let cleaned = raw.trim().trim_matches(|c: char| matches!(c, '-' | ':' | ',' | '.'));
    if cleaned.is_empty() {
        return "Cicilan".to_string();
    }
    let c_low = cleaned.to_lowercase();
    if let Some(existing) = existing_names.iter().find(|n| n.to_lowercase() == c_low) {
        return existing.clone();
    }
    let words: Vec<String> = cleaned
        .split_whitespace()
        .map(|w| match w.to_lowercase().as_str() {
            "tiktokpaylater" => "TikTokPaylater".to_string(),
            "spaylater" => "SPayLater".to_string(),
            "spinjam" => "SPinjam".to_string(),
            "gopaylater" => "GoPayLater".to_string(),
            "gopaypinjam" => "GoPayPinjam".to_string(),
            "kredivo" => "Kredivo".to_string(),
            "akulaku" => "Akulaku".to_string(),
            "indodana" => "Indodana".to_string(),
            "atome" => "Atome".to_string(),
            "homecredit" => "HomeCredit".to_string(),
            "paylater" => "PayLater".to_string(),
            "tiktok" => "TikTok".to_string(),
            "shopee" => "Shopee".to_string(),
            "gopay" => "GoPay".to_string(),
            "ovo" => "OVO".to_string(),
            "bca" => "BCA".to_string(),
            "bri" => "BRI".to_string(),
            "bni" => "BNI".to_string(),
            _ => {
                let mut ch = w.chars();
                match ch.next() {
                    Some(first) if first.is_ascii_lowercase() => {
                        format!("{}{}", first.to_ascii_uppercase(), ch.as_str())
                    }
                    _ => w.to_string(),
                }
            }
        })
        .collect();
    words.join(" ").chars().take(100).collect()
}

fn clean_loan_name_tokens(tokens: &[&str]) -> String {
    let mut out: Vec<&str> = Vec::new();
    for (idx, &t) in tokens.iter().enumerate() {
        let wl = clean_alpha(t);
        if wl.is_empty() {
            continue;
        }
        if matches!(
            wl.as_str(),
            "tolong"
                | "bantu"
                | "dong"
                | "ya"
                | "tambah"
                | "tambahin"
                | "tambahkan"
                | "catat"
                | "catatin"
                | "masukin"
                | "masukkan"
                | "input"
                | "buat"
                | "buatin"
                | "buatkan"
                | "bikin"
                | "bikinin"
                | "cicilan"
                | "cicil"
                | "nyicil"
                | "angsuran"
                | "pinjaman"
                | "kredit"
                | "tenor"
                | "selama"
                | "per"
                | "bulan"
                | "bln"
                | "sebulan"
                | "tiap"
                | "total"
                | "pokok"
                | "sebesar"
                | "senilai"
                | "rp"
                | "baru"
                | "pakai"
                | "pake"
                | "via"
                | "lewat"
                | "di"
                | "untuk"
        ) {
            continue;
        }
        if idx == 0 && matches!(wl.as_str(), "aku" | "saya" | "gue" | "gw") {
            continue;
        }
        out.push(t);
    }
    out.join(" ")
}

fn build_loan_draft(
    nama: String,
    pokok_rp: i64,
    tenor: i64,
    tanggal_mulai: String,
    catatan_extra: Option<String>,
    source: &str,
) -> Value {
    let pokok_cents = pokok_rp.saturating_mul(100);
    let per_bulan_cents = pokok_cents / tenor.max(1);
    let per_bulan_rp = (per_bulan_cents + 50) / 100;
    let jt1 = add_months_clamped(&tanggal_mulai, 1);
    let jt_last = add_months_clamped(&tanggal_mulai, tenor as i32);
    let catatan = catatan_extra
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{tenor}x {}", rupiah(per_bulan_cents)));
    json!({
        "draft_type": "loan",
        "nama": nama,
        "pokok_rupiah": pokok_rp,
        "pokok_cents": pokok_cents,
        "per_bulan_rupiah": per_bulan_rp,
        "per_bulan_cents": per_bulan_cents,
        "tenor": tenor,
        "tanggal_mulai": tanggal_mulai,
        "jatuh_tempo_pertama": jt1,
        "jatuh_tempo_terakhir": jt_last,
        "catatan": catatan,
        "akun_id": Value::Null,
        "source": source,
    })
}

/// Parser lokal 0ms untuk perintah tambah cicilan/paylater bahasa Indonesia, misal:
/// - "tambahin cicilan 68613x6 tanggal 12 des tiktokpaylater"
/// - "cicilan spaylater 150rb x 3 jatuh tempo 5 jan sepatu"
/// - "buat cicilan laptop 6jt tenor 6 bulan mulai 1 des"
pub fn parse_loan_local(text: &str, today: &str, existing_names: &[String]) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if is_question_text(&lower) {
        return None;
    }

    let loan_cues = [
        "cicilan",
        "cicil",
        "nyicil",
        "angsuran",
        "paylater",
        "spaylater",
        "tiktokpaylater",
        "gopaylater",
        "gopaypinjam",
        "spinjam",
        "kredivo",
        "akulaku",
        "pinjaman",
        "kredit",
        "tenor",
    ];
    let has_loan_cue = loan_cues.iter().any(|c| lower.contains(c));
    let has_mul_pattern = trimmed.split_whitespace().any(|t| split_mul_token(t).is_some())
        || lower.contains(" x ")
        || lower.contains(" × ");

    // Hindari menangkap kalimat "bayar cicilan ..." tanpa pola pembuatan cicilan baru
    let is_pay_only = (lower.starts_with("bayar ") || lower.starts_with("lunasin "))
        && !has_mul_pattern
        && !lower.contains("tenor");
    if is_pay_only || (!has_loan_cue && !has_mul_pattern) {
        return None;
    }

    // 1. Ekstrak tanggal lebih dulu agar "tanggal 12 des" tidak terbaca sebagai nominal Rp 12
    let (tanggal_mulai, work) = match extract_date_from_text(trimmed, today) {
        Some((ymd, is_due, rest)) => {
            let start = if is_due {
                add_months_clamped(&ymd, -1)
            } else {
                ymd
            };
            (start, rest)
        }
        None => (today.to_string(), trimmed.to_string()),
    };

    let tokens: Vec<&str> = work.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    // 2A. Cari pola perkalian: "68613x6", "68.613 x 6", "150rb x 6", "6 x 68613", "68613 kali 6"
    let mut mul_match: Option<(i64, i64, usize, usize)> = None;
    for i in 0..tokens.len() {
        // Bentuk 1 token: "68613x6", "150rbx3", "6x68613"
        if let Some((l_str, r_str)) = split_mul_token(tokens[i])
            && let (Some((a, _)), Some((b, _))) =
                (parse_rupiah_atom(l_str, None), parse_rupiah_atom(r_str, None))
            && let Some((per_bulan, tenor)) = pick_per_bulan_and_tenor(a, b)
        {
            mul_match = Some((per_bulan, tenor, i, i + 1));
            break;
        }

        // Bentuk multi-token: "<A> [unit] x|×|*|kali <B> [unit]"
        if let Some((a, a_next)) = parse_rupiah_atom(tokens[i], tokens.get(i + 1).copied()) {
            let op_idx = i + 1 + usize::from(a_next);
            if op_idx + 1 < tokens.len() {
                let op = tokens[op_idx].to_lowercase();
                if matches!(op.as_str(), "x" | "×" | "*" | "kali")
                    && let Some((b, b_next)) =
                        parse_rupiah_atom(tokens[op_idx + 1], tokens.get(op_idx + 2).copied())
                    && let Some((per_bulan, tenor)) = pick_per_bulan_and_tenor(a, b)
                {
                    let end = op_idx + 2 + usize::from(b_next);
                    mul_match = Some((per_bulan, tenor, i, end));
                    break;
                }
            }
        }
    }

    if let Some((per_bulan, tenor, start, end)) = mul_match {
        let pokok = per_bulan.checked_mul(tenor)?;
        let rem: Vec<&str> = tokens
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx < start || *idx >= end)
            .map(|(_, t)| *t)
            .collect();
        let nama = prettify_loan_name(&clean_loan_name_tokens(&rem), existing_names);
        return Some(build_loan_draft(nama, pokok, tenor, tanggal_mulai, None, "lokal"));
    }

    // 2B. Tanpa perkalian eksplisit: cari tenor ("tenor 6", "6 bulan", "6 bln", "6x", "6 kali") + nominal
    let low_tokens: Vec<String> = tokens.iter().map(|t| clean_alpha(t)).collect();
    let mut tenor_match: Option<(i64, usize, usize)> = None;
    for i in 0..tokens.len() {
        let wl = low_tokens[i].as_str();
        if wl == "tenor"
            && i + 1 < tokens.len()
            && let Ok(n) = low_tokens[i + 1].trim_end_matches('x').parse::<i64>()
            && (1..=600).contains(&n)
        {
            let mut end = i + 2;
            if end < tokens.len() && matches!(low_tokens[end].as_str(), "bulan" | "bln" | "kali" | "x") {
                end += 1;
            }
            tenor_match = Some((n, i, end));
            break;
        }
        if let Some(num_s) = wl.strip_suffix('x').or_else(|| wl.strip_suffix('×'))
            && let Ok(n) = num_s.parse::<i64>()
            && (1..=600).contains(&n)
        {
            tenor_match = Some((n, i, i + 1));
            break;
        }
        if let Ok(n) = wl.parse::<i64>()
            && (1..=600).contains(&n)
            && i + 1 < tokens.len()
            && matches!(low_tokens[i + 1].as_str(), "bulan" | "bln" | "kali")
        {
            tenor_match = Some((n, i, i + 2));
            break;
        }
    }

    let (tenor, t_start, t_end) = tenor_match?;
    let without_tenor: Vec<&str> = tokens
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx < t_start || *idx >= t_end)
        .map(|(_, t)| *t)
        .collect();
    let (amount_rp, rem_str) = extract_rupiah_from_text(&without_tenor.join(" "))?;

    let is_per_month = lower.contains("per bulan")
        || lower.contains("/bulan")
        || lower.contains("/bln")
        || lower.contains("perbulan")
        || lower.contains("sebulan")
        || lower.contains("tiap bulan");
    let pokok = if is_per_month {
        amount_rp.checked_mul(tenor)?
    } else {
        amount_rp
    };

    let rem_tokens: Vec<&str> = rem_str.split_whitespace().collect();
    let nama = prettify_loan_name(&clean_loan_name_tokens(&rem_tokens), existing_names);
    Some(build_loan_draft(nama, pokok, tenor, tanggal_mulai, None, "lokal"))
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
    } else if ["gaji", "pemasukan", "terima", "bonus", " thr ", "cair", "dibayar"]
        .iter()
        .any(|w| lower.contains(w))
    {
        "pemasukan"
    } else {
        "pengeluaran"
    };

    // Ekstrak tanggal dulu agar angka tanggal ("12 des") tidak salah diambil sebagai nominal Rp 12
    let (tanggal, text_without_date) = match extract_date_from_text(trimmed, today) {
        Some((ymd, _, rest)) if !rest.trim().is_empty() => (ymd, rest),
        _ => (today.to_string(), trimmed.to_string()),
    };

    let (rupiah_val, rest_note) =
        extract_rupiah_from_text(&text_without_date).unwrap_or((0, text_without_date));

    // Cocokkan nama akun sumber & tujuan (prioritaskan nama lebih panjang pada posisi sama, mis. "BCA 2" > "BCA")
    let mut matched_accounts: Vec<(usize, usize, i64, String)> = Vec::new();
    for a in accounts {
        if let (Some(id), Some(nama)) = (a["id"].as_i64(), a["nama"].as_str()) {
            let n_low = nama.to_lowercase();
            if !n_low.is_empty()
                && let Some(pos) = lower.find(&n_low)
            {
                matched_accounts.push((pos, n_low.len(), id, nama.to_string()));
            }
        }
    }
    matched_accounts.sort_by_key(|(pos, len, ..)| (*pos, Reverse(*len)));
    // Hapus overlap (mis. "BCA" di posisi yang sama dengan "BCA 2")
    let mut dedup_accounts: Vec<(usize, i64, String)> = Vec::new();
    let mut occupied_end = 0usize;
    for (pos, len, id, nama) in matched_accounts {
        if pos < occupied_end {
            continue;
        }
        occupied_end = pos + len;
        dedup_accounts.push((pos, id, nama));
    }

    let akun_id = dedup_accounts
        .first()
        .map(|(_, id, _)| *id)
        .or(default_akun_id)
        .or_else(|| accounts.first().and_then(|a| a["id"].as_i64()));
    let akun_tujuan_id = if kind == "transfer" && dedup_accounts.len() >= 2 {
        Some(dedup_accounts[1].1)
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
                ("makan", &["kopi", "soto", "nasi", "ayam", "bakso", "mie", "sarapan", "siang", "malam", "jajan", "gofood", "grabfood", "resto", "warung", "minum", "teh", "roti", "snack"]),
                ("transport", &["bensin", "pertalite", "pertamax", "parkir", "tol", "ojol", "gojek", "grab", "krl", "mrt", "bus", "kereta", "taksi", "servis", "oli"]),
                ("rumah", &["listrik", "token", "air", "pdam", "wifi", "internet", "indihome", "kos", "sewa", "kontrakan", "sabun", "galon", "gas", "pulsa", "kuota", "paket data"]),
                ("belanja", &["indomaret", "alfamart", "shopee", "tokopedia", "lazada", "supermarket", "baju", "sepatu", "celana"]),
                ("hiburan", &["nonton", "bioskop", "game", "netflix", "spotify", "liburan", "nongkrong", "tiket"]),
                ("kesehatan", &["obat", "apotek", "dokter", "klinik", "vitamin", "rs", "rumah sakit", "bpjs"]),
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

    // Bersihkan kata perintah & penghubung akun ("pakai bca", "via gopay", "dari kas") dari catatan
    let mut clean_words: Vec<&str> = Vec::new();
    let raw_words: Vec<&str> = rest_note.split_whitespace().collect();
    let mut skip_next = false;
    for (i, &w) in raw_words.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let wl = w.to_lowercase();
        if matches!(
            wl.as_str(),
            "catat" | "catatin" | "tolong" | "tambah" | "tambahin" | "tambahkan" | "masukin" | "input"
        ) && i <= 1
        {
            continue;
        }
        if matches!(wl.as_str(), "pakai" | "pake" | "via" | "lewat" | "dari" | "ke")
            && i + 1 < raw_words.len()
        {
            let next_l = raw_words[i + 1].to_lowercase();
            if dedup_accounts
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
        "draft_type": "tx",
        "kind": kind,
        "jumlah_rupiah": rupiah_val,
        "jumlah_cents": rupiah_val.saturating_mul(100),
        "tanggal": tanggal,
        "akun_id": akun_id,
        "akun_tujuan_id": akun_tujuan_id,
        "kategori_id": kategori_id,
        "catatan": if final_note.is_empty() { trimmed.to_string() } else { final_note },
        "source": "lokal",
    })
}

fn compact_accounts_json(accounts: &[Value], include_saldo: bool) -> Value {
    let list: Vec<Value> = accounts
        .iter()
        .map(|a| {
            if include_saldo {
                json!({
                    "id": a["id"],
                    "nama": a["nama"],
                    "saldo": rupiah(a["saldo_cents"].as_i64().unwrap_or(0)),
                })
            } else {
                json!({
                    "id": a["id"],
                    "nama": a["nama"],
                })
            }
        })
        .collect();
    json!(list)
}

fn compact_categories_json(categories: &[Value]) -> Value {
    let list: Vec<Value> = categories
        .iter()
        .map(|c| {
            json!({
                "id": c["id"],
                "nama": c["nama"],
                "kind": c["kind"],
            })
        })
        .collect();
    json!(list)
}

fn owns_account(accounts: &[Value], id: i64) -> bool {
    accounts.iter().any(|a| a["id"].as_i64() == Some(id))
}

fn owns_category(categories: &[Value], id: i64) -> bool {
    categories.iter().any(|c| c["id"].as_i64() == Some(id))
}

/// Parse kalimat natural: pakai parser lokal 0ms jika sudah lengkap (nominal + transfer jelas),
/// otomatis eskalasi ke LLM hanya ketika kalimat kompleks/nominal belum terbaca lokal.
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
    let local_ok = local["jumlah_rupiah"].as_i64().unwrap_or(0) > 0
        && (local["kind"].as_str() != Some("transfer") || local["akun_tujuan_id"].is_i64());
    if local_ok {
        return Ok(local);
    }

    let cfg = load_ai_config(db, uid).await;
    if !cfg.is_ready() {
        return Ok(local);
    }

    let acc_compact = compact_accounts_json(&accounts, false);
    let cat_compact = compact_categories_json(&categories);
    let prompt = format!(
        "Ubah kalimat transaksi keuangan Indonesia berikut menjadi objek JSON murni tanpa penjelasan.\n\
         Hari ini (WIB): {today}\n\
         Akun: {acc_compact}\n\
         Kategori: {cat_compact}\n\
         Format wajib: {{\"kind\":\"pengeluaran|pemasukan|transfer\",\"jumlah_rupiah\":integer,\"tanggal\":\"YYYY-MM-DD\",\"akun_id\":integer|null,\"akun_tujuan_id\":integer|null,\"kategori_id\":integer|null,\"catatan\":\"string singkat\"}}\n\
         Kalimat: {trimmed}"
    );
    let payload = json!({
        "model": cfg.model,
        "temperature": 0.1,
        "max_tokens": 256,
        "messages": [
            { "role": "system", "content": "Kamu ekstraktor transaksi keuangan Indonesia. Jawab HANYA JSON valid." },
            { "role": "user", "content": prompt }
        ]
    });

    if let Ok(raw) = call_openai_compatible_with_timeout(&cfg, &payload, 15).await
        && let Some(json_str) = extract_json_object(&raw)
        && let Ok(v) = serde_json::from_str::<Value>(json_str)
    {
        let rp = v["jumlah_rupiah"]
            .as_i64()
            .filter(|&n| n > 0)
            .unwrap_or(local["jumlah_rupiah"].as_i64().unwrap_or(0));
        let kind = v["kind"]
            .as_str()
            .filter(|k| matches!(*k, "pengeluaran" | "pemasukan" | "transfer"))
            .unwrap_or_else(|| local["kind"].as_str().unwrap_or("pengeluaran"));
        let tgl = v["tanggal"]
            .as_str()
            .filter(|d| parse_ymd(d).is_some())
            .unwrap_or_else(|| local["tanggal"].as_str().unwrap_or(&today));
        let akun_id = v["akun_id"]
            .as_i64()
            .filter(|&id| owns_account(&accounts, id))
            .or(local["akun_id"].as_i64());
        let akun_tujuan_id = v["akun_tujuan_id"]
            .as_i64()
            .filter(|&id| owns_account(&accounts, id))
            .or(local["akun_tujuan_id"].as_i64());
        let kategori_id = v["kategori_id"]
            .as_i64()
            .filter(|&id| owns_category(&categories, id))
            .or(local["kategori_id"].as_i64());
        return Ok(json!({
            "draft_type": "tx",
            "kind": kind,
            "jumlah_rupiah": rp,
            "jumlah_cents": rp.saturating_mul(100),
            "tanggal": tgl,
            "akun_id": akun_id,
            "akun_tujuan_id": akun_tujuan_id,
            "kategori_id": kategori_id,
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
    let cat_compact = compact_categories_json(&categories);

    let prompt = format!(
        "Baca foto struk belanja ini dan kembalikan JSON murni tanpa teks tambahan.\n\
         Tanggal hari ini (jika tidak terbaca di struk): {today}\n\
         Kategori pengeluaran user: {cat_compact}\n\
         Format JSON wajib: {{\"jumlah_rupiah\":integer_total_akhir,\"tanggal\":\"YYYY-MM-DD\",\"kategori_id\":integer|null,\"catatan\":\"Nama Toko · item utama\"}}"
    );

    let payload = json!({
        "model": cfg.model,
        "temperature": 0.1,
        "max_tokens": 300,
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
    let json_str = extract_json_object(&raw).unwrap_or(raw.as_str());
    let v: Value = serde_json::from_str(json_str)
        .map_err(|_| AppError::bad("Model AI belum mengembalikan pembacaan struk yang terbaca. Coba foto lebih jelas."))?;

    let rp = v["jumlah_rupiah"].as_i64().unwrap_or(0);
    if rp <= 0 {
        return Err(AppError::bad("Total nominal pada struk tidak terbaca."));
    }
    let tgl = v["tanggal"]
        .as_str()
        .filter(|d| parse_ymd(d).is_some())
        .unwrap_or(&today);
    let kat_id = v["kategori_id"]
        .as_i64()
        .filter(|&id| owns_category(&categories, id));

    Ok(json!({
        "draft_type": "tx",
        "kind": "pengeluaran",
        "jumlah_rupiah": rp,
        "jumlah_cents": rp.saturating_mul(100),
        "tanggal": tgl,
        "akun_id": def_acc,
        "kategori_id": kat_id,
        "catatan": v["catatan"].as_str().unwrap_or("Struk belanja"),
        "source": "vision",
    }))
}

pub fn parse_audio_data_url(data_url: &str) -> AppResult<(&'static str, &str)> {
    let trimmed = data_url.trim();
    if trimmed.len() > 4_000_000 {
        return Err(AppError::bad("Rekaman suara terlalu panjang (maksimal ~20 detik)."));
    }
    let Some(rest) = trimmed.strip_prefix("data:audio/") else {
        return Err(AppError::bad("Format rekaman suara tidak dikenali."));
    };
    let Some((meta, b64)) = rest.split_once(";base64,") else {
        return Err(AppError::bad("Data rekaman suara harus berformat base64."));
    };
    if b64.len() < 16 {
        return Err(AppError::bad("Rekaman suara terlalu singkat."));
    }
    let mime = meta.split(';').next().unwrap_or("").trim().to_lowercase();
    let format = match mime.as_str() {
        "wav" | "x-wav" | "wave" => "wav",
        "mpeg" | "mp3" => "mp3",
        "webm" => "webm",
        "mp4" | "m4a" | "aac" => "mp4",
        "ogg" | "opus" => "ogg",
        _ => return Err(AppError::bad("Format audio tidak didukung.")),
    };
    Ok((format, b64))
}

async fn discover_audio_model(cfg: &AiConfig) -> Option<String> {
    let (status, body) = curl_get_json(cfg, "/models", 8).await.ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&body).ok()?;
    let ids: Vec<String> = parsed["data"]
        .as_array()?
        .iter()
        .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();

    let preferred = [
        "gemini/gemini-3.5-flash-lite",
        "gemini/gemini-3.1-flash-lite",
        "gemini/gemini-3.5-flash",
        "gemini-2.5-flash-lite",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
        "google/gemini-2.5-flash",
    ];
    for p in preferred {
        if ids.iter().any(|id| id == p) {
            return Some(p.to_string());
        }
    }
    ids.into_iter().find(|id| {
        let low = id.to_lowercase();
        low.contains("gemini") && low.contains("flash") && !low.contains("preview") && !low.contains("embedding")
    })
}

fn build_audio_payload(model: &str, format: &str, b64: &str) -> Value {
    json!({
        "model": model,
        "temperature": 0.0,
        "max_tokens": 160,
        "messages": [{
            "role": "user",
            "content": [
                {
                    "type": "text",
                    "text": "Transkripsikan rekaman suara bahasa Indonesia ini secara persis ke teks (tulis angka tetap sebagai angka, misal 68613x6, 25rb, 12 des). Balas HANYA teks transkrip tanpa tanda kutip atau komentar. Jika tidak ada ucapan/hening, balas persis: [KOSONG]"
                },
                {
                    "type": "input_audio",
                    "input_audio": { "data": b64, "format": format }
                }
            ]
        }]
    })
}

/// Transkripsi rekaman suara (WAV/WebM/MP4 base64) via endpoint AI.
/// Dipakai sebagai fallback universal ketika Web Speech API diblokir (mis. Brave, Firefox, PWA).
pub async fn transcribe_audio(db: &SqlitePool, uid: i64, audio_data_url: &str) -> AppResult<String> {
    let (format, b64) = parse_audio_data_url(audio_data_url)?;
    let cfg = load_ai_config(db, uid).await;
    if !cfg.is_ready() {
        return Err(AppError::bad(
            "Untuk dikte suara di browser ini, atur dulu Endpoint & Model AI di halaman Pengaturan.",
        ));
    }

    let cache_key = (cfg.base_url.clone(), cfg.model.clone());
    let cached_model = audio_model_cache()
        .read()
        .ok()
        .and_then(|m| m.get(&cache_key).cloned());

    let primary_model = cached_model.unwrap_or_else(|| cfg.model.clone());
    let first_payload = build_audio_payload(&primary_model, format, b64);
    let raw = match call_openai_compatible_with_timeout(&cfg, &first_payload, 20).await {
        Ok(txt) => {
            if let Ok(mut guard) = audio_model_cache().write() {
                guard.insert(cache_key, primary_model);
            }
            txt
        }
        Err(first_err) => {
            // Jika model chat utama (mis. glm-5.3-flash) tidak menerima audio, cari model audio di endpoint sama.
            let Some(alt_model) = discover_audio_model(&cfg).await.filter(|m| *m != primary_model) else {
                return Err(first_err);
            };
            let alt_payload = build_audio_payload(&alt_model, format, b64);
            let txt = call_openai_compatible_with_timeout(&cfg, &alt_payload, 20).await?;
            if let Ok(mut guard) = audio_model_cache().write() {
                guard.insert(cache_key, alt_model);
            }
            txt
        }
    };

    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`'))
        .trim()
        .to_string();
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("[KOSONG]") || cleaned.eq_ignore_ascii_case("kosong") {
        return Err(AppError::bad(
            "Tidak ada suara ucapan terdeteksi. Coba bicara lebih dekat ke mikrofon.",
        ));
    }
    Ok(cleaned)
}

fn loan_reply_message(draft: &Value) -> String {
    let nama = draft["nama"].as_str().unwrap_or("Cicilan");
    let tenor = draft["tenor"].as_i64().unwrap_or(1);
    let per_bln = rupiah(draft["per_bulan_cents"].as_i64().unwrap_or(0));
    let pokok = rupiah(draft["pokok_cents"].as_i64().unwrap_or(0));
    let mulai = draft["tanggal_mulai"].as_str().unwrap_or("-");
    let jt1 = draft["jatuh_tempo_pertama"].as_str().unwrap_or("-");
    let jt_last = draft["jatuh_tempo_terakhir"].as_str().unwrap_or("-");
    format!(
        "Siap, draf cicilan \"{nama}\" ({tenor}× {per_bln} = {pokok}, mulai {mulai}, jatuh tempo {jt1} s/d {jt_last}) sudah saya siapkan. Ketuk Konfirmasi simpan cicilan untuk membuat jadwal angsurannya."
    )
}

fn tx_reply_message(draft: &Value) -> String {
    let rp = rupiah(draft["jumlah_cents"].as_i64().unwrap_or(0));
    let note = draft["catatan"].as_str().unwrap_or("-");
    let kind = draft["kind"].as_str().unwrap_or("pengeluaran");
    let tgl = draft["tanggal"].as_str().unwrap_or("-");
    format!(
        "Siap, draf {kind} sebesar {rp} (\"{note}\", tanggal {tgl}) sudah saya siapkan di bawah. Ketuk Konfirmasi simpan untuk membukukan ke akunmu."
    )
}

/// Coba ubah respons JSON `kocek_action` dari LLM menjadi draf tervalidasi (loan atau tx).
fn parse_llm_action_reply(
    raw: &str,
    today: &str,
    accounts: &[Value],
    categories: &[Value],
    default_akun_id: Option<i64>,
    existing_loan_names: &[String],
) -> Option<(String, Value)> {
    let json_str = extract_json_object(raw)?;
    let v: Value = serde_json::from_str(json_str).ok()?;
    let action = v["kocek_action"].as_str()?;

    if action == "loan" {
        let tenor = v["tenor"].as_i64().filter(|&t| (1..=600).contains(&t))?;
        let per_bln = v["cicilan_per_bulan"].as_i64().unwrap_or(0);
        let total_raw = v["total_rupiah"].as_i64().unwrap_or(0);
        let pokok_rp = if per_bln > 0 {
            per_bln.checked_mul(tenor)?
        } else if total_raw > 0 {
            total_raw
        } else {
            return None;
        };
        if pokok_rp <= 0 {
            return None;
        }
        let raw_date = v["tanggal_mulai"]
            .as_str()
            .filter(|d| parse_ymd(d).is_some())
            .unwrap_or(today);
        let tanggal_mulai = if v["jatuh_tempo_pertama"].as_bool() == Some(true) {
            add_months_clamped(raw_date, -1)
        } else {
            raw_date.to_string()
        };
        let nama = prettify_loan_name(v["nama"].as_str().unwrap_or("Cicilan"), existing_loan_names);
        let catatan = v["catatan"].as_str().map(str::to_string);
        let draft = build_loan_draft(nama, pokok_rp, tenor, tanggal_mulai, catatan, "ai");
        return Some((loan_reply_message(&draft), draft));
    }

    if action == "tx" {
        let rp = v["jumlah_rupiah"].as_i64().filter(|&n| n > 0)?;
        let kind = v["kind"]
            .as_str()
            .filter(|k| matches!(*k, "pengeluaran" | "pemasukan" | "transfer"))
            .unwrap_or("pengeluaran");
        let tgl = v["tanggal"]
            .as_str()
            .filter(|d| parse_ymd(d).is_some())
            .unwrap_or(today);
        let akun_id = v["akun_id"]
            .as_i64()
            .filter(|&id| owns_account(accounts, id))
            .or(default_akun_id)
            .or_else(|| accounts.first().and_then(|a| a["id"].as_i64()));
        let akun_tujuan_id = if kind == "transfer" {
            v["akun_tujuan_id"]
                .as_i64()
                .filter(|&id| owns_account(accounts, id) && Some(id) != akun_id)
        } else {
            None
        };
        let kategori_id = if kind == "transfer" {
            None
        } else {
            v["kategori_id"]
                .as_i64()
                .filter(|&id| owns_category(categories, id))
        };
        let catatan = v["catatan"].as_str().unwrap_or("Transaksi").trim();
        let draft = json!({
            "draft_type": "tx",
            "kind": kind,
            "jumlah_rupiah": rp,
            "jumlah_cents": rp.saturating_mul(100),
            "tanggal": tgl,
            "akun_id": akun_id,
            "akun_tujuan_id": akun_tujuan_id,
            "kategori_id": kategori_id,
            "catatan": if catatan.is_empty() { "Transaksi" } else { catatan },
            "source": "ai",
        });
        return Some((tx_reply_message(&draft), draft));
    }

    None
}

/// Analis lokal bawaan ketika endpoint LLM belum disambungkan atau sedang bermasalah.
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
                .map(|k| {
                    format!(
                        "• {}: {}",
                        k["nama"].as_str().unwrap_or("-"),
                        k["rupiah"].as_str().unwrap_or("Rp 0")
                    )
                })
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
            "Total sisa kewajiban cicilanmu saat ini {}, dengan {} angsuran jatuh tempo dekat/lewat. Pastikan saldo akun ({saldo}) cukup sebelum tanggal jatuh tempo.\nTips: Ketik misal \"tambahin cicilan 68613x6 tanggal 12 des tiktokpaylater\" untuk membuat jadwal cicilan baru.",
            snap["sisa_utang_rupiah"].as_str().unwrap_or("Rp 0"),
            snap["jatuh_tempo_dekat"].as_i64().unwrap_or(0)
        );
    }

    format!(
        "Ringkasan kondisi keuanganmu saat ini:\n\
         • Total saldo akun: {saldo}\n\
         • Bulan ini: Masuk {masuk} · Keluar {keluar}\n\
         • Aman dibelanjakan hari ini: {aman_hari}\n\
         • Skor kesehatan: {skor}/100 ({predikat}). {saran}\n\n\
         Tips: Ketik \"catat kopi 25rb pakai bca\" untuk draf transaksi atau \"tambahin cicilan 68613x6 tanggal 12 des tiktokpaylater\" untuk draf cicilan."
    )
}

async fn existing_loan_names(db: &SqlitePool, uid: i64) -> Vec<String> {
    sqlx::query_scalar::<_, String>("SELECT DISTINCT nama FROM loans WHERE user_id = ? ORDER BY id DESC LIMIT 40")
        .bind(uid)
        .fetch_all(db)
        .await
        .unwrap_or_default()
}

/// Jawab pertanyaan keuangan user + siapkan draf transaksi/cicilan secara instan (0ms lokal)
/// atau via LLM bila kalimat kompleks / diskusi bebas.
pub async fn chat_with_kocek_ai(
    db: &SqlitePool,
    uid: i64,
    question: &str,
    history: &[(String, String)],
) -> AppResult<(String, Option<Value>, bool)> {
    let trimmed = question.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad("Pesan tidak boleh kosong."));
    }

    let today = today_wib();
    let lower = trimmed.to_lowercase();

    // 1. Jalur cepat 0ms: cek perintah tambah cicilan dulu sebelum query snapshot berat
    if !is_question_text(&lower) {
        let loan_names = existing_loan_names(db, uid).await;
        if let Some(loan_draft) = parse_loan_local(trimmed, &today, &loan_names) {
            return Ok((loan_reply_message(&loan_draft), Some(loan_draft), false));
        }

        // Cek perintah catat transaksi cepat (0ms lokal)
        let tx_prefixes = [
            "catat ",
            "catatin ",
            "tambah ",
            "tambahin ",
            "tambahkan ",
            "masukin ",
            "masukkan ",
            "input ",
            "beli ",
            "bayar ",
            "jajan ",
            "transfer ",
            "terima ",
            "gaji ",
        ];
        let wants_tx = tx_prefixes.iter().any(|p| lower.starts_with(p))
            || lower.starts_with("tolong catat ")
            || lower.starts_with("tolong tambah")
            || lower.starts_with("tolong masukin ");

        if wants_tx {
            let accounts = ledger::user_accounts_json(db, uid).await?;
            let categories = ledger::user_categories_json(db, uid).await?;
            let def_acc = ledger::default_account_id(db, uid).await?;
            let local_tx = parse_natural_local(trimmed, &accounts, &categories, &today, def_acc);
            let local_ok = local_tx["jumlah_cents"].as_i64().unwrap_or(0) > 0
                && (local_tx["kind"].as_str() != Some("transfer") || local_tx["akun_tujuan_id"].is_i64());
            if local_ok {
                return Ok((tx_reply_message(&local_tx), Some(local_tx), false));
            }
        }
    }

    // 2. Bangun ringkasan keuangan nyata (hanya saat benar-benar perlu jawab/eskalasi ke LLM)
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
    let categories = ledger::user_categories_json(db, uid).await?;
    let def_acc = ledger::default_account_id(db, uid).await?;
    let gaji = get_setting_cents(db, uid, KEY_GAJI, 350_000_000).await;
    let due_cutoff = (now_wib().date_naive() + Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();
    let (due_soon,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM installments WHERE user_id = ? AND paid_cents < jumlah_cents AND jatuh_tempo <= ?",
    )
    .bind(uid)
    .bind(&due_cutoff)
    .fetch_one(db)
    .await?;

    let active_loan_rows: Vec<(String, i64, i64, Option<String>)> = sqlx::query_as(
        "SELECT l.nama, \
                COALESCE(SUM(MAX(i.jumlah_cents - i.paid_cents, 0)), 0) AS sisa_cents, \
                SUM(CASE WHEN i.paid_cents < i.jumlah_cents THEN 1 ELSE 0 END) AS sisa_kali, \
                MIN(CASE WHEN i.paid_cents < i.jumlah_cents THEN i.jatuh_tempo END) AS next_due \
         FROM loans l JOIN installments i ON i.loan_id = l.id AND i.user_id = l.user_id \
         WHERE l.user_id = ? \
         GROUP BY l.id \
         HAVING sisa_cents > 0 \
         ORDER BY next_due ASC LIMIT 8",
    )
    .bind(uid)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    let cicilan_aktif: Vec<Value> = active_loan_rows
        .iter()
        .map(|(nama, sisa, kali, next_due)| {
            json!({
                "nama": nama,
                "sisa": rupiah(*sisa),
                "sisa_angsuran": kali,
                "jatuh_tempo_berikut": next_due,
            })
        })
        .collect();

    let snapshot = json!({
        "hari_ini": today,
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
        "akun": compact_accounts_json(&accounts, true),
        "kategori": compact_categories_json(&categories),
        "top_kategori": top_kat_fmt,
        "cicilan_aktif": cicilan_aktif,
    });

    let cfg = load_ai_config(db, uid).await;
    if cfg.is_ready() {
        let sys = format!(
            "Kamu adalah Kocek AI, asisten keuangan pribadi berbahasa Indonesia yang tajam, ringkas, ramah, dan jujur.\n\
             Semua nilai uang di data berikut sudah dalam Rupiah (jangan mengarang angka di luar data ini):\n{snapshot}\n\n\
             Aturan:\n\
             - Jawab singkat dan langsung ke inti (maks 5 baris kecuali user minta detail).\n\
             - Jika user meminta MENAMBAH/MENCATAT cicilan atau transaksi baru (bukan bertanya), balas HANYA satu objek JSON murni tanpa teks lain:\n\
               * Cicilan baru: {{\"kocek_action\":\"loan\",\"nama\":\"string\",\"cicilan_per_bulan\":integer_rupiah,\"tenor\":integer_bulan,\"total_rupiah\":integer_rupiah,\"tanggal_mulai\":\"YYYY-MM-DD\",\"jatuh_tempo_pertama\":false,\"catatan\":\"string\"}}\n\
               * Transaksi baru: {{\"kocek_action\":\"tx\",\"kind\":\"pengeluaran|pemasukan|transfer\",\"jumlah_rupiah\":integer_rupiah,\"tanggal\":\"YYYY-MM-DD\",\"akun_id\":integer|null,\"akun_tujuan_id\":integer|null,\"kategori_id\":integer|null,\"catatan\":\"string\"}}"
        );

        let mut messages = vec![json!({ "role": "system", "content": sys })];
        for (role, content) in history.iter().rev().take(6).rev() {
            let clean: String = content.chars().take(400).collect();
            if !clean.trim().is_empty() && matches!(role.as_str(), "user" | "assistant") {
                messages.push(json!({ "role": role, "content": clean }));
            }
        }
        messages.push(json!({ "role": "user", "content": trimmed }));

        let payload = json!({
            "model": cfg.model,
            "temperature": 0.2,
            "max_tokens": 512,
            "messages": messages,
        });

        match call_openai_compatible(&cfg, &payload).await {
            Ok(reply) => {
                let loan_names = existing_loan_names(db, uid).await;
                if let Some((msg, draft)) = parse_llm_action_reply(
                    &reply,
                    &today,
                    &accounts,
                    &categories,
                    def_acc,
                    &loan_names,
                ) {
                    return Ok((msg, Some(draft), true));
                }
                return Ok((reply, None, true));
            }
            Err(err) => {
                tracing::warn!(error = ?err, "fallback ke analis lokal karena panggilan LLM gagal");
                let mut fallback = local_analyst_reply(trimmed, &snapshot);
                fallback.push_str("\n\n(Info: server AI eksternal sedang tidak merespons, sementara memakai analis lokal.)");
                return Ok((fallback, None, false));
            }
        }
    }

    Ok((local_analyst_reply(trimmed, &snapshot), None, false))
}

#[cfg(test)]
mod tests {
    use super::{
        extract_date_from_text, extract_rupiah_from_text, parse_audio_data_url,
        parse_llm_action_reply, parse_loan_local, parse_natural_local,
    };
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
    fn extracts_indonesian_dates_and_due_flag() {
        let (d1, due1, rem1) =
            extract_date_from_text("tambahin cicilan 68613x6 tanggal 12 des tiktokpaylater", "2026-12-14")
                .unwrap();
        assert_eq!(d1, "2026-12-12");
        assert!(!due1);
        assert_eq!(rem1, "tambahin cicilan 68613x6 tiktokpaylater");

        let (d2, due2, rem2) =
            extract_date_from_text("cicilan spaylater 150rb x 3 jatuh tempo 5 jan", "2026-12-14")
                .unwrap();
        assert_eq!(d2, "2027-01-05");
        assert!(due2);
        assert_eq!(rem2, "cicilan spaylater 150rb x 3");

        let (d3, _, rem3) = extract_date_from_text("beli kopi 25rb kemarin", "2026-12-14").unwrap();
        assert_eq!(d3, "2026-12-13");
        assert_eq!(rem3, "beli kopi 25rb");
    }

    #[test]
    fn local_loan_parser_handles_tiktokpaylater_and_variants() {
        let existing = vec!["TikTokPaylater".to_string(), "SPinjam".to_string()];

        let l1 = parse_loan_local(
            "tambahin cicilan 68613x6 tanggal 12 des tiktokpaylater",
            "2026-12-14",
            &existing,
        )
        .expect("harus mengenali cicilan 68613x6");
        assert_eq!(l1["draft_type"], "loan");
        assert_eq!(l1["nama"], "TikTokPaylater");
        assert_eq!(l1["tenor"], 6);
        assert_eq!(l1["per_bulan_cents"], 6_861_300);
        assert_eq!(l1["pokok_cents"], 41_167_800);
        assert_eq!(l1["tanggal_mulai"], "2026-12-12");
        assert_eq!(l1["jatuh_tempo_pertama"], "2027-01-12");
        assert_eq!(l1["jatuh_tempo_terakhir"], "2027-06-12");

        // Jatuh tempo eksplisit -> geser tanggal_mulai mundur 1 bulan agar JT 1 tepat di tanggal tsb
        let l2 = parse_loan_local(
            "cicilan 150rb x 3 jatuh tempo 12 des spaylater",
            "2026-12-14",
            &existing,
        )
        .unwrap();
        assert_eq!(l2["nama"], "SPayLater");
        assert_eq!(l2["pokok_cents"], 45_000_000);
        assert_eq!(l2["tanggal_mulai"], "2026-11-12");
        assert_eq!(l2["jatuh_tempo_pertama"], "2026-12-12");

        // Total pokok + tenor tanpa 'x'
        let l3 = parse_loan_local(
            "buat cicilan laptop 6jt tenor 6 bulan mulai 1 des",
            "2026-12-14",
            &existing,
        )
        .unwrap();
        assert_eq!(l3["nama"], "Laptop");
        assert_eq!(l3["pokok_cents"], 600_000_000);
        assert_eq!(l3["per_bulan_cents"], 100_000_000);
        assert_eq!(l3["tenor"], 6);
        assert_eq!(l3["tanggal_mulai"], "2026-12-01");

        // Pertanyaan tentang cicilan TIDAK boleh jadi draf
        assert!(
            parse_loan_local("Evaluasi beban cicilan dan skor kesehatan keuanganku.", "2026-12-14", &existing)
                .is_none()
        );
        assert!(
            parse_loan_local("Berapa sisa cicilan tiktokpaylater?", "2026-12-14", &existing)
                .is_none()
        );
    }

    #[test]
    fn local_parser_matches_account_category_date_and_transfer() {
        let accs = vec![
            json!({ "id": 1, "nama": "BCA" }),
            json!({ "id": 2, "nama": "GoPay" }),
            json!({ "id": 3, "nama": "BCA 2" }),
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

        // Tanggal sebelum nominal tidak boleh terbaca Rp 12
        let d_date = parse_natural_local(
            "catat beli kopi tanggal 12 des 28rb pakai BCA 2",
            &accs,
            &cats,
            "2026-12-14",
            Some(1),
        );
        assert_eq!(d_date["tanggal"], "2026-12-12");
        assert_eq!(d_date["jumlah_cents"], 2_800_000);
        assert_eq!(d_date["akun_id"], 3);

        let d2 = parse_natural_local("transfer 200rb dari bca ke gopay", &accs, &cats, "2026-12-01", Some(1));
        assert_eq!(d2["kind"], "transfer");
        assert_eq!(d2["akun_id"], 1);
        assert_eq!(d2["akun_tujuan_id"], 2);
    }

    #[test]
    fn llm_action_json_builds_verified_loan_draft() {
        let accs = vec![json!({ "id": 1, "nama": "BCA" })];
        let cats = vec![json!({ "id": 10, "nama": "Makan", "kind": "pengeluaran" })];
        let raw = "```json\n{\"kocek_action\":\"loan\",\"nama\":\"tiktokpaylater\",\"cicilan_per_bulan\":68613,\"tenor\":6,\"total_rupiah\":411678,\"tanggal_mulai\":\"2026-12-12\",\"jatuh_tempo_pertama\":false}\n```";
        let (msg, draft) = parse_llm_action_reply(
            raw,
            "2026-12-14",
            &accs,
            &cats,
            Some(1),
            &["TikTokPaylater".to_string()],
        )
        .unwrap();
        assert!(msg.contains("TikTokPaylater"));
        assert_eq!(draft["pokok_cents"], 41_167_800);
        assert_eq!(draft["jatuh_tempo_pertama"], "2027-01-12");
    }

    #[test]
    fn validates_audio_data_url_for_voice_transcribe() {
        let (fmt, b64) = parse_audio_data_url("data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEA").unwrap();
        assert_eq!(fmt, "wav");
        assert!(b64.starts_with("UklGR"));

        let (fmt2, _) = parse_audio_data_url("data:audio/webm;codecs=opus;base64,GkXfo59ChoEBQveBAULygQRC84EIQoKEd2VibUKHgQ==").unwrap();
        assert_eq!(fmt2, "webm");

        assert!(parse_audio_data_url("data:image/png;base64,AAAA").is_err());
        assert!(parse_audio_data_url("data:audio/wav;base64,short").is_err());
    }
}
