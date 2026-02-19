//! Static files serving module
//!
//! Handles serving static files with optional SPA support

use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
    Router,
};
use std::path::Path;
use tower::service_fn;
use tower_http::services::ServeDir;
use tracing::info;

use crate::config::StaticFilesConfig;
use crate::AppState;

/// Add static file routes to the router based on configuration
pub fn add_static_file_routes(
    mut app: Router<AppState>,
    static_files: &[StaticFilesConfig],
) -> Router<AppState> {
    for static_file in static_files.iter().filter(|s| s.enabled) {
        info!(
            "Serving static files from '{}' at '{}' (rewrite={})",
            static_file.assets, static_file.path, static_file.rewrite
        );

        if static_file.rewrite {
            let assets = static_file.assets.clone();
            let mount_path = static_file.path.clone();
            let mount_path_for_fallback = mount_path.clone();
            let index_path = Path::new(&assets).join("index.html");
            let fallback = service_fn(move |_req| {
                let index_path = index_path.clone();
                let mount_path = mount_path_for_fallback.clone();
                async move {
                    let response = match tokio::fs::read_to_string(&index_path).await {
                        Ok(contents) => {
                            let body = rewrite_absolute_paths(&contents, &mount_path);
                            (
                                StatusCode::OK,
                                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                                body,
                            )
                                .into_response()
                        }
                        Err(_) => (StatusCode::NOT_FOUND, "index.html not found").into_response(),
                    };
                    Ok::<_, std::convert::Infallible>(response)
                }
            });
            let service = ServeDir::new(&assets).fallback(fallback);
            app = app.nest_service(&mount_path, service);
        } else {
            let service = ServeDir::new(&static_file.assets);
            app = app.nest_service(&static_file.path, service);
        }
    }

    app
}

/// Rewrite absolute paths in HTML to include the mount path prefix
/// This is needed for SPAs served at sub-paths (e.g., /admin)
fn rewrite_absolute_paths(html: &str, mount_path: &str) -> String {
    let prefix = mount_path.trim_end_matches('/');
    if prefix.is_empty() || prefix == "/" {
        return html.to_string();
    }

    let replacements = [
        ("href=\"/", format!("href=\"{}/", prefix)),
        ("src=\"/", format!("src=\"{}/", prefix)),
        ("action=\"/", format!("action=\"{}/", prefix)),
        ("href='/'", format!("href='{}/", prefix)),
        ("src='/'", format!("src='{}/", prefix)),
        ("action='/'", format!("action='{}/", prefix)),
    ];

    let mut rewritten = html.to_string();
    for (from, to) in replacements {
        rewritten = rewritten.replace(from, &to);
    }
    rewritten
}
