//! Parser teks bukti bayar m-Banking, QRIS, Live Text screenshot iPhone,
//! serta email/SMS mutasi bank Indonesia (BCA, myBCA, Mandiri/Livin, BRI, BNI,
//! Jago, SeaBank, GoPay, OVO, ShopeePay/Spay, DANA).

use crate::services::ai::{extract_rupiah_from_text, parse_natural_local};
use serde_json::{Value, json};

/// Konversi token nominal yang menempel pada "Rp" / "IDR" menjadi integer Rupiah,
/// membuang sen desimal `,00` atau `.00` agar `Rp 28.000,00` tidak salah dibaca `2.800.000`.
pub fn parse_currency_token(raw: &str) -> Option<i64> {
    let mut s = raw
        .trim()
        .trim_matches(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .to_string();
    if s.is_empty() {
        return None;
    }

    // Buang akhiran sen 2 digit (",00" atau ".00") bila di depannya ada pemisah atau angka utuh
    if s.len() >= 4 {
        let tail = &s[s.len() - 3..];
        if (tail.starts_with(',') || tail.starts_with('.'))
            && tail[1..].chars().all(|c| c.is_ascii_digit())
        {
            let head = &s[..s.len() - 3];
            // Pastikan bukan format ribuan murni seperti "28.500" tanpa desimal:
            // ".00" atau ",xx" hampir pasti sen desimal pada bukti bank Indonesia;
            // sedangkan ".500" tanpa koma di depan adalah ribuan.
            let is_decimal_cents = tail.starts_with(',')
                || tail == ".00"
                || head.contains(',');
            if is_decimal_cents {
                s.truncate(s.len() - 3);
            }
        }
    }

    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 12 {
        return None;
    }
    digits.parse::<i64>().ok().filter(|&v| v > 0)
}

/// Cari semua nominal berawalan `Rp` / `IDR` di dalam teks multi-baris bukti transaksi.
/// Mengabaikan baris biaya admin Rp 0 dan mengutamakan baris Total / Nominal atau nilai utama.
pub fn extract_receipt_rupiah(text: &str) -> Option<i64> {
    let mut candidates: Vec<(bool, i64)> = Vec::new();

    for line in text.lines() {
        let lower = line.to_lowercase();
        let is_fee_line = lower.contains("biaya admin")
            || lower.contains("biaya transaksi")
            || lower.contains("saldo akhir");
        let is_total_line = lower.contains("total") || lower.contains("nominal");

        // Scan kemunculan "rp" atau "idr" pada baris ini
        let bytes = lower.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let prefix_len = if lower[i..].starts_with("rp")
                && (i == 0 || !bytes[i - 1].is_ascii_alphabetic())
            {
                Some(2)
            } else if lower[i..].starts_with("idr")
                && (i == 0 || !bytes[i - 1].is_ascii_alphabetic())
            {
                Some(3)
            } else {
                None
            };

            if let Some(plen) = prefix_len {
                let after = &line[i + plen..];
                let trimmed = after.trim_start_matches([' ', '.', ':']);
                let num_end = trimmed
                    .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
                    .unwrap_or(trimmed.len());
                if num_end > 0
                    && let Some(val) = parse_currency_token(&trimmed[..num_end])
                    && !is_fee_line
                {
                    candidates.push((is_total_line, val));
                }
                i += plen;
            } else {
                i += 1;
            }
        }
    }

    if let Some((_, v)) = candidates.iter().find(|(is_tot, _)| *is_tot) {
        return Some(*v);
    }
    candidates.into_iter().map(|(_, v)| v).max()
}

