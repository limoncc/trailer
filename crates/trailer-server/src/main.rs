mod auth;
mod config;
mod daemon;
#[cfg(feature = "embed-frontend")]
mod embedded;
pub mod error;
mod routes;

use crate::auth::AuthState;
use axum::extract::State;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use clap::Parser as _;
use routes::{AppState, LttbCache};
use std::sync::Arc;
use std::time::Duration;
use tokio::signal;
use tokio::sync::{broadcast, mpsc, Mutex};
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};
use tracing::Level;
use trailer_core::ingest::run_ingestion_writer_with_taps;
use trailer_core::run_manager::RunManager;
use trailer_core::storage::new_sqlite_storage;
use trailer_core::taps::{SseTap, SummaryTap};

#[tokio::main]
async fn main() {
    let cli = config::Cli::parse();
    match cli.cmd {
        Some(config::Cmds::Start { pid_file, serve }) => daemon::start(pid_file.as_deref(), &serve),
        Some(config::Cmds::Status { pid_file, json, port }) => {
            daemon::status(pid_file.as_deref(), json, port)
        }
        Some(config::Cmds::Stop { all, pid_file, timeout, port }) => {
            daemon::stop(pid_file.as_deref(), timeout, port, all)
        }
        Some(config::Cmds::Logs { follow, lines, pid_file, port }) => {
            daemon::logs(follow, lines, pid_file.as_deref(), port)
        }
        // 显式 serve 子命令与裸 flag(向后兼容)都落到前台服务
        Some(config::Cmds::Serve(sa)) => run_serve(sa).await,
        None => run_serve(cli.serve).await,
    }
}

async fn run_serve(sa: config::ServeArgs) {
    let cfg = sa.load_from();
    // 持有 WorkerGuard, 保证文件日志 worker 线程存活(否则日志滞留通道被丢弃)
    let _log_guard = config::init_tracing(&cfg.log_dir);

    // Storage — explicit storage kind, or auto-detect PostgreSQL vs SQLite
    let store: Arc<dyn trailer_core::storage::Storage> = match cfg.storage.as_deref() {
        Some("file") => trailer_core::storage::new_file_storage(&cfg.data_dir)
            .await
            .expect("Failed to open file storage"),
        Some("pg") => {
            #[cfg(not(feature = "pg"))]
            {
                panic!("PostgreSQL support requires --features pg at compile time");
            }
            #[cfg(feature = "pg")]
            {
                open_pg_or_hint(&cfg.database_url).await
            }
        }
        Some("sqlite") => new_sqlite_storage(&cfg.database_url)
            .await
            .expect("Failed to open database"),
        _ => {
            if cfg.database_url.starts_with("postgres://")
                || cfg.database_url.starts_with("postgresql://")
            {
                #[cfg(not(feature = "pg"))]
                {
                    panic!("PostgreSQL support requires --features pg at compile time");
                }
                #[cfg(feature = "pg")]
                {
                    open_pg_or_hint(&cfg.database_url).await
                }
            } else {
                new_sqlite_storage(&cfg.database_url)
                    .await
                    .expect("Failed to open database")
            }
        }
    };

    // Ingestion channel
    let (tx, rx) = mpsc::channel::<Vec<trailer_core::domain::Envelope>>(10_000);
    let ingest_tx = Arc::new(tx);

    // Run manager
    let run_mgr = Arc::new(RunManager::new(store.clone(), Duration::from_secs(60)));

    // Auth (DB-backed)
    let auth = Arc::new(Mutex::new(AuthState::new(store.clone()).await));

    // SSE broadcast channel + taps
    let (sse_tx, _) = broadcast::channel(2048);
    let sse_tap = SseTap::new(sse_tx.clone());
    // Arc 共享:writer 消费它做增量 upsert;AppState 持有同一实例,
    // resume 截断续训时 reset 该 run 的内存状态(见 routes::resume_run)
    let summary_tap = std::sync::Arc::new(SummaryTap::new(store.clone()));
    let writer_summary_tap = summary_tap.clone();

    // Spawn writer background task with SSE + Summary taps
    // (handle 必须留存:优雅退出时 await 它 drain channel 内最后一批,见 main 尾部)
    let writer_store = store.clone();
    let writer_handle = tokio::spawn(async move {
        run_ingestion_writer_with_taps(
            rx,
            writer_store,
            vec![Box::new(writer_summary_tap), Box::new(sse_tap)],
        )
        .await;
    });

    // Heartbeat timeout checker:mark 意外中断(心跳停止)的 run 为 crashed
    let check_mgr = run_mgr.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            interval.tick().await;
            match check_mgr.check_timeouts().await {
                Ok(crashed) if crashed > 0 => {
                    tracing::warn!(crashed, "runs timed out and marked crashed");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("check_timeouts failed: {e}"),
            }
        }
    });

    let state = AppState {
        ingest_tx,
        store: store.clone(),
        run_manager: run_mgr,
        sse_tx,
        artifacts_dir: cfg.artifacts_dir.clone().into(),
        frontend_dir: cfg.frontend_dir.clone().into(),
        // TTL 30s > 前端 5s 轮询周期:10s 时「第 3 次轮询必过期」,大 run 冷查询
        // 每 10s 重演一次形成周期性卡顿;30s 把冷查摊薄到 1/6 轮询
        lttb_cache: Arc::new(Mutex::new(LttbCache::new(30, 500))),
        auth,
        danmaku_rl: Arc::new(Mutex::new(std::collections::HashMap::new())),
        summary_tap,
    };

    // HTTP 响应压缩(gzip/br):跳过 SSE 与已压缩的图像/音视频流,避免无效 CPU 开销
    let compression = CompressionLayer::new().compress_when(
        DefaultPredicate::new()
            .and(NotForContentType::new("video/"))
            .and(NotForContentType::new("audio/")),
    );

    // Build router
    let app = Router::new()
        .merge(routes::router())
        .fallback(get(frontend_fallback))
        .layer(compression)
        // 允许跨源访问(dev 5173 → server、localhost/127.0.0.1 互访),本地工具 permissive
        .layer(CorsLayer::permissive())
        // HTTP 请求访问日志(方法/路径/状态码/耗时);放最外层以覆盖 CORS preflight
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .with_state(state.clone());

    let addr = format!("{}:{}", cfg.host, cfg.port);
    // 带 http:// 前缀,日志里可直接点击/复制成 URL(% 走 Display,不带引号)
    tracing::info!(addr = %format!("http://{addr}"), "Trailer Server starting");

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    tracing::info!("Press Ctrl+C to stop");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .unwrap();

    // ── 优雅收尾:drop 掉本作用域持有的 AppState(含 ingest 发送端 Arc)。
    //    serve 完成后 Router 内克隆已随 future 丢弃,这里 drop 掉最后一个克隆
    //    → channel 关闭 → writer 把排队批次全部落库后自然退出
    //    (rx.recv() 空且关闭才返回 None)。不做这步,SIGTERM 退出会丢
    //    channel 内未落库的尾部数据。10s 超时兜底强退。
    drop(state);
    match tokio::time::timeout(Duration::from_secs(10), writer_handle).await {
        Ok(_) => tracing::info!("ingestion writer drained — final batches flushed"),
        Err(_) => tracing::warn!("ingestion writer drain timed out after 10s"),
    }
}

