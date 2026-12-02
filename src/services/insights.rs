//! Mesin analitik Tahap 2: Siklus Gajian, Safe-to-Spend Harian, 50/30/20,
//! Skor Kesehatan Finansial (0-100), Streak Pencatatan, dan Level Kekayaan Bersih.

use crate::db::{get_setting_cents, get_setting_str};
use crate::error::AppResult;
use crate::routes::settings::{KEY_GAJI, KEY_PAYDAY};
use crate::time::{add_months_clamped, parse_ymd, today_wib};
use chrono::{Datelike, Duration};
use serde_json::{Value, json};
use sqlx::SqlitePool;

const DEFAULT_GAJI_CENTS: i64 = 350_000_000;

/// Hitung rentang siklus gajian aktif `(mulai, selesai, total_hari, sisa_hari_termasuk_hari_ini)`.
/// `payday_day` di-clamp ke `1..=28` agar valid di semua bulan termasuk Februari.
pub fn payday_window(today_ymd: &str, payday_day: u32) -> (String, String, i64, i64) {
    let pday = payday_day.clamp(1, 28);
    let Some(today) = parse_ymd(today_ymd) else {
        return (today_ymd.to_string(), today_ymd.to_string(), 1, 1);
    };

    let this_month_payday_str = format!("{:04}-{:02}-{:02}", today.year(), today.month(), pday);
    let start_str = if today.day() >= pday {
        this_month_payday_str
    } else {
        add_months_clamped(&this_month_payday_str, -1)
    };
    let next_payday_str = add_months_clamped(&start_str, 1);

    let start_date = parse_ymd(&start_str).unwrap_or(today);
    let next_payday = parse_ymd(&next_payday_str).unwrap_or(today + Duration::days(30));
    let end_date = next_payday - Duration::days(1);
    let end_str = end_date.format("%Y-%m-%d").to_string();

    let total_days = ((end_date - start_date).num_days() + 1).max(1);
    let days_left = ((end_date - today).num_days() + 1).max(1);
    (start_str, end_str, total_days, days_left)
}

/// Hitung jumlah hari berturut-turut user mencatat transaksi (aktif jika catat hari ini atau kemarin).
pub fn compute_streak(dates_desc: &[String], today_ymd: &str) -> (i64, bool) {
    let Some(today) = parse_ymd(today_ymd) else {
        return (0, false);
    };
    let yesterday = today - Duration::days(1);
    let mut valid_dates = dates_desc
        .iter()
        .filter_map(|s| parse_ymd(s))
        .filter(|&d| d <= today);

    let Some(first) = valid_dates.next() else {
        return (0, false);
    };
    let logged_today = first == today;
    if first != today && first != yesterday {
        return (0, false);
    }

    let mut streak = 1i64;
    let mut prev = first;
    for d in valid_dates {
        if d == prev {
            continue;
        }
        if d == prev - Duration::days(1) {
            streak += 1;
            prev = d;
        } else {
            break;
        }
    }
    (streak, logged_today)
}

/// Tentukan level kekayaan bersih (Pemula -> Master) dan persentase menuju level berikutnya.
pub fn net_worth_tier(net_worth_cents: i64) -> (&'static str, u8, i64, Option<&'static str>) {
    const T1: i64 = 500_000_000;        // Rp 5 jt
    const T2: i64 = 2_500_000_000;      // Rp 25 jt
    const T3: i64 = 10_000_000_000;     // Rp 100 jt
    const T4: i64 = 50_000_000_000;     // Rp 500 jt

    let nw = net_worth_cents.max(0);
    if nw < T1 {
        let pct = (nw * 100 / T1).clamp(0, 100);
        ("Pemula", 1, pct, Some("Perintis (Rp 5 jt)"))
    } else if nw < T2 {
        let pct = ((nw - T1) * 100 / (T2 - T1)).clamp(0, 100);
        ("Perintis", 2, pct, Some("Mapan (Rp 25 jt)"))
    } else if nw < T3 {
        let pct = ((nw - T2) * 100 / (T3 - T2)).clamp(0, 100);
        ("Mapan", 3, pct, Some("Tangguh (Rp 100 jt)"))
    } else if nw < T4 {
        let pct = ((nw - T3) * 100 / (T4 - T3)).clamp(0, 100);
        ("Tangguh", 4, pct, Some("Master (Rp 500 jt)"))
    } else {
        ("Master", 5, 100, None)
    }
}