/// Ekstrak nama merchant / penerima dari teks screenshot m-Banking atau email mutasi.
fn extract_merchant_or_note(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    for (idx, &line) in lines.iter().enumerate() {
        let low = line.to_lowercase();

        // Pola sebaris: "pada merchant KOPI KENANGAN berhasil"
        for marker in ["pada merchant ", "ke merchant ", "merchant: ", "penerima: ", "tujuan: "] {
            if let Some(pos) = low.find(marker) {
                let rest = line[pos + marker.len()..].trim();
                let cut = rest
                    .to_lowercase()
                    .find(" berhasil")
                    .unwrap_or(rest.len());
                let clean = rest[..cut].trim_matches([':', '-', ' ']);
                if clean.len() >= 2 {
                    return Some(clean.chars().take(80).collect());
                }
            }
        }

        // Pola baris "Ke NAMA MERCHANT" di BCA mobile / ShopeePay
        if (low.starts_with("ke ") || low.starts_with("dari ")) && line.len() > 4 && line.len() <= 60 {
            let val = line[3..].trim();
            if !val.chars().all(|c| c.is_ascii_digit() || c == '-') {
                return Some(val.to_string());
            }
        }

        // Pola label di atas nilai: baris "Merchant" / "Penerima" / "Nama Tujuan" diikuti baris nama
        if matches!(
            low.as_str(),
            "merchant" | "nama merchant" | "penerima" | "tujuan" | "kepada" | "dibayar ke"
        ) && idx + 1 < lines.len()
        {
            let next = lines[idx + 1];
            let next_low = next.to_lowercase();
            if !next_low.starts_with("rp") && !next_low.starts_with("idr") {
                return Some(next.chars().take(80).collect());
            }
        }
    }
    None
}

/// Cocokkan akun milik user dengan urutan nama terpanjang dulu (agar "BCA 2" menang atas "BCA"),
/// ditambah alias populer e-wallet/bank Indonesia.
fn match_account_longest(
    text_lower: &str,
    accounts: &[Value],
    explicit_hint: Option<&str>,
    default_akun_id: Option<i64>,
) -> Option<i64> {
    let mut acc_list: Vec<(i64, String)> = accounts
        .iter()
        .filter_map(|a| Some((a["id"].as_i64()?, a["nama"].as_str()?.to_lowercase())))
        .collect();
    acc_list.sort_by_key(|(_, nama)| std::cmp::Reverse(nama.len()));

    if let Some(hint) = explicit_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let h_low = hint.to_lowercase();
        if let Some((id, _)) = acc_list.iter().find(|(_, n)| *n == h_low || h_low.contains(n)) {
            return Some(*id);
        }
    }

    for (id, nama) in &acc_list {
        if !nama.is_empty() && text_lower.contains(nama) {
            return Some(*id);
        }
    }

    // Alias populer: ShopeePay -> Spay, Tunai -> Cash, myBCA/m-BCA -> BCA
    let aliases: &[(&[&str], &str)] = &[
        (&["shopeepay", "spaylater"], "spay"),
        (&["mybca", "m-bca", "bca mobile", "klikbca"], "bca"),
        (&["tunai"], "cash"),
    ];
    for (triggers, target_sub) in aliases {
        if triggers.iter().any(|t| text_lower.contains(t))
            && let Some((id, _)) = acc_list
                .iter()
                .rev()
                .find(|(_, n)| n.contains(target_sub))
        {
            return Some(*id);
        }
    }

    default_akun_id.or_else(|| acc_list.last().map(|(id, _)| *id))
}

