use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Asia::Jakarta;

/// Waktu sekarang di WIB (Asia/Jakarta), host-timezone independent.
pub fn now_wib() -> DateTime<chrono_tz::Tz> {
    Utc::now().with_timezone(&Jakarta)
}

/// Tanggal finance hari ini dalam WIB, format YYYY-MM-DD.
pub fn today_wib() -> String {
    now_wib().format("%Y-%m-%d").to_string()
}

/// Bulan berjalan dalam WIB, format YYYY-MM.
pub fn current_month_wib() -> String {
    now_wib().format("%Y-%m").to_string()
}

/// Timestamp UTC untuk disimpan di DB.
pub fn now_utc_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Nama bulan Indonesia pendek, mis. "Jan".
pub fn bulan_label(bulan: &str) -> String {
    let nama = ["Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agu", "Sep", "Okt", "Nov", "Des"];
    match bulan.get(5..7).and_then(|m| m.parse::<usize>().ok()) {
        Some(m) if (1..=12).contains(&m) => nama[m - 1].to_string(),
        _ => bulan.to_string(),
    }
}

/// Nama bulan Indonesia lengkap, mis. "November".
pub fn bulan_label_full(bulan: &str) -> String {
    let nama = [
        "Januari", "Februari", "Maret", "April", "Mei", "Juni",
        "Juli", "Agustus", "September", "Oktober", "November", "Desember",
    ];
    match bulan.get(5..7).and_then(|m| m.parse::<usize>().ok()) {
        Some(m) if (1..=12).contains(&m) => nama[m - 1].to_string(),
        _ => bulan.to_string(),
    }
}

pub fn prev_month(bulan: &str) -> String {
    if !valid_month(bulan) {
        return current_month_wib();
    }
    add_months_clamped(&format!("{}-01", bulan), -1)[..7].to_string()
}

pub fn next_month(bulan: &str) -> String {
    if !valid_month(bulan) {
        return current_month_wib();
    }
    add_months_clamped(&format!("{}-01", bulan), 1)[..7].to_string()
}

/// Tanggal jatuh tempo bulan ke-`n` sejak `start` (1-based), aman untuk tanggal 29-31:
/// dibatasi ke hari terakhir bulan tersebut (tidak pakai setMonth native yang overflow).
pub fn add_months_clamped(start: &str, n: i32) -> String {
    let d = match NaiveDate::parse_from_str(start, "%Y-%m-%d") {
        Ok(d) => d,
        Err(_) => return start.to_string(),
    };
    let total = d.year() * 12 + (d.month() as i32 - 1) + n;
    let (y, m0) = (total.div_euclid(12), total.rem_euclid(12));
    let m = (m0 + 1) as u32;
    let days_in_month = match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    };
    let day = d.day().min(days_in_month);
    format!("{:04}-{:02}-{:02}", y, m, day)
}

pub fn parse_ymd(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

pub fn valid_month(s: &str) -> bool {
    s.len() == 7 && s.as_bytes()[4] == b'-' && s.get(0..4).and_then(|v| v.parse::<i32>().ok()).is_some()
        && s.get(5..7).and_then(|v| v.parse::<u32>().ok()).map(|m| (1..=12).contains(&m)).unwrap_or(false)
}
