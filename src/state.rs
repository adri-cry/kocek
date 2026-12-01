use crate::error::{AppError, AppResult};
use minijinja::Environment;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub templates: Arc<Environment<'static>>,
}

fn static_version() -> String {
    let mut h = Sha256::new();
    for path in ["static/app.css", "static/app.js"] {
        if let Ok(bytes) = std::fs::read(path) {
            h.update(&bytes);
        }
    }
    hex::encode(h.finalize())[..8].to_string()
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub fn load_templates() -> AppResult<Environment<'static>> {
    let mut env = Environment::new();
    env.add_global("static_v", static_version());
    env.add_filter("urlencode", urlencode);
    env.add_filter("rupiah", crate::views::rupiah);
    env.add_filter("rupiah_short", crate::views::rupiah_short);
    env.add_filter("rupiah_int", crate::views::rupiah_int);
    env.add_filter("bulan_label", crate::time::bulan_label);
    env.add_filter("bulan_full", crate::time::bulan_label_full);
    env.add_filter("prev_month", crate::time::prev_month);
    env.add_filter("next_month", crate::time::next_month);
    let dir = std::path::Path::new("templates");
    if dir.exists() {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("html") {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                let source = std::fs::read_to_string(&path)?;
                env.add_template_owned(name, source).map_err(|e| AppError::internal(e.to_string()))?;
            }
        }
    }
    Ok(env)
}