/// Wait for SIGINT (Ctrl+C) or SIGTERM
async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("Shutting down gracefully...");
}

/// 打开 PostgreSQL 存储;若数据库不存在则打印建库提示后退出。
#[cfg(feature = "pg")]
async fn open_pg_or_hint(url: &str) -> Arc<dyn trailer_core::storage::Storage> {
    match trailer_core::storage::new_pg_storage(url).await {
        Ok(store) => store,
        Err(e) => {
            if let Some(msg) = trailer_core::storage::is_database_missing_error(&e) {
                eprintln!("PostgreSQL database does not exist: {msg}");
                eprintln!();
                eprintln!("Create the empty database first (one-time setup):");
                eprintln!("  psql -U postgres -c \"CREATE DATABASE trailer_db OWNER trailer\"");
                eprintln!("Then re-run trailer-server. Tables are auto-migrated on first start.");
                std::process::exit(1);
            }
            panic!("Failed to open PostgreSQL database: {e}");
        }
    }
}

/// 前端静态文件服务:优先磁盘目录(开发热更新),其次编译时嵌入(feature),否则 404。
async fn frontend_fallback(uri: Uri, State(state): State<AppState>) -> Response {
    let dir = std::path::Path::new(&state.frontend_dir);
    if dir.join("index.html").exists() {
        serve_disk(dir, uri.path()).await
    } else {
        #[cfg(feature = "embed-frontend")]
        {
            embedded::serve(uri.path())
        }
        #[cfg(not(feature = "embed-frontend"))]
        {
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

/// 从磁盘读取前端文件;目录或未知路径 SPA fallback 到 index.html。
async fn serve_disk(dir: &std::path::Path, path: &str) -> Response {
    let rel = path.trim_start_matches('/');
    let candidate = if rel.is_empty() { "index.html" } else { rel };
    let file_path = dir.join(candidate);
    // 防路径穿越
    if !file_path.starts_with(dir) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Ok(data) = tokio::fs::read(&file_path).await {
        let mime = mime_guess::from_path(&candidate).first_or_octet_stream();
        // HTML 入口必须 no-cache;哈希不可变产物(_app/immutable/*)长缓存 1 年;其余缓存 1 小时
        let cache_control = if mime == "text/html" {
            "no-cache"
        } else if candidate.starts_with("_app/immutable/")
            || candidate.contains("/_app/immutable/")
        {
            "public, max-age=31536000, immutable"
        } else {
            "public, max-age=3600"
        };
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime.as_ref()),
                (header::CACHE_CONTROL, cache_control),
            ],
            data,
        )
            .into_response();
    }
    // SPA fallback:未知路径 → index.html
    if let Ok(index) = tokio::fs::read(dir.join("index.html")).await {
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/html"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            index,
        )
            .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn server_compiles() {
        assert_eq!(2 + 2, 4);
    }
}