/// Input lengkap perhitungan skor kesehatan finansial 0-100.
pub struct HealthInput {
    pub masuk_cents: i64,
    pub keluar_cents: i64,
    pub keluar_anggaran_cents: i64,
    pub batas_siklus_cents: i64,
    pub tagihan_cicilan_bulan_cents: i64,
    pub sisa_cicilan_jatuh_tempo_cents: i64,
    pub sisa_utang_total_cents: i64,
    pub overdue_count: i64,
    pub kas_likuid_cents: i64,
    pub patokan_gaji_cents: i64,
}

/// Hitung skor kesehatan finansial 0-100 dari 4 pilar (masing-masing 0-25).
pub fn calc_health_score(inp: &HealthInput) -> Value {
    let acuan_masuk = inp.masuk_cents.max(inp.patokan_gaji_cents).max(1);

    // 1. Arus kas & rasio hemat siklus (0-25), termasuk sisa cicilan jatuh tempo siklus ini
    //    agar awal bulan sebelum bayar angsuran tidak memberi surplus semu.
    let beban_kas_siklus = inp
        .keluar_cents
        .saturating_add(inp.sisa_cicilan_jatuh_tempo_cents.max(0));
    let proyeksi_surplus = acuan_masuk - beban_kas_siklus;
    let skor_arus_kas = if inp.masuk_cents == 0 && beban_kas_siklus == 0 {
        15
    } else if proyeksi_surplus <= 0 {
        0
    } else {
        let target_hemat = (acuan_masuk / 5).max(1);
        ((proyeksi_surplus.saturating_mul(25)) / target_hemat).clamp(0, 25)
    };

    // 2. Disiplin anggaran belanja variabel (0-25)
    let cap = inp.batas_siklus_cents.max(1);
    let skor_anggaran = if inp.keluar_anggaran_cents <= cap {
        25
    } else {
        let over_pct = ((inp.keluar_anggaran_cents - cap).saturating_mul(100)) / cap;
        (25 - over_pct).clamp(0, 25)
    };

    // 3. Beban cicilan bulanan, rasio utang bersih & ketepatan waktu (0-25)
    let batas_cicilan_aman = (acuan_masuk * 30) / 100;
    let mut skor_cicilan =
        if inp.tagihan_cicilan_bulan_cents <= 0 && inp.sisa_utang_total_cents <= 0 {
            25
        } else if inp.tagihan_cicilan_bulan_cents <= 0 {
            22
        } else if inp.tagihan_cicilan_bulan_cents <= batas_cicilan_aman {
            let used = (inp.tagihan_cicilan_bulan_cents.saturating_mul(6))
                / batas_cicilan_aman.max(1);
            (24 - used).clamp(18, 24)
        } else {
            let over = ((inp.tagihan_cicilan_bulan_cents - batas_cicilan_aman)
                .saturating_mul(17))
                / batas_cicilan_aman.max(1);
            (17 - over).clamp(0, 17)
        };

    let utang_bersih = (inp.sisa_utang_total_cents - inp.kas_likuid_cents.max(0)).max(0);
    if utang_bersih >= acuan_masuk.saturating_mul(6) {
        skor_cicilan = skor_cicilan.min(4);
    } else if utang_bersih >= acuan_masuk.saturating_mul(3) {
        skor_cicilan = skor_cicilan.min(8);
    } else if utang_bersih > 0 {
        skor_cicilan = skor_cicilan.min(12);
    }
    if inp.overdue_count > 0 {
        skor_cicilan = (skor_cicilan - 15).max(0);
    }

    // 4. Cadangan kas bebas setelah kewajiban cicilan siklus berjalan (0-25, target >= 3x biaya rutin)
    let kas_bebas_siklus = inp.kas_likuid_cents - inp.sisa_cicilan_jatuh_tempo_cents.max(0);
    let biaya_hidup_acuan = inp.keluar_anggaran_cents.max((acuan_masuk * 60) / 100);
    let acuan_biaya_bulanan = biaya_hidup_acuan
        .saturating_add(inp.tagihan_cicilan_bulan_cents.max(0).min(acuan_masuk))
        .max(1);
    let target_darurat = acuan_biaya_bulanan.saturating_mul(3);
    let mut skor_cadangan = if kas_bebas_siklus <= 0 {
        0
    } else {
        ((kas_bebas_siklus.saturating_mul(25)) / target_darurat).clamp(0, 25)
    };
    if inp.sisa_utang_total_cents > inp.kas_likuid_cents {
        skor_cadangan = skor_cadangan.min(12);
    }

    let mut total = (skor_arus_kas + skor_anggaran + skor_cicilan + skor_cadangan).clamp(0, 100);
    // Selama cicilan kritis (0/25), ada tunggakan, atau total utang > kas likuid (kekayaan bersih negatif),
    // skor ditahan maksimal di level Waspada (< 60) agar tidak pernah berlabel Sehat/Prima.
    if skor_cicilan == 0
        || inp.overdue_count > 0
        || inp.sisa_utang_total_cents > inp.kas_likuid_cents
    {
        total = total.min(58);
    }

    let (predikat, tone) = if total >= 80 {
        ("Prima", "in")
    } else if total >= 60 {
        ("Sehat", "in")
    } else if total >= 40 {
        ("Waspada", "warn")
    } else {
        ("Perlu perhatian", "out")
    };

    let saran = if inp.overdue_count > 0 {
        "Ada angsuran cicilan lewat jatuh tempo. Prioritaskan pelunasan agar beban tidak menumpuk."
    } else if skor_cicilan == 0
        || (inp.sisa_utang_total_cents > inp.kas_likuid_cents && skor_arus_kas == 0)
    {
        "Beban cicilan dan total utang melampaui kas serta pemasukan bulanan. Tahan utang baru dan fokus lunasi cicilan terbesar."
    } else if inp.sisa_utang_total_cents > inp.kas_likuid_cents {
        "Total sisa utang masih lebih besar dari kas likuid. Jaga arus kas tetap surplus hingga kekayaan bersih kembali positif."
    } else if skor_cicilan < 15 {
        "Porsi cicilan bulanan melebihi batas ideal 30% pemasukan. Hindari cicilan baru sampai angsuran berjalan berkurang."
    } else if skor_anggaran < 18 {
        "Pengeluaran siklus ini melampaui batas anggaran. Tahan belanja keinginan sampai gajian berikutnya."
    } else if skor_cadangan < 12 {
        "Cadangan kas bebas belum mencapai 1,5x biaya bulanan. Sisihkan minimal 20% ke akun atau tujuan darurat."
    } else if skor_arus_kas < 15 {
        "Rasio tabungan periode ini masih tipis. Jaga pengeluaran harian di bawah batas aman."
    } else {
        "Arus kas, anggaran, dan cadanganmu terkendali dengan baik. Pertahankan ritme ini."
    };

    json!({
        "total": total,
        "predikat": predikat,
        "tone": tone,
        "saran": saran,
        "arus_kas": skor_arus_kas,
        "anggaran": skor_anggaran,
        "cicilan": skor_cicilan,
        "cadangan": skor_cadangan,
    })
}

