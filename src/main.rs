use axum::Router;
use kocek::db;
use kocek::routes;
use kocek::state::{self, AppState};
use tower_http::services::{ServeDir, ServeFile};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "kocek=info".into()))
        .init();

    let db_path = std::env::var("KOCEK_DB").unwrap_or_else(|_| "kocek.db".to_string());
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port: u16 = std::env::var("PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);

    let db = db::init_pool(&db_path).await?;
    let templates = state::load_templates()?;
    let state = AppState { db: db.clone(), templates: std::sync::Arc::new(templates) };

    // Jalankan pemeriksa jadwal berulang di latar belakang setiap 15 menit.
    let bg_db = db.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15 * 60));
        loop {
            ticker.tick().await;
            match routes::recurring::run_due_all(&bg_db).await {
                Ok(n) if n > 0 => tracing::info!(count = n, "jadwal berulang otomatis dicatat"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "gagal mengecek jadwal berulang otomatis"),
            }
        }
    });

    let app = Router::new()
        .route_service("/sw.js", ServeFile::new("static/sw.js"))
        .nest_service("/static", ServeDir::new("static"))
        .merge(routes::router())
        .with_state(state)
        .layer(axum::middleware::from_fn(routes::security_headers));

    let addr = format!("{}:{}", host, port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("Kocek Rust jalan di http://{} (DB: {})", addr, db_path);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    db.close().await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("Sinyal berhenti diterima, menutup server...");
}