/// Parse teks mentah dari iPhone Shortcut (Live Text screenshot m-Banking/QRIS, email mutasi, atau Siri).
pub fn parse_iphone_ingest(
    raw_text: &str,
    accounts: &[Value],
    categories: &[Value],
    today: &str,
    default_akun_id: Option<i64>,
    akun_hint: Option<&str>,
) -> Value {
    let trimmed = raw_text.trim();
    let lower = trimmed.to_lowercase();

    // Jika teks pendek 1 baris tanpa "Rp"/"IDR" (mis. Siri "beli kopi 25rb pakai bca 2"),
    // gunakan parser kalimat natural tetapi tetap hormati pencocokan akun terpanjang ("BCA 2").
    let is_multiline_or_receipt = trimmed.contains('\n')
        || lower.contains("berhasil")
        || lower.contains("qris")
        || lower.contains("m-transfer")
        || lower.contains("idr ")
        || lower.contains("rp ")
        || lower.contains("rp.");

    let base = parse_natural_local(trimmed, accounts, categories, today, default_akun_id);
    let akun_id = match_account_longest(&lower, accounts, akun_hint, default_akun_id);

    if !is_multiline_or_receipt {
        let mut out = base;
        out["akun_id"] = json!(akun_id);
        return out;
    }

    let amount_rp = extract_receipt_rupiah(trimmed)
        .or_else(|| extract_rupiah_from_text(trimmed).map(|(v, _)| v))
        .unwrap_or(0);

    let kind = if lower.contains("dana masuk")
        || lower.contains("uang masuk")
        || lower.contains("mutasi kredit")
        || lower.contains("cr idr")
        || lower.contains("terima dana")
        || lower.contains("gaji")
    {
        "pemasukan"
    } else {
        "pengeluaran"
    };

    let merchant = extract_merchant_or_note(trimmed);
    let is_qris = lower.contains("qris");
    let catatan = match (is_qris, merchant) {
        (true, Some(m)) => format!("QRIS · {m}"),
        (false, Some(m)) => m,
        (true, None) => "Pembayaran QRIS".to_string(),
        (false, None) => {
            let first_line = trimmed.lines().next().unwrap_or("Mutasi otomatis").trim();
            first_line.chars().take(80).collect()
        }
    };

    // Tebak kategori dari nama merchant + teks lengkap lewat parser lokal
    let cat_probe = parse_natural_local(&format!("{catatan} {trimmed}"), accounts, categories, today, akun_id);
    let kategori_id = if kind == cat_probe["kind"].as_str().unwrap_or("pengeluaran") {
        cat_probe["kategori_id"].as_i64()
    } else {
        None
    };

    json!({
        "kind": kind,
        "jumlah_rupiah": amount_rp,
        "jumlah_cents": amount_rp.saturating_mul(100),
        "tanggal": today,
        "akun_id": akun_id,
        "akun_tujuan_id": Value::Null,
        "kategori_id": kategori_id,
        "catatan": catatan,
    })
}

#[cfg(test)]
mod tests {
    use super::{extract_receipt_rupiah, parse_currency_token, parse_iphone_ingest};
    use serde_json::json;

    #[test]
    fn strips_decimal_cents_without_multiplying_by_100() {
        assert_eq!(parse_currency_token("28.000,00"), Some(28_000));
        assert_eq!(parse_currency_token("1.250.500,00"), Some(1_250_500));
        assert_eq!(parse_currency_token("35,000.00"), Some(35_000));
        assert_eq!(parse_currency_token("16.400"), Some(16_400));
        assert_eq!(parse_currency_token("0,00"), None);
    }

    #[test]
    fn parses_bca_qris_and_shopeepay_screenshots_accurately() {
        let accs = vec![
            json!({ "id": 1, "nama": "BCA" }),
            json!({ "id": 3, "nama": "Spay" }),
            json!({ "id": 6, "nama": "BCA 2" }),
        ];
        let cats = vec![
            json!({ "id": 1, "nama": "Makanan", "kind": "pengeluaran" }),
            json!({ "id": 2, "nama": "Minuman", "kind": "pengeluaran" }),
        ];

        let bca_qris = "Transaksi Berhasil\n01/12 16:40:12\nPembayaran QRIS\nMerchant\nKOPI KENANGAN\nBiaya Admin Rp 0,00\nTotal Bayar\nIDR 28.000,00\nSumber Dana myBCA";
        assert_eq!(extract_receipt_rupiah(bca_qris), Some(28_000));
        let d1 = parse_iphone_ingest(bca_qris, &accs, &cats, "2026-12-01", Some(1), None);
        assert_eq!(d1["jumlah_cents"], 2_800_000);
        assert_eq!(d1["akun_id"], 1);
        assert_eq!(d1["catatan"], "QRIS · KOPI KENANGAN");

        // Pastikan "BCA 2" diprioritaskan di atas "BCA" bila disebut eksplisit
        let siri = "beli kopi 22rb pakai BCA 2";
        let d2 = parse_iphone_ingest(siri, &accs, &cats, "2026-12-01", Some(1), None);
        assert_eq!(d2["jumlah_cents"], 2_200_000);
        assert_eq!(d2["akun_id"], 6);

        let spay = "Pembayaran Berhasil\nRp16.400\nKe Alfamart\nMetode Pembayaran ShopeePay";
        let d3 = parse_iphone_ingest(spay, &accs, &cats, "2026-12-01", Some(1), None);
        assert_eq!(d3["jumlah_cents"], 1_640_000);
        assert_eq!(d3["akun_id"], 3);
        assert_eq!(d3["catatan"], "Alfamart");
    }
}