/// Kumpulkan seluruh metrik pintar Tahap 2 untuk user yang sedang aktif.
pub async fn compute_user_insights(db: &SqlitePool, uid: i64) -> AppResult<Value> {
    let today = today_wib();
    let gaji_cents = get_setting_cents(db, uid, KEY_GAJI, DEFAULT_GAJI_CENTS).await;
    let payday_day: u32 = get_setting_str(db, uid, KEY_PAYDAY)
        .await
        .and_then(|s| s.parse().ok())
        .unwrap_or(1)
        .clamp(1, 28);

    let (cycle_start, cycle_end, days_total, days_left) = payday_window(&today, payday_day);

    // Total masuk & keluar sepanjang siklus gajian aktif.
    // Untuk Safe-to-Spend harian, pisahkan belanja variabel harian dari bayar cicilan / pos tabungan
    // supaya bayar angsuran bulanan di awal bulan tidak membuat jatah makan harian langsung minus.
    let (masuk_siklus, keluar_total_siklus): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN kind = 'pemasukan' THEN jumlah_cents ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN kind = 'pengeluaran' THEN jumlah_cents ELSE 0 END), 0) \
         FROM transactions WHERE user_id = ? AND tanggal >= ? AND tanggal <= ?",
    )
    .bind(uid)
    .bind(&cycle_start)
    .bind(&cycle_end)
    .fetch_one(db)
    .await?;

    let (keluar_sebelum_hari_ini, keluar_hari_ini): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN t.tanggal < ? THEN t.jumlah_cents ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN t.tanggal = ? THEN t.jumlah_cents ELSE 0 END), 0) \
         FROM transactions t \
         LEFT JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id \
         WHERE t.user_id = ? AND t.kind = 'pengeluaran' \
           AND t.tanggal >= ? AND t.tanggal <= ? \
           AND t.catatan NOT LIKE 'Bayar cicilan %' \
           AND COALESCE(c.bucket, 'kebutuhan') != 'tabungan'",
    )
    .bind(&today)
    .bind(&today)
    .bind(uid)
    .bind(&cycle_start)
    .bind(&cycle_end)
    .fetch_one(db)
    .await?;
    let keluar_harian_siklus = keluar_sebelum_hari_ini + keluar_hari_ini;
    let keluar_siklus = keluar_total_siklus;

    // Batas belanja siklus: pakai total limit budget bulan berjalan (atau bulan awal siklus), fallback 80% gaji
    let ym_today = &today[..7];
    let ym_start = &cycle_start[..7];
    let (limit_ym_today,): (i64,) =
        sqlx::query_as("SELECT COALESCE(SUM(limit_cents), 0) FROM budgets WHERE user_id = ? AND bulan = ?")
            .bind(uid)
            .bind(ym_today)
            .fetch_one(db)
            .await?;
    let (limit_ym_start,): (i64,) =
        sqlx::query_as("SELECT COALESCE(SUM(limit_cents), 0) FROM budgets WHERE user_id = ? AND bulan = ?")
            .bind(uid)
            .bind(ym_start)
            .fetch_one(db)
            .await?;

    let explicit_budget = limit_ym_today.max(limit_ym_start);
    let pakai_patokan_otomatis = explicit_budget <= 0;
    let batas_siklus_cents = if explicit_budget > 0 {
        explicit_budget
    } else {
        (gaji_cents * 80) / 100
    };

    let sisa_awal_hari = batas_siklus_cents - keluar_sebelum_hari_ini;
    let jatah_harian_cents = if sisa_awal_hari > 0 {
        sisa_awal_hari / days_left.max(1)
    } else {
        0
    };
    let sisa_hari_ini_cents = jatah_harian_cents - keluar_hari_ini;
    let sisa_siklus_cents = batas_siklus_cents - keluar_harian_siklus;

    // Rincian 50/30/20 dalam siklus aktif (pembayaran cicilan masuk pilar 20% kewajiban/tabungan)
    let bucket_rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT CASE WHEN t.catatan LIKE 'Bayar cicilan %' THEN 'tabungan' \
                     ELSE COALESCE(c.bucket, 'kebutuhan') END AS bkt, \
                COALESCE(SUM(t.jumlah_cents), 0) \
         FROM transactions t \
         LEFT JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id \
         WHERE t.user_id = ? AND t.kind = 'pengeluaran' AND t.tanggal >= ? AND t.tanggal <= ? \
         GROUP BY bkt",
    )
    .bind(uid)
    .bind(&cycle_start)
    .bind(&cycle_end)
    .fetch_all(db)
    .await?;

    let mut kebutuhan_cents = 0i64;
    let mut keinginan_cents = 0i64;
    let mut tabungan_tx_cents = 0i64;
    for (b, amt) in bucket_rows {
        match b.as_str() {
            "keinginan" => keinginan_cents += amt,
            "tabungan" => tabungan_tx_cents += amt,
            _ => kebutuhan_cents += amt,
        }
    }

    let (goal_topup_siklus,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(ABS(jumlah_cents)), 0) FROM transactions \
         WHERE user_id = ? AND kind = 'penyesuaian' AND jumlah_cents < 0 \
           AND catatan LIKE 'Tabung tujuan:%' AND tanggal >= ? AND tanggal <= ?",
    )
    .bind(uid)
    .bind(&cycle_start)
    .bind(&cycle_end)
    .fetch_one(db)
    .await?;

    let explicit_saved = tabungan_tx_cents + goal_topup_siklus;
    let net_surplus = (masuk_siklus - keluar_siklus).max(0);
    let tabungan_aktual_cents = explicit_saved.max(net_surplus);

    let patokan_503020 = gaji_cents.max(masuk_siklus).max(1);
    let target_kebutuhan = (patokan_503020 * 50) / 100;
    let target_keinginan = (patokan_503020 * 30) / 100;
    let target_tabungan = (patokan_503020 * 20) / 100;

    // Kekayaan bersih, cicilan & skor kesehatan
    let (saldo_akun,): (i64,) =
        sqlx::query_as("SELECT COALESCE(SUM(saldo_cents), 0) FROM accounts WHERE user_id = ?")
            .bind(uid)
            .fetch_one(db)
            .await?;
    let (saldo_goals,): (i64,) =
        sqlx::query_as("SELECT COALESCE(SUM(terkumpul_cents), 0) FROM goals WHERE user_id = ?")
            .bind(uid)
            .fetch_one(db)
            .await?;
    let (sisa_utang,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(MAX(jumlah_cents - paid_cents, 0)), 0) FROM installments WHERE user_id = ?",
    )
    .bind(uid)
    .fetch_one(db)
    .await?;
    let (sisa_piutang,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(MAX(jumlah_cents - dibayar_cents, 0)), 0) FROM receivables WHERE user_id = ?",
    )
    .bind(uid)
    .fetch_one(db)
    .await?;
    let (tagihan_cicilan_siklus, sisa_cicilan_jatuh_tempo, overdue_count): (i64, i64, i64) =
        sqlx::query_as(
            "SELECT COALESCE(SUM(CASE WHEN jatuh_tempo >= ? AND jatuh_tempo <= ? THEN jumlah_cents ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN jatuh_tempo <= ? THEN MAX(jumlah_cents - paid_cents, 0) ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN jatuh_tempo < ? AND paid_cents < jumlah_cents THEN 1 ELSE 0 END), 0) \
             FROM installments WHERE user_id = ?",
        )
        .bind(&cycle_start)
        .bind(&cycle_end)
        .bind(&cycle_end)
        .bind(&today)
        .bind(uid)
        .fetch_one(db)
        .await?;

    let kas_likuid = saldo_akun + saldo_goals;
    let net_worth_cents = kas_likuid + sisa_piutang - sisa_utang;
    let (tier_nama, tier_level, tier_pct, tier_next) = net_worth_tier(net_worth_cents);

    let health = calc_health_score(&HealthInput {
        masuk_cents: masuk_siklus,
        keluar_cents: keluar_siklus,
        keluar_anggaran_cents: keluar_harian_siklus,
        batas_siklus_cents,
        tagihan_cicilan_bulan_cents: tagihan_cicilan_siklus,
        sisa_cicilan_jatuh_tempo_cents: sisa_cicilan_jatuh_tempo,
        sisa_utang_total_cents: sisa_utang,
        overdue_count,
        kas_likuid_cents: kas_likuid,
        patokan_gaji_cents: gaji_cents,
    });

    // Streak pencatatan harian (ambil maksimal 400 tanggal unik terakhir)
    let tx_dates: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT tanggal FROM transactions WHERE user_id = ? ORDER BY tanggal DESC LIMIT 400",
    )
    .bind(uid)
    .fetch_all(db)
    .await?;
    let date_vec: Vec<String> = tx_dates.into_iter().map(|(d,)| d).collect();
    let (streak_days, logged_today) = compute_streak(&date_vec, &today);

    Ok(json!({
        "payday_day": payday_day,
        "cycle_start": cycle_start,
        "cycle_end": cycle_end,
        "days_total": days_total,
        "days_left": days_left,
        "batas_siklus_cents": batas_siklus_cents,
        "pakai_patokan_otomatis": pakai_patokan_otomatis,
        "masuk_siklus_cents": masuk_siklus,
        "keluar_siklus_cents": keluar_siklus,
        "keluar_hari_ini_cents": keluar_hari_ini,
        "sisa_siklus_cents": sisa_siklus_cents,
        "jatah_harian_cents": jatah_harian_cents,
        "sisa_hari_ini_cents": sisa_hari_ini_cents,
        "rule_503020": {
            "patokan_cents": patokan_503020,
            "kebutuhan_cents": kebutuhan_cents,
            "kebutuhan_target_cents": target_kebutuhan,
            "kebutuhan_pct": ((kebutuhan_cents.saturating_mul(100)) / patokan_503020).clamp(0, 999),
            "keinginan_cents": keinginan_cents,
            "keinginan_target_cents": target_keinginan,
            "keinginan_pct": ((keinginan_cents.saturating_mul(100)) / patokan_503020).clamp(0, 999),
            "tabungan_cents": tabungan_aktual_cents,
            "tabungan_target_cents": target_tabungan,
            "tabungan_pct": ((tabungan_aktual_cents.saturating_mul(100)) / patokan_503020).clamp(0, 999),
        },
        "health": health,
        "streak_days": streak_days,
        "logged_today": logged_today,
        "kas_likuid_cents": kas_likuid,
        "sisa_utang_cents": sisa_utang,
        "net_worth_cents": net_worth_cents,
        "tier": {
            "nama": tier_nama,
            "level": tier_level,
            "pct": tier_pct,
            "next": tier_next,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::{HealthInput, calc_health_score, compute_streak, net_worth_tier, payday_window};

    #[test]
    fn payday_window_handles_day_1_and_day_25() {
        let (s, e, tot, left) = payday_window("2026-12-01", 1);
        assert_eq!(s, "2026-12-01");
        assert_eq!(e, "2026-12-31");
        assert_eq!(tot, 31);
        assert_eq!(left, 31);

        let (s2, e2, tot2, left2) = payday_window("2026-12-01", 25);
        assert_eq!(s2, "2026-11-25");
        assert_eq!(e2, "2026-12-24");
        assert_eq!(tot2, 30);
        assert_eq!(left2, 24);

        let (s3, e3, _, left3) = payday_window("2026-12-25", 25);
        assert_eq!(s3, "2026-12-25");
        assert_eq!(e3, "2027-01-24");
        assert_eq!(left3, 31);
    }

    #[test]
    fn streak_counts_consecutive_days_including_yesterday() {
        let d1 = vec![
            "2026-12-01".to_string(),
            "2026-11-30".to_string(),
            "2026-11-29".to_string(),
            "2026-11-27".to_string(),
        ];
        assert_eq!(compute_streak(&d1, "2026-12-01"), (3, true));

        let d2 = vec!["2026-11-30".to_string(), "2026-11-29".to_string()];
        assert_eq!(compute_streak(&d2, "2026-12-01"), (2, false));

        let broken = vec!["2026-11-28".to_string()];
        assert_eq!(compute_streak(&broken, "2026-12-01"), (0, false));
    }

    #[test]
    fn net_worth_tiers_progress_smoothly() {
        let (nama, lvl, pct, next) = net_worth_tier(250_000_000); // Rp 2,5 jt
        assert_eq!((nama, lvl, pct), ("Pemula", 1, 50));
        assert!(next.is_some());

        let (m_nama, m_lvl, m_pct, m_next) = net_worth_tier(60_000_000_000); // Rp 600 jt
        assert_eq!((m_nama, m_lvl, m_pct, m_next), ("Master", 5, 100, None));
    }

    #[test]
    fn health_score_penalizes_overdue_and_rewards_surplus() {
        let prima = calc_health_score(&HealthInput {
            masuk_cents: 1_000_000_000, // masuk 10 jt
            keluar_cents: 600_000_000,  // keluar 6 jt
            keluar_anggaran_cents: 600_000_000,
            batas_siklus_cents: 800_000_000, // budget 8 jt
            tagihan_cicilan_bulan_cents: 0,
            sisa_cicilan_jatuh_tempo_cents: 0,
            sisa_utang_total_cents: 0,
            overdue_count: 0,
            kas_likuid_cents: 2_000_000_000, // kas 20 jt (> 3x keluar)
            patokan_gaji_cents: 1_000_000_000,
        });
        assert_eq!(prima["total"], 100);
        assert_eq!(prima["predikat"], "Prima");

        let telat = calc_health_score(&HealthInput {
            masuk_cents: 500_000_000,
            keluar_cents: 600_000_000,
            keluar_anggaran_cents: 600_000_000,
            batas_siklus_cents: 400_000_000,
            tagihan_cicilan_bulan_cents: 200_000_000,
            sisa_cicilan_jatuh_tempo_cents: 200_000_000,
            sisa_utang_total_cents: 1_000_000_000,
            overdue_count: 1,
            kas_likuid_cents: 50_000_000,
            patokan_gaji_cents: 500_000_000,
        });
        assert!(telat["total"].as_i64().unwrap() < 40);
    }

    #[test]
    fn health_score_never_marks_heavy_debt_or_negative_net_worth_healthy() {
        // Awal bulan gajian: masuk 4,11 jt, belanja harian baru 641 rb, tapi cicilan bulan ini 8,2 jt & utang 28 jt.
        let utang_berat = calc_health_score(&HealthInput {
            masuk_cents: 411_669_600,
            keluar_cents: 64_154_900,
            keluar_anggaran_cents: 64_154_900,
            batas_siklus_cents: 280_000_000,
            tagihan_cicilan_bulan_cents: 820_110_600,
            sisa_cicilan_jatuh_tempo_cents: 820_110_600,
            sisa_utang_total_cents: 2_798_174_300,
            overdue_count: 0,
            kas_likuid_cents: 738_626_500,
            patokan_gaji_cents: 350_000_000,
        });
        assert!(utang_berat["total"].as_i64().unwrap() < 40);
        assert_eq!(utang_berat["predikat"], "Perlu perhatian");
        assert_eq!(utang_berat["arus_kas"], 0);
        assert_eq!(utang_berat["anggaran"], 25);
        assert_eq!(utang_berat["cicilan"], 0);
        assert_eq!(utang_berat["cadangan"], 0);
        let saran = utang_berat["saran"].as_str().unwrap().to_lowercase();
        assert!(saran.contains("cicilan") && saran.contains("utang"));

        // Cicilan bulanan aman (20% gaji) namun total utang > kas likuid (kekayaan bersih negatif).
        let nw_negatif = calc_health_score(&HealthInput {
            masuk_cents: 1_000_000_000,
            keluar_cents: 300_000_000,
            keluar_anggaran_cents: 300_000_000,
            batas_siklus_cents: 800_000_000,
            tagihan_cicilan_bulan_cents: 200_000_000,
            sisa_cicilan_jatuh_tempo_cents: 200_000_000,
            sisa_utang_total_cents: 2_800_000_000,
            overdue_count: 0,
            kas_likuid_cents: 1_200_000_000,
            patokan_gaji_cents: 1_000_000_000,
        });
        assert!(nw_negatif["total"].as_i64().unwrap() <= 58);
        assert_eq!(nw_negatif["predikat"], "Waspada");
    }
}
