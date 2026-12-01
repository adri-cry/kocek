use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::http::StatusCode;

#[derive(Debug)]
pub enum AppError {
    BadRequest(String),
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict(String),
    Internal(String),
}

impl AppError {
    pub fn bad(msg: impl Into<String>) -> Self { Self::BadRequest(msg.into()) }
    pub fn internal(msg: impl Into<String>) -> Self { Self::Internal(msg.into()) }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, title, message) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, "Permintaan tidak valid", m),
            Self::Unauthorized => return Redirect::to("/auth/login").into_response(),
            Self::Forbidden => (StatusCode::FORBIDDEN, "Akses ditolak", "Kamu tidak punya izin untuk membuka data ini.".to_string()),
            Self::NotFound => (StatusCode::NOT_FOUND, "Data tidak ditemukan", "Halaman atau catatan yang diminta tidak tersedia.".to_string()),
            Self::Conflict(m) => (StatusCode::CONFLICT, "Data bentrok", m),
            Self::Internal(m) => {
                tracing::error!(error = %m, "internal error");
                (StatusCode::INTERNAL_SERVER_ERROR, "Terjadi kesalahan", "Ada kendala di server lokal. Coba ulangi beberapa saat lagi.".to_string())
            }
        };
        (status, Html(format!(
            "<!doctype html><html lang=\"id\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{title} · Kocek</title>\
             <link rel=\"stylesheet\" href=\"/static/app.css\"></head>\
             <body class=\"error-body\">\
               <main class=\"error-shell\">\
                 <article class=\"card error-card\">\
                   <span class=\"badge badge-out\">Kode {code}</span>\
                   <h1>{title}</h1>\
                   <p class=\"lede\">{msg}</p>\
                   <div class=\"error-actions\">\
                     <button type=\"button\" class=\"btn btn-ghost\" onclick=\"history.back()\">Kembali</button>\
                     <a class=\"btn btn-accent\" href=\"/\">Ke Beranda</a>\
                   </div>\
                 </article>\
               </main>\
             </body></html>",
            code = status.as_u16(),
            title = escape(title),
            msg = escape(&message),
        )))
        .into_response()
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

macro_rules! impl_from_error {
    ($($t:ty),*) => { $(impl From<$t> for AppError {
        fn from(value: $t) -> Self { Self::Internal(value.to_string()) }
    })* };
}
impl_from_error!(sqlx::Error, minijinja::Error, std::io::Error);

pub type AppResult<T> = Result<T, AppError>;

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(m) | Self::Conflict(m) | Self::Internal(m) => write!(f, "{}", m),
            Self::Unauthorized => write!(f, "unauthorized"),
            Self::Forbidden => write!(f, "forbidden"),
            Self::NotFound => write!(f, "not found"),
        }
    }
}

impl std::error::Error for AppError {}
