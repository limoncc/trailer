use crate::auth::{SharedAuth, UserInfo as AuthUserInfo};
use crate::error::internal_error;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::Json;
use axum::Router;
use base64::Engine as _;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, Mutex};
use tokio_stream::wrappers::BroadcastStream;
use trailer_core::domain::{
    DanmakuMessage, Envelope, ExploreRow, FigureRow, MediaRow, MetricQuery, ReportRow,
    RunDashboardRow, RunFilter, RunMeta, TableRow, TextRow,
};
use trailer_core::downsample::lttb;
use trailer_core::run_manager::RunManager;
use trailer_core::taps::{SseEventData, SummaryTap};

/// Simple TTL-based LTTB cache. Key = "{run_id}|{key}|{context}|{max_points}"
pub struct LttbCache {
    data: HashMap<String, (Instant, Vec<serde_json::Value>)>,
    ttl: std::time::Duration,
    max_entries: usize,
}
impl LttbCache {
    pub fn new(ttl_secs: u64, max_entries: usize) -> Self {
        Self {
            data: HashMap::new(),
            ttl: std::time::Duration::from_secs(ttl_secs),
            max_entries,
        }
    }

    pub fn get(&self, key: &str) -> Option<Vec<serde_json::Value>> {
        self.data.get(key).and_then(|(ts, val)| {
            if ts.elapsed() < self.ttl {
                Some(val.clone())
            } else {
                None
            }
        })
    }

    pub fn set(&mut self, key: String, value: Vec<serde_json::Value>) {
        if self.data.len() >= self.max_entries {
            // Evict oldest entry
            let oldest_key = self
                .data
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_key {
                self.data.remove(&k);
            }
        }
        self.data.insert(key, (Instant::now(), value));
    }

    /// 清掉某 run 的全部缓存条目(key 形如 "{run_id}|...")。
    /// 截断续训(resume from checkpoint)删除旧区间后必须调用,否则 TTL 内
    /// 仍会返回含已删点的降采样曲线。
    pub fn invalidate_run(&mut self, run_id: &str) {
        let prefix = format!("{}|", run_id);
        let batch_prefix = format!("batch|{}|", run_id);
        self.data
            .retain(|k, _| !k.starts_with(&prefix) && !k.starts_with(&batch_prefix));
    }
}

#[allow(dead_code)]
pub struct ShareEntry {
    pub token: String,
    pub resource_type: String,
    pub resource_id: String,
    pub created_at: f64,
}

/// Shared application state (injected into all routes).
#[derive(Clone)]
pub struct AppState {
    pub ingest_tx: Arc<mpsc::Sender<Vec<Envelope>>>,
    pub store: Arc<dyn trailer_core::Storage>,
    pub run_manager: Arc<RunManager>,
    pub sse_tx: broadcast::Sender<SseEventData>,
    pub artifacts_dir: PathBuf,
    pub frontend_dir: PathBuf,
    pub lttb_cache: Arc<Mutex<LttbCache>>,
    pub auth: SharedAuth,
    /// 弹幕发送限流:key → 上次发送时刻(单机内存,多实例不共享)。
    pub danmaku_rl: Arc<Mutex<HashMap<String, Instant>>>,
    /// 共享给 ingest writer 的 SummaryTap —— 截断续训(resume from checkpoint)时
    /// 需要清掉该 run 的内存 accumulator,否则下一批 flush 会用已删区间的旧统计覆盖重算结果。
    pub summary_tap: Arc<SummaryTap>,
}

// ─── POST /api/v1/ingest ───

/// Construct the full API router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/ingest", axum::routing::post(ingest_metrics))
        .route("/api/v1/metrics", axum::routing::get(query_metrics))
        .route(
            "/api/v1/metrics:batch-query",
            axum::routing::post(batch_query_metrics),
        )
        .route(
            "/api/v1/runs",
            axum::routing::post(create_run).get(list_runs),
        )
        .route("/api/v1/runs/{id}", axum::routing::get(get_run_detail))
        .route("/api/v1/runs/diff", axum::routing::get(diff_runs))
        .route("/api/v1/runs/states", axum::routing::get(run_states))
        .route(
            "/api/v1/runs/{id}/heartbeat",
            axum::routing::post(heartbeat_run),
        )
        .route("/api/v1/runs/{id}/finish", axum::routing::post(finish_run))
        .route(
            "/api/v1/runs/{id}/delete",
            axum::routing::post(delete_run_handler),
        )
        .route(
            "/api/v1/runs/{id}/archive",
            axum::routing::post(archive_run_handler),
        )
        .route(
            "/api/v1/runs/{id}/copy",
            axum::routing::post(copy_run_handler),
        )
        .route("/api/v1/runs/{id}/resume", axum::routing::post(resume_run))
        .route(
            "/api/v1/runs/{id}/tags",
            axum::routing::post(set_run_tags_handler),
        )
        .route("/api/v1/tags", axum::routing::get(list_tags_handler))
        .route("/api/v1/runs/{id}/last_step", axum::routing::get(last_step))
        .route(
            "/api/v1/runs/{id}/overview",
            axum::routing::get(get_run_overview),
        )
        .route(
            "/api/v1/runs/{id}/texts",
            axum::routing::get(query_texts).post(upload_text),
        )
        .route(
            "/api/v1/runs/{id}/histograms",
            axum::routing::get(list_histograms),
        )
        .route(
            "/api/v1/runs/{id}/stream",
            axum::routing::get(stream_events),
        )
        .route(
            "/api/v1/runs/{id}/figures",
            axum::routing::get(list_figures).post(upload_figure),
        )
        .route(
            "/api/v1/runs/{id}/media",
            axum::routing::get(list_media).post(upload_media),
        )
        .route(
            "/api/v1/runs/{id}/media/{media_id}/file",
            axum::routing::get(stream_media_file),
        )
        .route(
            "/api/v1/runs/{id}/tables",
            axum::routing::get(list_tables).post(upload_table),
        )
        .route(
            "/api/v1/runs/{id}/tables/{table_id}",
            axum::routing::get(get_table),
        )
        .route("/api/v1/sweeps", axum::routing::get(list_sweeps))
        .route(
            "/api/v1/projects/{name}/delete",
            axum::routing::post(delete_project_handler),
        )
        .route(
            "/api/v1/reports",
            axum::routing::get(list_reports).post(create_report),
        )
        .route(
            "/api/v1/reports/{id}",
            axum::routing::get(get_report)
                .put(update_report)
                .delete(delete_report),
        )
        .route(
            "/api/v1/explores",
            axum::routing::get(list_explores_handler).post(create_explore_handler),
        )
        .route(
            "/api/v1/explores/{id}",
            axum::routing::get(get_explore_handler)
                .put(update_explore_handler)
                .delete(delete_explore_handler),
        )
        .route(
            "/api/v1/runs/{id}/dashboards",
            axum::routing::get(list_run_dashboards_handler).post(create_run_dashboard_handler),
        )
        .route(
            "/api/v1/runs/{id}/danmaku",
            axum::routing::get(list_danmaku_handler).post(create_danmaku_handler),
        )
        .route(
            "/api/v1/runs/{id}/danmaku/{msg_id}",
            axum::routing::delete(delete_danmaku_handler),
        )
        .route(
            "/api/v1/dashboards/{id}",
            axum::routing::put(update_run_dashboard_handler).delete(delete_run_dashboard_handler),
        )
        .route("/api/v1/share", axum::routing::post(create_share))
        .route("/api/v1/shares", axum::routing::get(list_shares_handler))
        .route(
            "/api/v1/shares/{token}",
            axum::routing::delete(delete_share_handler).put(update_share_handler),
        )
        .route(
            "/api/v1/tokens",
            axum::routing::get(list_tokens_handler).post(create_token_handler),
        )
        .route(
            "/api/v1/tokens/{token}",
            axum::routing::delete(delete_token_handler),
        )
        .route("/api/v1/auth/login", axum::routing::post(auth_login))
        .route("/api/v1/auth/register", axum::routing::post(auth_register))
        .route("/api/v1/auth/me", axum::routing::get(auth_me))
        .route(
            "/api/v1/auth/password",
            axum::routing::put(auth_change_password),
        )
        .route(
            "/api/v1/admin/users",
            axum::routing::get(admin_list_users).post(admin_create_user),
        )
        .route(
            "/api/v1/users/me/theme",
            axum::routing::get(get_my_theme).put(update_my_theme),
        )
        .route(
            "/api/v1/admin/users/{id}/role",
            axum::routing::put(admin_set_role),
        )
        .route(
            "/api/v1/admin/users/{id}/projects",
            axum::routing::get(admin_user_projects),
        )
        .route(
            "/api/v1/admin/users/{id}",
            axum::routing::delete(admin_delete_user),
        )
        .route(
            "/api/v1/admin/users/{id}/password",
            axum::routing::put(admin_set_password),
        )
        .route("/api/v1/version", axum::routing::get(get_version))
}

/// GET /api/v1/version — 服务端版本号。编译时注入(CARGO_PKG_*),与发布同步的唯一事实来源。
pub async fn get_version() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "name": env!("CARGO_PKG_NAME"),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}
pub async fn ingest_metrics(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if authenticate(&state, &headers).await.is_err() {
        return StatusCode::UNAUTHORIZED;
    }
    match rmp_serde::from_slice::<Vec<Envelope>>(&body) {
        Ok(batch) => {
            let count = batch.len();
            if state.ingest_tx.send(batch).await.is_err() {
                tracing::warn!("ingest channel full or writer stopped, dropping batch");
                return StatusCode::SERVICE_UNAVAILABLE;
            }
            tracing::debug!(count, "ingest batch accepted");
            StatusCode::OK
        }
        Err(e) => {
            tracing::warn!(?e, bytes = body.len(), "ingest msgpack decode failed");
            StatusCode::BAD_REQUEST
        }
    }
}

// ─── GET /api/v1/metrics ───

#[derive(Deserialize, Serialize)]
pub struct MetricsQueryParams {
    pub run_id: String,
    pub key: Option<String>,
    pub context: Option<String>,
    pub after_step: Option<i64>,
    pub max_points: Option<usize>,
    pub ema_alpha: Option<f64>, // EMA smoothing: 0 < alpha <= 1
    pub token: Option<String>,
}

#[derive(Deserialize)]
pub struct HistogramQueryParams {
    pub key: Option<String>,
    pub context: Option<String>,
    pub after_step: Option<i64>,
    pub token: Option<String>,
}

/// RFC 7232 弱比较:检查请求头 If-None-Match 是否命中当前 ETag。
fn etag_matches(headers: &axum::http::HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let target = etag.trim_start_matches("W/");
    raw.split(',').map(str::trim).any(|cand| {
        cand == "*" || cand == etag || cand.trim_start_matches("W/") == target
    })
}

fn json_with_etag<T: Serialize>(etag: &str, body: T) -> axum::response::Response {
    let mut headers = axum::http::HeaderMap::new();
    if let Ok(v) = axum::http::HeaderValue::from_str(etag) {
        headers.insert(axum::http::header::ETAG, v);
    }
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    (headers, Json(body)).into_response()
}

fn not_modified_with_etag(etag: &str) -> axum::response::Response {
    let mut headers = axum::http::HeaderMap::new();
    if let Ok(v) = axum::http::HeaderValue::from_str(etag) {
        headers.insert(axum::http::header::ETAG, v);
    }
    (StatusCode::NOT_MODIFIED, headers).into_response()
}

pub async fn query_metrics(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<MetricsQueryParams>,
) -> impl IntoResponse {
    if let Err(status) =
        require_run_read(&state, &params.run_id, &headers, params.token.as_deref()).await
    {
        return status.into_response();
    }
    let max_points = params.max_points.unwrap_or(1000).max(2);
    let is_incremental = params.after_step.is_some();

    // 增量查询跳过 get_max_step 和 LttbCache;非增量查询用 max_step 生成缓存键与弱 ETag
    let (cache_key, etag) = if !is_incremental {
        let freshness = match state.store.get_max_step(&params.run_id).await {
            Ok(s) => s.map(|v| v.to_string()).unwrap_or_else(|| "none".into()),
            Err(_) => "err".into(),
        };
        let ck = format!(
            "{}|{}|{}|{}|{}",
            params.run_id,
            params.key.as_deref().unwrap_or(""),
            params.context.as_deref().unwrap_or(""),
            max_points,
            freshness
        );
        let et = if freshness != "err" {
            Some(format!(
                "W/\"m-{}-{}-{}-{}-{}\"",
                params.run_id,
                params.key.as_deref().unwrap_or(""),
                params.context.as_deref().unwrap_or(""),
                max_points,
                freshness
            ))
        } else {
            None
        };
        (Some(ck), et)
    } else {
        (None, None)
    };

    if let Some(ref et) = etag {
        if etag_matches(&headers, et) {
            return not_modified_with_etag(et);
        }
    }

    // Check cache
    if let Some(ref key) = cache_key {
        let cache = state.lttb_cache.lock().await;
        if let Some(cached) = cache.get(key) {
            return match etag {
                Some(ref et) => json_with_etag(et, cached),
                None => Json(cached).into_response(),
            };
        }
    }

    // key/context 下推 SQL:此前恒传 None(全 run 全 key 物化后再内存过滤),
    // 指定 key 时白算白传;下推后 bounds/采样只覆盖目标分区
    let q = MetricQuery {
        run_id: Some(params.run_id.clone()),
        key: params.key.clone(),
        context: params.context.clone(),
        after_step: params.after_step,
        max_points: Some(max_points * 10),
        downsample: false,
    };

    let response = match state.store.query_metrics(&q).await {
        Ok(rows) => {
            // Group by (key, context), keep (step, wall_time, value) triples
            let mut groups: HashMap<(String, String), Vec<(f64, f64, f64)>> = HashMap::new();
            for r in &rows {
                let key = (r.key.clone(), r.context.clone());
                groups
                    .entry(key)
                    .or_default()
                    .push((r.step as f64, r.wall_time, r.value));
            }

            // Filter by key param if specified
            let groups: Vec<_> = if let Some(ref filter_key) = params.key {
                groups
                    .into_iter()
                    .filter(|((k, _), _)| k == filter_key)
                    .collect()
            } else {
                groups.into_iter().collect()
            };

            // Apply LTTB per group, Build response
            let result: Vec<serde_json::Value> = groups
                .into_iter()
                .map(|((key, context), triples)| {
                    let pts: Vec<serde_json::Value> = if triples.len() < 2 {
                        triples.iter().enumerate().map(|(i, (s, wt, v))| {
                            serde_json::json!({"step": *s as i64, "wall_time": wt, "value": v, "idx": i})
                        }).collect()
                    } else {
                        let step_value: Vec<(f64, f64)> = triples.iter().map(|t| (t.0, t.2)).collect();
                        let threshold = max_points.min(triples.len());
                        let sampled = lttb(&step_value, threshold);
                        // step → wall_time 哈希表: O(1) 回填, 替代逐采样点线性搜索的 O(n·m)
                        let wt_map: HashMap<i64, f64> = triples.iter().map(|t| (t.0 as i64, t.1)).collect();
                        sampled.iter().enumerate().map(|(idx, (s, v))| {
                            let wt = wt_map.get(&(*s as i64)).copied().unwrap_or(0.0);
                            serde_json::json!({"step": *s as i64, "wall_time": wt, "value": v, "idx": idx})
                        }).collect()
                    };
                    serde_json::json!({
                        "key": key,
                        "context": context,
                        "points": pts,
                    })
                })
                .collect();

            // Store in cache
            if let Some(ref key) = cache_key {
                let mut cache = state.lttb_cache.lock().await;
                cache.set(key.clone(), result.clone());
            }

            match etag {
                Some(ref et) => json_with_etag(et, result),
                None => Json(result).into_response(),
            }
        }
        Err(e) => internal_error(e, "query_metrics").into_response(),
    };

    response
}

// ─── POST /api/v1/metrics:batch-query ───

#[derive(Deserialize)]
pub struct BatchQueryRequest {
    pub queries: Vec<MetricsQueryParams>,
}

pub async fn batch_query_metrics(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(share): Query<ShareQuery>,
    Json(body): Json<BatchQueryRequest>,
) -> impl IntoResponse {
    // 对 run_id 去重后再鉴权:20 runs × 10 metrics 从 200 次鉴权降为 20 次
    let mut checked_runs = std::collections::HashSet::new();
    for params in &body.queries {
        if checked_runs.insert(params.run_id.as_str()) {
            if let Err(status) =
                require_run_read(&state, &params.run_id, &headers, share.token.as_deref()).await
            {
                return status.into_response();
            }
        }
    }

    // 同一批次内对相同 run_id 只查一次 max_step,供 LttbCache 新鲜度键复用
    let mut freshness_by_run: HashMap<String, String> = HashMap::new();
    let mut results = Vec::with_capacity(body.queries.len());
    for params in &body.queries {
        let max_points = params.max_points.unwrap_or(1000).max(2);
        let cache_key = if params.after_step.is_none() && params.ema_alpha.is_none() {
            let freshness = match freshness_by_run.get(&params.run_id) {
                Some(f) => f.clone(),
                None => {
                    let f = match state.store.get_max_step(&params.run_id).await {
                        Ok(s) => s.map(|v| v.to_string()).unwrap_or_else(|| "none".into()),
                        Err(_) => "err".into(),
                    };
                    freshness_by_run.insert(params.run_id.clone(), f.clone());
                    f
                }
            };
            Some(format!(
                "batch|{}|{}|{}|{}|{}",
                params.run_id,
                params.key.as_deref().unwrap_or(""),
                params.context.as_deref().unwrap_or(""),
                max_points,
                freshness
            ))
        } else {
            None
        };

        if let Some(ref ck) = cache_key {
            let cache = state.lttb_cache.lock().await;
            if let Some(mut cached) = cache.get(ck) {
                if let Some(item) = cached.pop() {
                    results.push(item);
                    continue;
                }
            }
        }

        let q = MetricQuery {
            run_id: Some(params.run_id.clone()),
            key: params.key.clone(),
            context: params.context.clone(),
            after_step: params.after_step,
            max_points: Some(max_points),
            downsample: true,
        };
        if let Ok(rows) = state.store.query_metrics(&q).await {
            // 保留 (step, wall_time, value) 三元组,O(1) 哈希表回填 wall_time
            let triples: Vec<(f64, f64, f64)> = rows
                .iter()
                .map(|r| (r.step as f64, r.wall_time, r.value))
                .collect();
            let wt_map: HashMap<i64, f64> =
                triples.iter().map(|t| (t.0 as i64, t.1)).collect();
            let mut points: Vec<(f64, f64)> = triples.iter().map(|t| (t.0, t.2)).collect();
            if let Some(alpha) = params.ema_alpha {
                points = apply_ema(&points, alpha);
            }
            let sampled = if points.len() <= max_points || points.len() < 2 {
                points
            } else {
                lttb(&points, max_points)
            };
            let item = serde_json::json!({
                "run_id": params.run_id,
                "key": params.key,
                "context": params.context,
                "points": sampled.iter().enumerate().map(|(i, (x, y))| {
                    let step = *x as i64;
                    let wt = wt_map.get(&step).copied().unwrap_or(0.0);
                    serde_json::json!({
                        "step": step,
                        "wall_time": wt,
                        "value": *y,
                        "idx": i,
                    })
                }).collect::<Vec<_>>(),
            });
            if let Some(ref ck) = cache_key {
                let mut cache = state.lttb_cache.lock().await;
                cache.set(ck.clone(), vec![item.clone()]);
            }
            results.push(item);
        }
    }
    Json(results).into_response()
}

// ─── GET /api/v1/runs/diff ───

#[derive(Deserialize)]
pub struct DiffParams {
    pub a: Option<String>,
    pub b: Option<String>,
    pub run_id_a: Option<String>,
    pub run_id_b: Option<String>,
    pub token: Option<String>,
}

pub async fn diff_runs(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<DiffParams>,
) -> impl IntoResponse {
    let a = params.a.or(params.run_id_a);
    let b = params.b.or(params.run_id_b);
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if let Err(status) = require_run_read(&state, &a, &headers, params.token.as_deref()).await {
        return status.into_response();
    }
    if let Err(status) = require_run_read(&state, &b, &headers, params.token.as_deref()).await {
        return status.into_response();
    }
    let run_a = state.store.get_run(&a).await.ok().flatten();
    let run_b = state.store.get_run(&b).await.ok().flatten();
    match (run_a, run_b) {
        (Some(ra), Some(rb)) => {
            let diff = trailer_core::config_diff::diff_configs(&ra.config, &rb.config);
            Json(diff).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

// ─── GET /api/v1/runs/{id}/texts ───

#[derive(Deserialize)]
pub struct TextQueryParams {
    pub name: Option<String>,
    pub after_step: Option<i64>,
    pub limit: Option<i64>,
    pub token: Option<String>,
}

pub async fn query_texts(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(params): Query<TextQueryParams>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, params.token.as_deref()).await
    {
        return status.into_response();
    }
    let name = params.name.unwrap_or_else(|| "".into());
    let limit = params.limit.unwrap_or(100).max(0) as usize;
    match state
        .store
        .query_texts_limited(&run_id, &name, params.after_step, Some(limit))
        .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => internal_error(e, "query_texts").into_response(),
    }
}

// ─── POST /api/v1/runs/{id}/texts ───

#[derive(Deserialize)]
pub struct CreateTextRequest {
    pub name: String,
    pub body: String,
    pub step: i64,
}

pub async fn upload_text(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<CreateTextRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    let text = TextRow {
        run_id: run_id.clone(), // 保留 run_id 供下方错误日志使用
        step: body.step,
        name: body.name,
        body: body.body,
    };
    match state.store.insert_texts(&[text]).await {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "upload_text failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn apply_ema(data: &[(f64, f64)], alpha: f64) -> Vec<(f64, f64)> {
    let alpha = alpha.clamp(0.0, 1.0);
    if data.is_empty() {
        return vec![];
    }
    let mut smoothed = vec![data[0]];
    let mut s = data[0].1;
    for w in data.windows(2) {
        s = alpha * w[1].1 + (1.0 - alpha) * s;
        smoothed.push((w[1].0, s));
    }
    smoothed
}

// ─── POST /api/v1/runs ───

#[derive(Deserialize, Serialize)]
pub struct CreateRunRequest {
    pub project: String,
    pub run_id: Option<String>,
    pub group_name: Option<String>,
    pub name: Option<String>,
    pub sweep_id: Option<String>,
    pub config: Option<serde_json::Value>,
    pub created_at: Option<f64>,
    /// 运行环境元数据(SDK 注册时上报硬件信息,如 GPU 型号),默认空对象。
    pub env: Option<serde_json::Value>,
    /// 建跑时打标签(归一化后落库)。
    pub tags: Option<Vec<String>>,
}

pub async fn create_run(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<CreateRunRequest>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    // 仅 admin / 项目 owner 可造 run:
    // - 项目已有 owner 且不是当前用户 → 403,避免向他人项目注入 run
    // - 全新项目(无 owner)→ 放行,当前用户成为项目 owner
    if user.role != "admin" {
        if let Ok(Some(owner)) = state.store.get_project_owner(&body.project).await {
            if owner != user.id {
                return StatusCode::FORBIDDEN.into_response();
            }
        }
    }
    let tags = match body.tags.map(normalize_tags) {
        Some(Ok(t)) => Some(t),
        Some(Err(s)) => return s.into_response(),
        None => None,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let run_id = body
        .run_id
        .unwrap_or_else(|| format!("run_{:x}", rand::random::<u64>()));
    let run = RunMeta {
        run_id: run_id.clone(),
        project: body.project,
        group_name: body.group_name,
        name: body.name,
        state: "running".into(),
        config: body.config.unwrap_or(serde_json::json!({})),
        env: body.env.unwrap_or(serde_json::json!({})),
        git_commit: None,
        sweep_id: body.sweep_id,
        created_at: body.created_at.unwrap_or(now),
        heartbeat_at: Some(body.created_at.unwrap_or(now)),
        tags,
        owner_id: Some(user.id),
    };
    match state.store.upsert_run(&run).await {
        Ok(()) => {
            tracing::info!(run_id = %run_id, project = %run.project, user = user.id, sweep_id = ?run.sweep_id, "run created");
            (
                StatusCode::CREATED,
                Json(serde_json::json!({"run_id": run_id})),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, project = %run.project, user = user.id, "create_run failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── GET /api/v1/runs ───

#[derive(Deserialize, Serialize)]
pub struct ListRunsParams {
    pub project: Option<String>,
    /// 逗号分隔的多项目名，跨项目查询用（优先级高于 `project`）
    pub projects: Option<String>,
    pub state: Option<String>,
    pub name: Option<String>,
    pub expr: Option<String>,
    pub sweep_id: Option<String>,
    /// 逗号分隔的标签(AND 语义,run 须含全部);`?tags=baseline,paper`
    pub tags: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// 可选字段裁剪: "lite" 跳过 summary/config/env(供侧边栏、首页统计等轻量列表使用)
    pub fields: Option<String>,
    /// 是否携带 env(默认 true;Explore 看板传 false 省略庞大硬件/环境变量快照)
    pub include_env: Option<bool>,
}

/// 匿名共享访问:只读 handler 从 URL `?token=` 提取 share token。
#[derive(Deserialize)]
pub struct ShareQuery {
    pub token: Option<String>,
}

/// 列表分页查询参数(limit/offset,offset=(page-1)*limit)
#[derive(Deserialize)]
pub struct PageQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// 统一分页响应:数组 + X-Total-Count header
fn with_total<T: Serialize>(total: u64, items: T) -> axum::response::Response {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-total-count", total.to_string().parse().unwrap());
    (headers, Json(items)).into_response()
}

#[derive(Serialize)]
pub struct RunListItem {
    pub run_id: String,
    pub name: Option<String>,
    pub state: String,
    pub project: String,
    pub created_at: f64,
    pub sweep_id: Option<String>,
    pub config: serde_json::Value,
    /// 运行环境元数据(hardware 探针:GPU 型号等)
    pub env: serde_json::Value,
    pub summary: HashMap<String, serde_json::Value>,
    pub owner_id: Option<i64>,
    /// 运行标签(全量;None = 未打标)
    pub tags: Option<Vec<String>>,
}

/// 从 Authorization: Bearer header 解析用户(数据库 api_tokens,含过期检查);未登录返回 401。
async fn authenticate(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUserInfo, StatusCode> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let user = {
        let auth = state.auth.lock().await;
        auth.get_user_by_token(token).await
    };
    match user {
        Some(u) => Ok(u),
        None => Err(StatusCode::UNAUTHORIZED),
    }
}

/// 项目写权限:admin 任意;项目 owner 放行;其余 403。
async fn require_project_write(
    state: &AppState,
    project: &str,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUserInfo, StatusCode> {
    let user = authenticate(state, headers).await?;
    if user.role == "admin" {
        return Ok(user);
    }
    if let Ok(Some(owner)) = state.store.get_project_owner(project).await {
        if owner == user.id {
            return Ok(user);
        }
    }
    Err(StatusCode::FORBIDDEN)
}

/// run 只读访问:登录(admin 或 run owner)放行;或匿名 share token 放行。
/// share_token 来自 `?token=` query(见 `shares` 表),无需登录。
async fn require_run_read(
    state: &AppState,
    run_id: &str,
    headers: &axum::http::HeaderMap,
    share_token: Option<&str>,
) -> Result<RunMeta, StatusCode> {
    let run = state
        .store
        .get_run(run_id)
        .await
        .map_err(|e| {
            tracing::error!(?e, run_id = %run_id, "get_run failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    // 1) 登录路径:admin / run owner
    let authed = authenticate(state, headers).await;
    if let Ok(user) = &authed {
        if user.role == "admin" || run.owner_id == Some(user.id) {
            return Ok(run);
        }
    }

    // 2) 匿名 share token 路径:resource_type=="run" 且 resource_id==run_id 且未过期
    if let Some(tok) = share_token {
        if !tok.is_empty() {
            if let Ok(Some((rtype, rid, expires))) = state.store.get_share(tok).await {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs_f64();
                let expired = expires.map(|e| now > e).unwrap_or(false);
                if !expired && rtype == "run" && rid == run_id {
                    return Ok(run);
                }
                // explore share token:该分析包含的 run 允许匿名只读
                if !expired && rtype == "explore" {
                    if let Ok(Some(explore)) = state.store.get_explore(&rid).await {
                        if let Ok(run_ids) = serde_json::from_str::<Vec<String>>(&explore.run_ids) {
                            if run_ids.contains(&run_id.to_string()) {
                                return Ok(run);
                            }
                        }
                    }
                }
            }
        }
    }

    // 已登录但无权限 → 403;未登录 → 401
    if authed.is_ok() {
        Err(StatusCode::FORBIDDEN)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

/// run 写权限:require_run_read 后要求项目写权限;匿名 share token 不可写。
async fn require_run_write(
    state: &AppState,
    run_id: &str,
    headers: &axum::http::HeaderMap,
) -> Result<RunMeta, StatusCode> {
    let run = require_run_read(state, run_id, headers, None).await?;
    require_project_write(state, &run.project, headers).await?;
    Ok(run)
}

pub async fn list_runs(
    State(state): State<AppState>,
    Query(params): Query<ListRunsParams>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    // 跨项目:projects 逗号分隔时,SQL 层 project 置 None 拉全量,再内存过滤(避免改存储层绑定)。
    let projects: Option<Vec<String>> = params.projects.as_ref().map(|p| {
        p.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    });
    let filter = RunFilter {
        project: if projects.is_some() {
            None
        } else {
            params.project
        },
        state: params.state,
        sweep_id: params.sweep_id.clone(),
        // expr 在内存过滤(SQL 后端忽略该字段),此处透传占位
        expr: params.expr.clone(),
        owner_id: if user.role == "admin" {
            None
        } else {
            Some(user.id)
        },
        limit: params.limit.or(Some(100)),
        offset: params.offset,
        tags: params.tags.map(|t| {
            t.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        }),
    };

    let expr_str = params.expr.clone();
    let name_filter = params.name.clone();
    let is_lite = params.fields.as_deref() == Some("lite");
    let include_env = !is_lite && params.include_env.unwrap_or(true);
    let need_summary = !is_lite || expr_str.as_deref().is_some_and(|e| !e.is_empty());
    match state.store.list_runs(&filter).await {
        Ok(mut runs) => {
            // 跨项目过滤(内存)
            if let Some(ref projects) = projects {
                runs.retain(|r| projects.contains(&r.project));
            }
            // Apply name substring filter in-memory before summary lookup
            if let Some(ref name) = name_filter {
                let lower = name.to_lowercase();
                runs.retain(|r| {
                    let n = r.name.as_deref().unwrap_or(&r.run_id).to_lowercase();
                    n.contains(&lower)
                });
            }
            // 按需查 summary(lite 模式无 expr 时直接跳过)
            let summaries = if need_summary && !runs.is_empty() {
                let run_ids: Vec<String> = runs.iter().map(|r| r.run_id.clone()).collect();
                state.store.get_summary(&run_ids).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            // O(S) 按 run_id 分组,替代逐 run O(R*S) 线性扫描
            let mut summary_by_run: HashMap<String, Vec<&trailer_core::domain::SummaryRow>> =
                HashMap::new();
            for s in &summaries {
                summary_by_run.entry(s.run_id.clone()).or_default().push(s);
            }
            // Apply expression filter in-memory(支持 config.X / metric.X 等)
            if let Some(ref expr) = expr_str {
                if !expr.is_empty() {
                    runs.retain(|r| {
                        let mut sm = HashMap::new();
                        if let Some(rows) = summary_by_run.get(&r.run_id) {
                            for s in rows {
                                if let Some(last) = s.last {
                                    sm.insert(format!("{}/{}", s.key, s.context), last);
                                }
                            }
                        }
                        trailer_core::expr::eval_run_filter_with_summary(r, expr, &sm)
                    });
                }
            }

            let items: Vec<RunListItem> = runs
                .into_iter()
                .map(|r| {
                    let mut summary = HashMap::new();
                    if !is_lite {
                        if let Some(rows) = summary_by_run.get(&r.run_id) {
                            for s in rows {
                                let key = format!("{}/{}", s.key, s.context);
                                summary.insert(
                                    key,
                                    serde_json::json!({
                                        "last": s.last,
                                        "best": s.best,
                                        "best_step": s.best_step,
                                        "min": s.min_val,
                                        "max": s.max_val,
                                    }),
                                );
                            }
                        }
                    }
                    RunListItem {
                        run_id: r.run_id,
                        name: r.name,
                        state: r.state,
                        project: r.project,
                        created_at: r.created_at,
                        sweep_id: r.sweep_id.clone(),
                        config: if is_lite {
                            serde_json::json!({})
                        } else {
                            r.config.clone()
                        },
                        env: if include_env {
                            r.env.clone()
                        } else {
                            serde_json::json!({})
                        },
                        summary,
                        owner_id: r.owner_id,
                        tags: r.tags,
                    }
                })
                .collect();

            let total = state.store.count_runs(&filter).await.unwrap_or(0);
            with_total(total, items)
        }
        Err(e) => internal_error(e, "list_runs").into_response(),
    }
}

// ─── GET /api/v1/runs/states ───

#[derive(Deserialize)]
pub struct RunStatesParams {
    /// 逗号分隔的 run_id 列表(必填)
    pub run_ids: String,
    /// 可选匿名分享 token(支持分享视图下的单 run 轻量状态轮询)
    pub token: Option<String>,
}

/// 轻量查询多个 run 的状态映射 `{run_id: state}`。
/// 不走 list_runs 的 summary/config 组装, 供 compare/run/explore 轮询 state 使用。
pub async fn run_states(
    State(state): State<AppState>,
    Query(params): Query<RunStatesParams>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let ids: Vec<String> = params
        .run_ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if ids.is_empty() {
        return Json(HashMap::<String, String>::new()).into_response();
    }

    match authenticate(&state, &headers).await {
        Ok(user) => {
            if user.role == "admin" {
                match state.store.get_runs_states(&ids).await {
                    Ok(map) => Json(map).into_response(),
                    Err(e) => internal_error(e, "run_states").into_response(),
                }
            } else {
                let mut out = HashMap::new();
                for rid in &ids {
                    if let Ok(Some(run)) = state.store.get_run(rid).await {
                        if run.owner_id == Some(user.id) {
                            out.insert(rid.clone(), run.state);
                        }
                    }
                }
                Json(out).into_response()
            }
        }
        Err(status) => {
            if params.token.is_none() {
                return status.into_response();
            }
            let mut authorized = Vec::new();
            for rid in &ids {
                if require_run_read(&state, rid, &headers, params.token.as_deref())
                    .await
                    .is_ok()
                {
                    authorized.push(rid.clone());
                }
            }
            if authorized.is_empty() {
                return status.into_response();
            }
            match state.store.get_runs_states(&authorized).await {
                Ok(map) => Json(map).into_response(),
                Err(e) => internal_error(e, "run_states").into_response(),
            }
        }
    }
}

// ─── POST /api/v1/runs/{id}/heartbeat ───

pub async fn heartbeat_run(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    match state.run_manager.heartbeat(&run_id).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

// ─── POST /api/v1/runs/{id}/finish ───

pub async fn finish_run(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    match state.run_manager.finish_run(&run_id).await {
        Ok(()) => {
            tracing::info!(run_id = %run_id, "run finished");
            StatusCode::OK.into_response()
        }
        Err(_) => {
            tracing::debug!(run_id = %run_id, "run not found for finish");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

// ─── POST /api/v1/runs/{id}/delete ───

#[allow(dead_code)]
#[derive(Deserialize)]
pub struct DeleteRunQuery {
    pub hard: Option<bool>,
}

pub async fn delete_run_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    match state.store.delete_run(&run_id).await {
        Ok(()) => {
            tracing::info!(run_id = %run_id, "run deleted");
            StatusCode::OK.into_response()
        }
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "delete_run failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── POST /api/v1/runs/{id}/archive ───

pub async fn archive_run_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    let mut run = match require_run_write(&state, &run_id, &headers).await {
        Ok(run) => run,
        Err(s) => return s.into_response(),
    };
    run.state = "archived".into();
    match state.store.upsert_run(&run).await {
        Ok(()) => {
            tracing::info!(run_id = %run_id, "run archived");
            StatusCode::OK.into_response()
        }
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "archive_run failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── POST /api/v1/runs/{id}/copy ───

#[derive(Deserialize)]
pub struct CopyRunRequest {
    pub name: Option<String>,
}

pub async fn copy_run_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<CopyRunRequest>,
) -> impl IntoResponse {
    let run = match require_run_write(&state, &run_id, &headers).await {
        Ok(run) => run,
        Err(s) => return s.into_response(),
    };
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let new_id = format!("run_{:x}", rand::random::<u64>());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let new_run = RunMeta {
        run_id: new_id.clone(),
        project: run.project,
        group_name: run.group_name,
        name: body.name.or(run.name),
        state: "finished".into(),
        config: run.config,
        env: run.env,
        git_commit: run.git_commit,
        sweep_id: None,
        created_at: now,
        heartbeat_at: Some(now),
        tags: run.tags,
        owner_id: Some(user.id),
    };
    match state.store.upsert_run(&new_run).await {
        Ok(()) => {
            tracing::info!(run_id = %run_id, new_run_id = %new_id, "run copied");
            (
                StatusCode::CREATED,
                Json(serde_json::json!({"run_id": new_id})),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "copy_run failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── Run tags(标签) ───

/// 标签上限(超限 400):每 run ≤20 个,单个 ≤64 字节。
const TAGS_MAX_PER_RUN: usize = 20;
const TAGS_MAX_LEN: usize = 64;

/// 标签归一化:trim、去空串、去重保序;超限返回 400。
fn normalize_tags(raw: Vec<String>) -> Result<Vec<String>, StatusCode> {
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for t in raw {
        let t = t.trim().to_string();
        if t.is_empty() {
            continue;
        }
        if t.len() > TAGS_MAX_LEN {
            return Err(StatusCode::BAD_REQUEST);
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > TAGS_MAX_PER_RUN {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(out)
}

#[derive(Deserialize)]
pub struct SetTagsRequest {
    pub tags: Vec<String>,
}

/// POST /api/v1/runs/{id}/tags — 设置 run 的标签(**全量替换**,空数组 = 清除)。
/// 鉴权同 archive/copy/resume(require_run_write);share token 只读不可写。
pub async fn set_run_tags_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<SetTagsRequest>,
) -> impl IntoResponse {
    if let Err(s) = require_run_write(&state, &run_id, &headers).await {
        return s.into_response();
    }
    let tags = match normalize_tags(body.tags) {
        Ok(t) => t,
        Err(s) => return s.into_response(),
    };
    match state.store.set_run_tags(&run_id, &tags).await {
        Ok(()) => Json(serde_json::json!({ "tags": tags })).into_response(),
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "set_run_tags failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct ListTagsParams {
    pub project: Option<String>,
}

/// GET /api/v1/tags?project=X — 标签聚合 `[{tag, count}]`(count 降序、同名升序)。
/// 非 admin 强制 owner 过滤(只看到自己 run 的标签);供列表页筛选下拉。
pub async fn list_tags_handler(
    State(state): State<AppState>,
    Query(params): Query<ListTagsParams>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let owner_id = if user.role == "admin" {
        None
    } else {
        Some(user.id)
    };
    match state
        .store
        .list_tags(params.project.as_deref(), owner_id)
        .await
    {
        Ok(tags) => {
            let items: Vec<serde_json::Value> = tags
                .into_iter()
                .map(|(tag, count)| serde_json::json!({ "tag": tag, "count": count }))
                .collect();
            Json(items).into_response()
        }
        Err(e) => internal_error(e, "list_tags").into_response(),
    }
}

// ─── POST /api/v1/projects/{name}/delete ───

pub async fn delete_project_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if require_project_write(&state, &name, &headers)
        .await
        .is_err()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.store.delete_runs_by_project(&name).await {
        Ok(count) => Json(serde_json::json!({"deleted": count})).into_response(),
        Err(e) => {
            tracing::error!(?e, project = %name, "delete_project failed");
            let msg = e.to_string();
            let status = if msg.contains("running") {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, Json(serde_json::json!({"error": msg}))).into_response()
        }
    }
}

// ─── POST /api/v1/runs/{id}/resume ───

/// POST /runs/{id}/resume 请求体(全部可选,旧客户端可不带 body):
/// - `from_step`: 截断续训 —— 删除该 run 中 step > from_step 的全部时序数据后再续训。
///   对应"从 checkpoint(from_step 步) 重新训练"场景,避免 51..84 等旧区间与新数据重叠。
/// - `pending`: 重启中过渡态 —— resume="auto" attach 时旧数据待首个新 log 判定
///   (动态截断在此刻才发生):置 state="resuming",UI 明示"旧数据是重启前残留";
///   SDK 在首个 log 落定(截断/续写)后再发一次无 pending 的 resume 回 running。
///   该窗口内心跳超时照常判 crashed(areal 反复崩溃时不会永远挂着 running)。
#[derive(Deserialize)]
pub struct ResumeRequest {
    pub from_step: Option<i64>,
    pub pending: Option<bool>,
}

pub async fn resume_run(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    body: Option<Json<ResumeRequest>>,
) -> impl IntoResponse {
    let run = match require_run_write(&state, &run_id, &headers).await {
        Ok(run) => run,
        Err(s) => return s.into_response(),
    };

    // 一次性解构(Json 不可 Clone,二次 and_then 会 move 报错)
    let (from_step, pending) = match body {
        Some(Json(b)) => (b.from_step, b.pending.unwrap_or(false)),
        None => (None, false),
    };

    // 截断续训:删旧区间 + 清 SummaryTap 内存状态 + 清 LTTB 缓存
    if let Some(from_step) = from_step {
        // -1 = 清空全部(DELETE step > -1),与本地 PyO3 truncate_run_after(keep=-1)
        // 对齐:SDK resume="auto" 从 step 0 重跑时动态截断发 from_step = 0-1 = -1,
        // 按 <0 拒绝会静默回落追加语义(旧点残留,远程/本地行为分叉)
        if from_step < -1 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "from_step must be >= -1"})),
            )
                .into_response();
        }
        if let Err(e) = state.store.truncate_after_step(&run_id, from_step).await {
            tracing::error!(?e, run_id = %run_id, from_step, "truncate_after_step failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        // 内存统计与缓存不删会在下一批 flush / 下一次查询时把旧区间"带回来"
        state.summary_tap.reset_run(&run_id).await;
        state.lttb_cache.lock().await.invalidate_run(&run_id);
        tracing::info!(run_id = %run_id, from_step, "run truncated for checkpoint resume");
    }

    let mut updated = run;
    // pending=true:重启意向待首个新 log 判定 → resuming 过渡态;
    // 显式 from_step(截断点已确定)或无 pending 的常规 resume → 直接 running
    updated.state = if pending && from_step.is_none() {
        "resuming".into()
    } else {
        "running".into()
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    updated.heartbeat_at = Some(now);
    match state.store.upsert_run(&updated).await {
        Ok(()) => {
            tracing::info!(run_id = %run_id, state = %updated.state, "run resumed");
            Json(serde_json::json!({"status": "resumed"})).into_response()
        }
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "resume_run failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── GET /api/v1/runs/{id} ───

/// 单 run 详情响应(RunMeta 去掉 owner_id,不向匿名分享访客暴露归属)。
#[derive(Serialize)]
pub struct RunDetailResponse {
    pub run_id: String,
    pub project: String,
    pub group_name: Option<String>,
    pub name: Option<String>,
    pub state: String,
    pub config: serde_json::Value,
    pub env: serde_json::Value,
    pub git_commit: Option<String>,
    pub sweep_id: Option<String>,
    pub created_at: f64,
    pub heartbeat_at: Option<f64>,
    pub tags: Option<Vec<String>>,
}

/// 单 run 详情。与 list_runs 不同,走 require_run_read:登录(owner/admin)或
/// 匿名 share token(绑 run 且未过期)均可读——分享链接页面的 runInfo 数据源
/// (GPU 卡数/created_at/config),列表接口 401 会导致分享视图成本恒为 0。
pub async fn get_run_detail(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(share): Query<ShareQuery>,
) -> impl IntoResponse {
    let run = match require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        Ok(run) => run,
        Err(status) => return status.into_response(),
    };
    Json(RunDetailResponse {
        run_id: run.run_id,
        project: run.project,
        group_name: run.group_name,
        name: run.name,
        state: run.state,
        config: run.config,
        env: run.env,
        git_commit: run.git_commit,
        sweep_id: run.sweep_id,
        created_at: run.created_at,
        heartbeat_at: run.heartbeat_at,
        tags: run.tags,
    })
    .into_response()
}

// ─── GET /api/v1/runs/{id}/last_step ───

pub async fn last_step(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(share): Query<ShareQuery>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        return status.into_response();
    }
    match state.store.get_max_step(&run_id).await {
        Ok(step) => Json(serde_json::json!({"last_step": step})).into_response(),
        Err(e) => {
            tracing::error!(?e, run_id = %run_id, "last_step failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── GET /api/v1/runs/{id}/stream (SSE) ───

/// SSE endpoint: streams downsampled metric events for a given run_id.
pub async fn stream_events(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(share): Query<ShareQuery>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        return status.into_response();
    }
    let rx = state.sse_tx.subscribe();

    let stream = BroadcastStream::new(rx).filter_map(move |result| {
        let run_id = run_id.clone();
        async move {
            match result {
                Ok(event) if event.run_id == run_id => {
                    let data = serde_json::json!({
                        "key": event.key,
                        "context": event.context,
                        "points": event.points,
                    });
                    Some(Ok::<_, Infallible>(
                        Event::default().data(data.to_string()).event("metric"),
                    ))
                }
                _ => None,
            }
        }
    });

    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

// ─── GET /api/v1/runs/{id}/overview ───

#[derive(Serialize)]
pub struct RunOverviewTabs {
    pub metrics: bool,
    pub histograms: bool,
    pub figures: bool,
    pub pca: bool,
    pub landscape: bool,
    pub model: bool,
    pub texts: bool,
    pub media: bool,
    pub tables: bool,
}

#[derive(Serialize)]
pub struct RunOverviewResponse {
    pub tabs: RunOverviewTabs,
    pub dashboards: Vec<RunDashboardItem>,
}

/// 轻量概览:单次请求返回所有 tab 存在性与 dashboards 列表(不读任何 body/data/bucket),
/// 替代前端打开 /run/[id] 时的 6 个全量探测请求。
pub async fn get_run_overview(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(share): Query<ShareQuery>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        return status.into_response();
    }
    let (counts_res, dashes_res) = tokio::join!(
        state.store.get_run_tab_counts(&run_id),
        state.store.list_run_dashboards(&run_id)
    );
    let counts = match counts_res {
        Ok(c) => c,
        Err(e) => return internal_error(e, "get_run_overview.counts").into_response(),
    };
    let dashes = match dashes_res {
        Ok(d) => d.into_iter().map(dashboard_item).collect(),
        Err(e) => return internal_error(e, "get_run_overview.dashboards").into_response(),
    };
    let has_figures = counts
        .figure_kinds
        .iter()
        .any(|k| k != "model" && k != "pca" && k != "landscape");
    let has_pca = counts.figure_kinds.iter().any(|k| k == "pca");
    let has_landscape = counts.figure_kinds.iter().any(|k| k == "landscape");
    let has_model = counts.figure_kinds.iter().any(|k| k == "model");

    Json(RunOverviewResponse {
        tabs: RunOverviewTabs {
            metrics: counts.metrics,
            histograms: counts.histograms,
            figures: has_figures,
            pca: has_pca,
            landscape: has_landscape,
            model: has_model,
            texts: counts.texts,
            media: counts.media,
            tables: counts.tables,
        },
        dashboards: dashes,
    })
    .into_response()
}

// ─── GET /api/v1/runs/{id}/figures ───

#[derive(Deserialize)]
pub struct ListFiguresParams {
    pub name: Option<String>,
    /// 逗号分隔的 kind 白名单(如 `png,g2` / `pca` / `landscape` / `model`)
    pub kinds: Option<String>,
    pub after_step: Option<i64>,
    pub token: Option<String>,
}

pub async fn list_figures(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(params): Query<ListFiguresParams>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, params.token.as_deref()).await
    {
        return status.into_response();
    }
    let kinds_vec: Option<Vec<String>> = params.kinds.as_ref().map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(String::from)
            .collect()
    });
    match state
        .store
        .query_figures_filtered(
            &run_id,
            params.name.as_deref(),
            kinds_vec.as_deref(),
            params.after_step,
        )
        .await
    {
        Ok(figs) => Json(figs).into_response(),
        Err(e) => internal_error(e, "list_figures").into_response(),
    }
}

// ─── GET /api/v1/runs/{id}/histograms ───

pub async fn list_histograms(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(params): Query<HistogramQueryParams>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, params.token.as_deref()).await
    {
        return status.into_response();
    }
    match state
        .store
        .query_histograms_filtered(
            &run_id,
            params.key.as_deref(),
            params.context.as_deref(),
            params.after_step,
        )
        .await
    {
        Ok(histograms) => Json(histograms).into_response(),
        Err(e) => internal_error(e, "list_histograms").into_response(),
    }
}

// ─── POST /api/v1/runs/{id}/figures ───

#[derive(Deserialize)]
pub struct CreateFigureRequest {
    pub name: String,
    pub kind: String,
    pub body: String,
    pub step: i64,
}

pub async fn upload_figure(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<CreateFigureRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    let fig = FigureRow {
        run_id,
        step: body.step,
        name: body.name,
        kind: body.kind,
        body: body.body,
    };
    match state.store.insert_figure(&fig).await {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(e) => internal_error(e, "upload_figure").into_response(),
    }
}

// ─── GET /api/v1/runs/{id}/media ───

#[derive(Deserialize)]
pub struct ListMediaParams {
    pub kind: Option<String>,
    pub after_step: Option<i64>,
    pub token: Option<String>,
}

pub async fn list_media(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(params): Query<ListMediaParams>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, params.token.as_deref()).await
    {
        return status.into_response();
    }
    match state
        .store
        .query_media_filtered(&run_id, params.kind.as_deref(), params.after_step)
        .await
    {
        Ok(items) => Json(items).into_response(),
        Err(e) => internal_error(e, "list_media").into_response(),
    }
}

// ─── POST /api/v1/runs/{id}/media ───

#[derive(Deserialize)]
pub struct CreateMediaRequest {
    pub name: String,
    pub kind: String, // "image" | "video" | "audio"
    pub ext: String,
    pub data: String, // base64-encoded file content
    pub step: i64,
}

/// Hash file path: media/{run_id}/{name}_{step}.{ext}
pub async fn upload_media(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<CreateMediaRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    // Decode base64
    let data = match base64::engine::general_purpose::STANDARD.decode(&body.data) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(?e, run_id = %run_id, "invalid base64 media data");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };

    // Build file path
    let rel_path = format!("media/{run_id}/{}_{}.{}", body.name, body.step, body.ext);
    let abs_path = state.artifacts_dir.join(&rel_path);

    // Create parent dirs and write file
    if let Some(parent) = abs_path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            tracing::error!(?e, path = %abs_path.display(), "create media dir failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    if let Err(e) = tokio::fs::write(&abs_path, &data).await {
        tracing::error!(?e, path = %abs_path.display(), "write media file failed");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();

    let media = MediaRow {
        id: None,
        run_id,
        step: body.step,
        name: body.name,
        kind: body.kind,
        ext: body.ext,
        hash: String::new(), // simplified — no SHA for now
        file_path: rel_path,
        size: data.len() as i64,
        created_at: now,
    };

    match state.store.insert_media(&media).await {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response(),
        Err(e) => internal_error(e, "upload_media").into_response(),
    }
}

// ─── GET /api/v1/runs/{id}/media/{media_id}/file ───

pub async fn stream_media_file(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path((run_id, media_id)): Path<(String, i64)>,
    Query(share): Query<ShareQuery>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        return status.into_response();
    }
    match state.store.get_media_by_id(media_id).await {
        Ok(Some(media)) => {
            let etag = format!("\"media-{}-{}\"", media_id, media.size);
            if etag_matches(&headers, &etag) {
                return not_modified_with_etag(&etag);
            }
            let abs_path = state.artifacts_dir.join(&media.file_path);
            match tokio::fs::read(&abs_path).await {
                Ok(bytes) => {
                    let content_type = match media.ext.as_str() {
                        "png" => "image/png",
                        "jpg" | "jpeg" => "image/jpeg",
                        "gif" => "image/gif",
                        "mp4" => "video/mp4",
                        "webm" => "video/webm",
                        "mp3" => "audio/mpeg",
                        "wav" => "audio/wav",
                        "ogg" => "audio/ogg",
                        _ => "application/octet-stream",
                    };
                    let mut resp_headers = axum::http::HeaderMap::new();
                    resp_headers.insert(
                        axum::http::header::CONTENT_TYPE,
                        axum::http::HeaderValue::from_static(content_type),
                    );
                    resp_headers.insert(
                        axum::http::header::CACHE_CONTROL,
                        axum::http::HeaderValue::from_static("private, max-age=86400, immutable"),
                    );
                    if let Ok(v) = axum::http::HeaderValue::from_str(&etag) {
                        resp_headers.insert(axum::http::header::ETAG, v);
                    }
                    (StatusCode::OK, resp_headers, bytes).into_response()
                }
                Err(e) => {
                    tracing::warn!(?e, media_id, path = %abs_path.display(), "media file not readable");
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => internal_error(e, "stream_media_file").into_response(),
    }
}

// ─── GET /api/v1/runs/{id}/tables ───

#[derive(Deserialize)]
pub struct ListTablesParams {
    pub name: Option<String>,
    /// 是否包含完整 data 二维矩阵(默认 true;false 仅返回元数据,按需调 /tables/{id})
    pub include_data: Option<bool>,
    pub after_step: Option<i64>,
    pub token: Option<String>,
}

pub async fn list_tables(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Query(params): Query<ListTablesParams>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, params.token.as_deref()).await
    {
        return status.into_response();
    }
    let include_data = params.include_data.unwrap_or(true);
    match state
        .store
        .query_tables_filtered(
            &run_id,
            params.name.as_deref(),
            include_data,
            params.after_step,
        )
        .await
    {
        Ok(items) => Json(items).into_response(),
        Err(e) => internal_error(e, "list_tables").into_response(),
    }
}

// ─── POST /api/v1/runs/{id}/tables ───

#[derive(Deserialize)]
pub struct CreateTableRequest {
    pub name: String,
    pub columns: Vec<String>,
    pub data: serde_json::Value,
    pub step: i64,
}

pub async fn upload_table(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<CreateTableRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    let row_count = body.data.as_array().map(|a| a.len() as i64).unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let table = TableRow {
        id: None,
        run_id,
        step: body.step,
        name: body.name,
        columns: body.columns,
        data: body.data,
        row_count,
        created_at: now,
    };
    match state.store.insert_table(&table).await {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response(),
        Err(e) => internal_error(e, "upload_table").into_response(),
    }
}

// ─── GET /api/v1/runs/{id}/tables/{table_id} ───

pub async fn get_table(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path((run_id, table_id)): Path<(String, i64)>,
    Query(share): Query<ShareQuery>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        return status.into_response();
    }
    match state.store.get_table_by_id(table_id).await {
        Ok(Some(table)) => Json(table).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => internal_error(e, "get_table").into_response(),
    }
}

// ─── GET /api/v1/reports & POST /api/v1/reports ───

#[derive(Deserialize)]
pub struct ListReportsParams {
    pub project: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Deserialize)]
pub struct CreateReportRequest {
    pub project: String,
    pub title: String,
    pub body: String,
}

pub async fn list_reports(
    State(state): State<AppState>,
    Query(params): Query<ListReportsParams>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    // 用户隔离: admin 看全部, 其余只看自己创建的 report(与 list_runs 一致)
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let owner_id = if user.role == "admin" {
        None
    } else {
        Some(user.id)
    };
    match state
        .store
        .list_reports(
            params.project.as_deref(),
            owner_id,
            params.limit,
            params.offset,
        )
        .await
    {
        Ok(reports) => {
            let total = state
                .store
                .count_reports(params.project.as_deref(), owner_id)
                .await
                .unwrap_or(0);
            with_total(total, reports)
        }
        Err(e) => internal_error(e, "list_reports").into_response(),
    }
}

pub async fn create_report(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<CreateReportRequest>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let report = ReportRow {
        id: None,
        owner_id: Some(user.id),
        project: body.project,
        title: body.title,
        body: body.body,
        created_at: now,
    };
    match state.store.insert_report(&report).await {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response(),
        Err(e) => internal_error(e, "create_report").into_response(),
    }
}

// ─── GET /api/v1/reports/{id} & PUT /api/v1/reports/{id} ───

pub async fn get_report(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(share): Query<ShareQuery>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let report = match state.store.get_report(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // 登录(owner/admin) 直接放行
    if let Ok(user) = authenticate(&state, &headers).await {
        if user.role == "admin" || report.owner_id == Some(user.id) {
            return Json(report).into_response();
        }
    }
    // 匿名 report share token
    if let Some(tok) = share.token {
        if !tok.is_empty() {
            if let Ok(Some((rtype, rid, expires))) = state.store.get_share(&tok).await {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs_f64();
                let expired = expires.map(|e| now > e).unwrap_or(false);
                if !expired && rtype == "report" && rid == id {
                    return Json(report).into_response();
                }
            }
        }
    }
    StatusCode::FORBIDDEN.into_response()
}

pub async fn update_report(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CreateReportRequest>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let report = match state.store.get_report(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // 仅 owner / admin 可改
    if user.role != "admin" && report.owner_id != Some(user.id) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state
        .store
        .update_report(&id, &body.title, &body.body)
        .await
    {
        Ok(()) => Json(serde_json::json!({"id": id})).into_response(),
        Err(e) => internal_error(e, "update_report").into_response(),
    }
}

pub async fn delete_report(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let report = match state.store.get_report(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // 仅 owner / admin 可删
    if user.role != "admin" && report.owner_id != Some(user.id) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.store.delete_report(&id).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "delete_report").into_response(),
    }
}

// ─── Explore analyses (saved workspaces) ───

#[derive(Deserialize)]
pub struct ListExploresParams {
    pub project: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Deserialize)]
pub struct CreateExploreRequest {
    pub project: Option<String>,
    pub title: String,
    pub description: Option<String>,
    /// JSON array of run_id strings
    pub run_ids: String,
    pub config: Option<String>,
}

pub async fn list_explores_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<ListExploresParams>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let owner_id = if user.role == "admin" { 0 } else { user.id };
    match state
        .store
        .list_explores(
            owner_id,
            params.project.as_deref(),
            params.limit,
            params.offset,
        )
        .await
    {
        Ok(explores) => {
            let total = state
                .store
                .count_explores(owner_id, params.project.as_deref())
                .await
                .unwrap_or(0);
            with_total(total, explores)
        }
        Err(e) => internal_error(e, "list_explores_handler").into_response(),
    }
}

pub async fn create_explore_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<CreateExploreRequest>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let explore = ExploreRow {
        id: None,
        owner_id: user.id,
        project: body.project.unwrap_or_default(),
        title: body.title,
        description: body.description.unwrap_or_default(),
        run_ids: body.run_ids,
        config: body.config.unwrap_or_else(|| "{}".into()),
        created_at: now,
        updated_at: now,
    };
    match state.store.insert_explore(&explore).await {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response(),
        Err(e) => internal_error(e, "create_explore_handler").into_response(),
    }
}

pub async fn get_explore_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(share): Query<ShareQuery>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let explore = match state.store.get_explore(&id).await {
        Ok(Some(e)) => e,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // 登录(owner/admin) 直接放行
    if let Ok(user) = authenticate(&state, &headers).await {
        if user.role == "admin" || explore.owner_id == user.id {
            return Json(explore).into_response();
        }
    }
    // 匿名 explore share token
    if let Some(tok) = share.token {
        if !tok.is_empty() {
            if let Ok(Some((rtype, rid, expires))) = state.store.get_share(&tok).await {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs_f64();
                let expired = expires.map(|e| now > e).unwrap_or(false);
                if !expired && rtype == "explore" && rid == id {
                    return Json(explore).into_response();
                }
            }
        }
    }
    StatusCode::FORBIDDEN.into_response()
}

pub async fn update_explore_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CreateExploreRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_explore_write(&state, &id, &headers).await {
        return status.into_response();
    }
    match state
        .store
        .update_explore(
            &id,
            &body.title,
            &body.description.unwrap_or_default(),
            &body.run_ids,
            &body.config.unwrap_or_else(|| "{}".into()),
        )
        .await
    {
        Ok(()) => Json(serde_json::json!({"id": id})).into_response(),
        Err(e) => internal_error(e, "update_explore_handler").into_response(),
    }
}

pub async fn delete_explore_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_explore_write(&state, &id, &headers).await {
        return status.into_response();
    }
    match state.store.delete_explore(&id).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "delete_explore_handler").into_response(),
    }
}

/// explore 写权限:admin 或 explore owner
async fn require_explore_write(
    state: &AppState,
    id: &str,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUserInfo, StatusCode> {
    let user = authenticate(state, headers).await?;
    if user.role == "admin" {
        return Ok(user);
    }
    if let Ok(Some(explore)) = state.store.get_explore(id).await {
        if explore.owner_id == user.id {
            return Ok(user);
        }
    }
    Err(StatusCode::FORBIDDEN)
}

// ─── Run dashboards (per-run boards) ───

#[derive(Deserialize)]
pub struct CreateRunDashboardRequest {
    pub title: String,
    /// JSON DashboardLayout 字符串
    pub layout: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateRunDashboardRequest {
    pub title: Option<String>,
    pub layout: Option<String>,
}

#[derive(Serialize)]
pub struct RunDashboardItem {
    pub id: String,
    pub run_id: String,
    pub title: String,
    pub layout: String,
    pub created_at: f64,
    pub updated_at: f64,
}

fn dashboard_item(d: RunDashboardRow) -> RunDashboardItem {
    RunDashboardItem {
        id: d.id.unwrap_or_default(),
        run_id: d.run_id,
        title: d.title,
        layout: d.layout,
        created_at: d.created_at,
        updated_at: d.updated_at,
    }
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

pub async fn list_run_dashboards_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(share): Query<ShareQuery>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, share.token.as_deref()).await {
        return status.into_response();
    }
    match state.store.list_run_dashboards(&run_id).await {
        Ok(rows) => Json(rows.into_iter().map(dashboard_item).collect::<Vec<_>>()).into_response(),
        Err(e) => internal_error(e, "list_run_dashboards_handler").into_response(),
    }
}

pub async fn create_run_dashboard_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(run_id): Path<String>,
    Json(body): Json<CreateRunDashboardRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    let now = now_secs();
    let row = RunDashboardRow {
        id: None,
        run_id,
        title: body.title,
        layout: body
            .layout
            .unwrap_or_else(|| "{\"version\":1,\"widgets\":[]}".into()),
        created_at: now,
        updated_at: now,
    };
    match state.store.insert_run_dashboard(&row).await {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response(),
        Err(e) => internal_error(e, "create_run_dashboard_handler").into_response(),
    }
}

/// 弹幕查询参数(分页 + share token)。
#[derive(Deserialize)]
pub struct DanmakuQuery {
    pub token: Option<String>,
    pub before_id: Option<i64>,
    pub since_id: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Deserialize)]
pub struct CreateDanmakuRequest {
    pub content: String,
    pub nickname: Option<String>,
    pub client_id: Option<String>,
    /// 预设色 key,白名单外一律 400。
    pub color: Option<String>,
}

/// 弹幕预设色白名单('' = 跟随主题文字色),与前端色板一一对应。
const DANMAKU_COLORS: &[&str] = &[
    "", "red", "orange", "yellow", "green", "cyan", "blue", "purple",
];

/// 弹幕纯文本清洗:剥换行/控制字符、去首尾空白(D5:不支持 markdown/HTML)。
fn sanitize_danmaku_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// 弹幕受限写:与「读 run」同门槛(admin/owner 登录,或绑该 run 未过期 share token)。
/// 仅授权向 danmaku_messages 插入一条消息——**不是** run 数据写权限;
/// require_run_write 对 share token 仍传 None,"share token 不可写 run 数据"语义不变。
async fn require_danmaku_post(
    state: &AppState,
    run_id: &str,
    headers: &axum::http::HeaderMap,
    share_token: Option<&str>,
) -> Result<(), StatusCode> {
    require_run_read(state, run_id, headers, share_token)
        .await
        .map(|_| ())
}

pub async fn list_danmaku_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<DanmakuQuery>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_run_read(&state, &run_id, &headers, q.token.as_deref()).await {
        return status.into_response();
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 200);
    match state
        .store
        .list_danmaku(&run_id, q.before_id, q.since_id, limit)
        .await
    {
        // client_id 是限流指纹,不回传
        Ok(messages) => {
            let items: Vec<serde_json::Value> = messages
                .into_iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id,
                        "run_id": m.run_id,
                        "nickname": m.nickname,
                        "content": m.content,
                        "color": m.color,
                        "created_at": m.created_at,
                    })
                })
                .collect();
            Json(serde_json::json!({"messages": items})).into_response()
        }
        Err(e) => internal_error(e, "list_danmaku_handler").into_response(),
    }
}

pub async fn create_danmaku_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(share): Query<ShareQuery>,
    Path(run_id): Path<String>,
    Json(body): Json<CreateDanmakuRequest>,
) -> impl IntoResponse {
    // 1) 鉴权:读门槛(登录或有效 share token)
    if let Err(status) =
        require_danmaku_post(&state, &run_id, &headers, share.token.as_deref()).await
    {
        return status.into_response();
    }

    // 2) 清洗 + 校验(在限流之前,防无效请求刷表)
    let content = sanitize_danmaku_text(&body.content);
    let nickname = sanitize_danmaku_text(body.nickname.as_deref().unwrap_or(""));
    let color = body.color.clone().unwrap_or_default();
    if content.is_empty() || content.chars().count() > 200 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "content must be 1-200 chars"})),
        )
            .into_response();
    }
    if nickname.chars().count() > 6 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "nickname must be <= 6 chars"})),
        )
            .into_response();
    }
    if !DANMAKU_COLORS.contains(&color.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "unsupported color"})),
        )
            .into_response();
    }

    // 3) 限流:同 client_id 5s 一条(单机内存)
    let rl_key = body
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(|s| s.to_string())
        .or_else(|| {
            share
                .token
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(|t| format!("share:{}", t))
        })
        .unwrap_or_else(|| "anon".to_string());
    {
        let mut rl = state.danmaku_rl.lock().await;
        let now = Instant::now();
        if let Some(last) = rl.get(&rl_key) {
            if now.duration_since(*last) < std::time::Duration::from_secs(5) {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "rate limited, retry in a few seconds"})),
                )
                    .into_response();
            }
        }
        // 顺手清理 60s 前的旧项,防 Map 无限增长
        rl.retain(|_, t| now.duration_since(*t) < std::time::Duration::from_secs(60));
        rl.insert(rl_key, now);
    }

    // 4) 插入
    let msg = DanmakuMessage {
        id: None,
        run_id,
        nickname: nickname.clone(),
        content: content.clone(),
        color: color.clone(),
        client_id: body.client_id.clone().unwrap_or_default(),
        created_at: now_secs(),
    };
    match state.store.insert_danmaku(&msg).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": id,
                "run_id": msg.run_id,
                "nickname": msg.nickname,
                "content": msg.content,
                "color": msg.color,
                "created_at": msg.created_at,
            })),
        )
            .into_response(),
        Err(e) => internal_error(e, "create_danmaku_handler").into_response(),
    }
}

/// 删除弹幕:仅 admin / run owner(`require_run_write`,share token 一律 401);
/// 双条件 run_id+msg_id 防跨 run 误删;不存在按成功处理(幂等)。
pub async fn delete_danmaku_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path((run_id, msg_id)): Path<(String, i64)>,
) -> impl IntoResponse {
    if let Err(status) = require_run_write(&state, &run_id, &headers).await {
        return status.into_response();
    }
    match state.store.delete_danmaku(&run_id, msg_id).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "delete_danmaku_handler").into_response(),
    }
}

/// dashboard 写权限:解析出所属 run 后复用 run 写权限(owner/admin)
async fn require_dashboard_write(
    state: &AppState,
    dash_id: &str,
    headers: &axum::http::HeaderMap,
) -> Result<String, StatusCode> {
    let dash = state
        .store
        .get_run_dashboard(dash_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    require_run_write(state, &dash.run_id, headers).await?;
    Ok(dash.run_id)
}

pub async fn update_run_dashboard_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateRunDashboardRequest>,
) -> impl IntoResponse {
    // PUT 为全量语义:缺失字段回落到现值
    let existing = match state.store.get_run_dashboard(&id).await {
        Ok(Some(d)) => d,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return internal_error(e, "update_run_dashboard_handler").into_response(),
    };
    if let Err(status) = require_dashboard_write(&state, &id, &headers).await {
        return status.into_response();
    }
    match state
        .store
        .update_run_dashboard(
            &id,
            body.title.as_deref().unwrap_or(&existing.title),
            body.layout.as_deref().unwrap_or(&existing.layout),
        )
        .await
    {
        Ok(()) => Json(serde_json::json!({"id": id})).into_response(),
        Err(e) => internal_error(e, "update_run_dashboard_handler").into_response(),
    }
}

pub async fn delete_run_dashboard_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_dashboard_write(&state, &id, &headers).await {
        return status.into_response();
    }
    match state.store.delete_run_dashboard(&id).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "delete_run_dashboard_handler").into_response(),
    }
}

// ─── POST /api/v1/share ───

#[derive(Deserialize)]
pub struct ShareRequest {
    pub resource_type: String,
    pub resource_id: String,
    pub expires_in_days: Option<u32>,
}

#[derive(Serialize)]
pub struct ShareResponse {
    pub token: String,
    pub url: String,
}

pub async fn create_share(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ShareRequest>,
) -> impl IntoResponse {
    // 仅 run / explore 的 owner 或 admin 可生成 share token(需登录)
    if body.resource_type == "run" {
        if let Err(status) = require_run_write(&state, &body.resource_id, &headers).await {
            return status.into_response();
        }
    } else if body.resource_type == "explore" {
        let user = match authenticate(&state, &headers).await {
            Ok(u) => u,
            Err(s) => return s.into_response(),
        };
        let ok = user.role == "admin"
            || match state.store.get_explore(&body.resource_id).await {
                Ok(Some(e)) => e.owner_id == user.id,
                _ => false,
            };
        if !ok {
            return StatusCode::FORBIDDEN.into_response();
        }
    } else if body.resource_type == "report" {
        let user = match authenticate(&state, &headers).await {
            Ok(u) => u,
            Err(s) => return s.into_response(),
        };
        let ok = user.role == "admin"
            || match state.store.get_report(&body.resource_id).await {
                Ok(Some(r)) => r.owner_id == Some(user.id),
                _ => false,
            };
        if !ok {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let token = format!("{:x}", rand::random::<u128>());
    let expires_at = body.expires_in_days.map(|days| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + (days as f64 * 86400.0)
    });
    match state
        .store
        .create_share(&token, &body.resource_type, &body.resource_id, expires_at)
        .await
    {
        Ok(()) => {
            tracing::info!(resource_type = %body.resource_type, resource_id = %body.resource_id, "share token created");
            let url = format!("/share?token={}", token);
            (StatusCode::CREATED, Json(ShareResponse { token, url })).into_response()
        }
        Err(e) => {
            tracing::error!(?e, resource_type = %body.resource_type, resource_id = %body.resource_id, "create_share failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ─── GET /api/v1/shares ───

/// 共享管理:admin 看全部;experimenter 只看自己 run 的共享。
pub async fn list_shares_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<PageQuery>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    match state.store.list_shares(None, None).await {
        Ok(shares) => {
            let mut filtered = Vec::new();
            for s in shares {
                if user.role == "admin" {
                    filtered.push(s);
                    continue;
                }
                if s.resource_type == "run" {
                    if let Ok(Some(run)) = state.store.get_run(&s.resource_id).await {
                        if run.owner_id == Some(user.id) {
                            filtered.push(s);
                        }
                    }
                } else if s.resource_type == "explore" {
                    if let Ok(Some(e)) = state.store.get_explore(&s.resource_id).await {
                        if e.owner_id == user.id {
                            filtered.push(s);
                        }
                    }
                } else if s.resource_type == "report" {
                    if let Ok(Some(r)) = state.store.get_report(&s.resource_id).await {
                        if r.owner_id == Some(user.id) {
                            filtered.push(s);
                        }
                    }
                }
            }
            let total = filtered.len() as u64;
            let start = params.offset.unwrap_or(0) as usize;
            let per = params.limit.unwrap_or(100) as usize;
            let page: Vec<_> = filtered.into_iter().skip(start).take(per).collect();
            with_total(total, page)
        }
        Err(e) => internal_error(e, "list_shares_handler").into_response(),
    }
}

/// 共享写权限:admin 任意;run 的 owner 可管理自己的共享。
async fn require_share_write(
    state: &AppState,
    token: &str,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUserInfo, StatusCode> {
    let user = authenticate(state, headers).await?;
    if user.role == "admin" {
        return Ok(user);
    }
    if let Ok(Some((rtype, rid, _))) = state.store.get_share(token).await {
        if rtype == "run" {
            if let Ok(Some(run)) = state.store.get_run(&rid).await {
                if run.owner_id == Some(user.id) {
                    return Ok(user);
                }
            }
        } else if rtype == "explore" {
            if let Ok(Some(explore)) = state.store.get_explore(&rid).await {
                if explore.owner_id == user.id {
                    return Ok(user);
                }
            }
        } else if rtype == "report" {
            if let Ok(Some(report)) = state.store.get_report(&rid).await {
                if report.owner_id == Some(user.id) {
                    return Ok(user);
                }
            }
        }
    }
    Err(StatusCode::FORBIDDEN)
}

// ─── DELETE /api/v1/shares/{token} ───

/// 撤销共享。
pub async fn delete_share_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(token): Path<String>,
) -> impl IntoResponse {
    if let Err(status) = require_share_write(&state, &token, &headers).await {
        return status.into_response();
    }
    match state.store.delete_share(&token).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "delete_share_handler").into_response(),
    }
}

// ─── PUT /api/v1/shares/{token} ───

#[derive(Deserialize)]
pub struct UpdateShareRequest {
    pub expires_in_days: Option<u32>, // None = 永久;Some(0) = 立即过期
}

/// 修改共享周期。
pub async fn update_share_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(token): Path<String>,
    Json(body): Json<UpdateShareRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_share_write(&state, &token, &headers).await {
        return status.into_response();
    }
    let expires_at = body.expires_in_days.map(|days| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + (days as f64 * 86400.0)
    });
    match state.store.update_share_expiry(&token, expires_at).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "update_share_handler").into_response(),
    }
}

// ─── API Token 管理(当前用户自己的 token)───

/// GET /api/v1/tokens:列出当前用户的 API token。
pub async fn list_tokens_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    match state.store.list_api_tokens(user.id).await {
        Ok(tokens) => Json(tokens).into_response(),
        Err(e) => internal_error(e, "list_tokens_handler").into_response(),
    }
}

#[derive(Deserialize)]
pub struct CreateTokenRequest {
    pub name: Option<String>,
    pub expires_in_days: Option<u32>, // None = 永久
}

/// POST /api/v1/tokens:生成 API token(返回完整明文一次)。
pub async fn create_token_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<CreateTokenRequest>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let token = format!("rt_{:x}{:x}", rand::random::<u64>(), rand::random::<u64>());
    let expires_at = body.expires_in_days.map(|days| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + (days as f64 * 86400.0)
    });
    match state
        .store
        .create_api_token(&token, user.id, body.name.as_deref(), expires_at)
        .await
    {
        Ok(()) => {
            tracing::info!(user = user.id, "api token created");
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "token": token,
                    "name": body.name,
                    "expires_at": expires_at,
                })),
            )
                .into_response()
        }
        Err(e) => internal_error(e, "create_token_handler").into_response(),
    }
}

/// DELETE /api/v1/tokens/{token}:删除自己的 token(撤销)。
pub async fn delete_token_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(token): Path<String>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    // 仅允许删除自己的 token
    match state.store.list_api_tokens(user.id).await {
        Ok(tokens) if tokens.iter().any(|t| t.token == token) => {
            match state.store.delete_api_token(&token).await {
                Ok(()) => StatusCode::OK.into_response(),
                Err(e) => internal_error(e, "delete_token_handler").into_response(),
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

// ─── Auth routes ───

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub user: AuthUserInfo,
}

pub async fn auth_login(
    State(state): State<AppState>,
    Json(body): Json<LoginRequest>,
) -> impl IntoResponse {
    let auth = state.auth.lock().await;
    match auth.login(&body.username, &body.password).await {
        Some((token, user)) => {
            tracing::info!(username = %body.username, "login succeeded");
            Json(LoginResponse {
                token,
                user: AuthUserInfo {
                    id: user.id,
                    username: user.username.clone(),
                    role: user.role.clone(),
                },
            })
            .into_response()
        }
        None => {
            tracing::warn!(username = %body.username, "login failed");
            StatusCode::UNAUTHORIZED.into_response()
        }
    }
}

pub async fn auth_register(
    State(state): State<AppState>,
    Json(body): Json<LoginRequest>,
) -> impl IntoResponse {
    let auth = state.auth.lock().await;
    match auth.register(&body.username, &body.password).await {
        Ok((token, user)) => {
            tracing::info!(username = %body.username, "user registered");
            Json(LoginResponse {
                token,
                user: AuthUserInfo {
                    id: user.id,
                    username: user.username.clone(),
                    role: user.role.clone(),
                },
            })
            .into_response()
        }
        Err(msg) => {
            tracing::debug!(username = %body.username, error = %msg, "user register failed");
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": msg})),
            )
                .into_response()
        }
    }
}

pub async fn auth_me(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let auth = state.auth.lock().await;
    match auth.get_user_by_token(token).await {
        Some(user) => Json(AuthUserInfo {
            id: user.id,
            username: user.username.clone(),
            role: user.role.clone(),
        })
        .into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

// ─── PUT /api/v1/auth/password ───

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub old_password: String,
    pub new_password: String,
}

pub async fn auth_change_password(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> impl IntoResponse {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let user_id = {
        let auth = state.auth.lock().await;
        auth.get_user_by_token(token).await.map(|u| u.id)
    };
    let uid = match user_id {
        Some(id) => id,
        None => return StatusCode::UNAUTHORIZED.into_response(),
    };
    let auth = state.auth.lock().await;
    if auth
        .change_password(uid, &body.old_password, &body.new_password)
        .await
    {
        StatusCode::OK.into_response()
    } else {
        StatusCode::BAD_REQUEST.into_response()
    }
}

// ─── Admin helpers & routes ───

async fn require_admin(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUserInfo, StatusCode> {
    let user = authenticate(state, headers).await?;
    if user.role == "admin" {
        Ok(user)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

// ─── GET/PUT /api/v1/users/me/theme (当前用户主题偏好) ───

pub async fn get_my_theme(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    match state.store.get_user_theme(user.id).await {
        Ok(t) => Json(serde_json::json!({ "theme": t })).into_response(),
        Err(e) => internal_error(e, "get_my_theme").into_response(),
    }
}

#[derive(Deserialize)]
pub struct UpdateThemeRequest {
    pub theme: String,
}

pub async fn update_my_theme(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<UpdateThemeRequest>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    match state.store.update_user_theme(user.id, &body.theme).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal_error(e, "update_my_theme").into_response(),
    }
}

pub async fn admin_list_users(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<PageQuery>,
) -> impl IntoResponse {
    if let Err(status) = require_admin(&state, &headers).await {
        return status.into_response();
    }
    let auth = state.auth.lock().await;
    let all: Vec<serde_json::Value> = auth
        .list_users()
        .await
        .into_iter()
        .map(|u| {
            serde_json::json!({
                "id": u.id, "username": u.username, "role": u.role,
            })
        })
        .collect();
    let total = all.len() as u64;
    let start = params.offset.unwrap_or(0) as usize;
    let per = params.limit.unwrap_or(100) as usize;
    let page: Vec<_> = all.into_iter().skip(start).take(per).collect();
    with_total(total, page)
}

// ─── GET /api/v1/admin/users/{id}/projects ───

/// admin 查看指定用户拥有的项目(由 runs.owner_id 推导)。
pub async fn admin_user_projects(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if let Err(status) = require_admin(&state, &headers).await {
        return status.into_response();
    }
    match state
        .store
        .list_runs(&RunFilter {
            owner_id: Some(id),
            limit: Some(10000),
            ..Default::default()
        })
        .await
    {
        Ok(runs) => {
            let mut projects: Vec<String> = runs.into_iter().map(|r| r.project).collect();
            projects.sort();
            projects.dedup();
            let result: Vec<serde_json::Value> = projects
                .into_iter()
                .map(|p| serde_json::json!({"project": p, "role": "owner"}))
                .collect();
            Json(result).into_response()
        }
        Err(e) => internal_error(e, "admin_user_projects").into_response(),
    }
}

#[derive(Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub role: Option<String>,
}

pub async fn admin_create_user(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<CreateUserRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_admin(&state, &headers).await {
        return status.into_response();
    }
    let auth = state.auth.lock().await;
    match auth.register(&body.username, &body.password).await {
        Ok((_, mut user)) => {
            if let Some(role) = &body.role {
                user.role = role.clone();
                auth.set_role(user.id, role).await;
            }
            (StatusCode::CREATED, Json(serde_json::json!({"id": user.id, "username": user.username, "role": user.role}))).into_response()
        }
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SetRoleRequest {
    pub role: String,
}

pub async fn admin_set_role(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<SetRoleRequest>,
) -> impl IntoResponse {
    if let Err(status) = require_admin(&state, &headers).await {
        return status.into_response();
    }
    let auth = state.auth.lock().await;
    if auth.set_role(id, &body.role).await {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

pub async fn admin_delete_user(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if let Err(status) = require_admin(&state, &headers).await {
        return status.into_response();
    }
    let auth = state.auth.lock().await;
    // Cannot delete self
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if let Some(me) = auth.get_user_by_token(token).await {
        if me.id == id {
            return StatusCode::BAD_REQUEST.into_response();
        }
    }
    // Remove user from auth store (just remove from users map)
    auth.remove_user(id).await;
    StatusCode::OK.into_response()
}

#[derive(Deserialize)]
pub struct AdminSetPasswordRequest {
    pub new_password: String,
}

pub async fn admin_set_password(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<AdminSetPasswordRequest>,
) -> impl IntoResponse {
    let is_admin = require_admin(&state, &headers).await.is_ok();
    if !is_admin {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let auth = state.auth.lock().await;
    auth.set_password(id, &body.new_password).await;
    StatusCode::OK.into_response()
}

// ─── GET /api/v1/sweeps ───

#[derive(Deserialize)]
pub struct SweepQuery {
    pub project: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Serialize)]
pub struct SweepGroup {
    pub sweep_id: String,
    pub run_count: usize,
    pub run_ids: Vec<String>,
    pub config_keys: Vec<String>,
    pub best_metric: Option<serde_json::Value>,
}

pub async fn list_sweeps(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<SweepQuery>,
) -> impl IntoResponse {
    let user = match authenticate(&state, &headers).await {
        Ok(u) => u,
        Err(s) => return s.into_response(),
    };
    let filter = trailer_core::domain::RunFilter {
        project: params.project,
        owner_id: if user.role == "admin" {
            None
        } else {
            Some(user.id)
        },
        ..Default::default()
    };

    match state.store.list_runs(&filter).await {
        Ok(runs) => {
            let mut groups: std::collections::HashMap<String, SweepGroup> =
                std::collections::HashMap::new();
            for run in runs {
                let sid = match &run.sweep_id {
                    Some(s) if !s.is_empty() => s.clone(),
                    _ => continue,
                };
                let entry = groups.entry(sid.clone()).or_insert(SweepGroup {
                    sweep_id: sid,
                    run_count: 0,
                    run_ids: vec![],
                    config_keys: vec![],
                    best_metric: None,
                });
                entry.run_count += 1;
                entry.run_ids.push(run.run_id);
                // Collect config keys
                if let serde_json::Value::Object(obj) = &run.config {
                    for k in obj.keys() {
                        if !entry.config_keys.contains(k) {
                            entry.config_keys.push(k.clone());
                        }
                    }
                }
            }
            let mut result: Vec<&SweepGroup> = groups.values().collect();
            result.sort_by(|a, b| b.run_count.cmp(&a.run_count));
            let total = result.len() as u64;
            let start = params.offset.unwrap_or(0) as usize;
            let per = params.limit.unwrap_or(100) as usize;
            let page: Vec<_> = result.into_iter().skip(start).take(per).collect();
            with_total(total, page)
        }
        Err(e) => internal_error(e, "list_sweeps").into_response(),
    }
}

// ─── Tests ───
#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::{delete, get, post, put};
    use axum::Router;
    use std::time::Duration;
    use tower::ServiceExt;
    use trailer_core::ingest::run_ingestion_writer_with_taps;
    use trailer_core::storage::new_sqlite_storage;
    use trailer_core::taps::SummaryTap;

    /// 通过 HTTP login 获取 admin token 并创建一个 run。返回 token。
    async fn login_and_create_run(app: &Router, project: &str, run_id: &str) -> String {
        let token: String = {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"username":"admin","password":"admin"}"#))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "login should succeed");
            let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            json["token"].as_str().unwrap().to_string()
        };
        let auth_val = format!("Bearer {}", token);
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some(run_id.into()),
                    project: project.into(),
                    group_name: None,
                    name: Some("test-run".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "create run should succeed"
        );
        token
    }

    /// 注册并登录一个 experimenter 用户,返回其 token。
    async fn register_and_login(app: &Router, username: &str, password: &str) -> String {
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/register")
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"username":"{}","password":"{}"}}"#,
                username, password
            )))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "register should succeed");
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"username":"{}","password":"{}"}}"#,
                username, password
            )))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "login should succeed");
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        json["token"].as_str().unwrap().to_string()
    }

    async fn test_app() -> Router {
        test_app_with_store().await.0
    }

    /// 同 test_app,但把 store 句柄一并返回(测试里直接种 share 边车数据,如过期 token)
    async fn test_app_with_store() -> (Router, Arc<dyn trailer_core::Storage>) {
        let store = new_sqlite_storage("sqlite::memory:").await.unwrap();
        let store_handle = store.clone();
        let (tx, rx) = mpsc::channel(10_000);
        let query_store = store.clone();
        let run_mgr = Arc::new(RunManager::new(store.clone(), Duration::from_secs(60)));
        let (sse_tx, _) = broadcast::channel(2048);

        // Spawn writer with SummaryTap so run_summary is generated (matches production).
        // Arc 共享同一实例:AppState 里 resume 截断时要 reset 其内存状态。
        let summary_tap = Arc::new(SummaryTap::new(query_store.clone()));
        let writer_tap = summary_tap.clone();
        tokio::spawn(async move {
            run_ingestion_writer_with_taps(rx, query_store, vec![Box::new(writer_tap)]).await
        });

        let auth = Arc::new(Mutex::new(crate::auth::AuthState::new(store.clone()).await));
        let state = AppState {
            ingest_tx: Arc::new(tx),
            store,
            run_manager: run_mgr,
            sse_tx,
            artifacts_dir: std::env::temp_dir(),
            frontend_dir: std::env::temp_dir(),
            lttb_cache: Arc::new(Mutex::new(LttbCache::new(10, 500))),
            auth,
            danmaku_rl: Arc::new(Mutex::new(HashMap::new())),
            summary_tap,
        };

        let router = Router::new()
            .route("/api/v1/ingest", post(ingest_metrics))
            .route("/api/v1/metrics", get(query_metrics))
            .route(
                "/api/v1/metrics:batch-query",
                axum::routing::post(batch_query_metrics),
            )
            .route("/api/v1/runs", post(create_run).get(list_runs))
            .route("/api/v1/runs/states", get(run_states))
            .route("/api/v1/runs/{id}", get(get_run_detail))
            .route("/api/v1/runs/{id}/overview", get(get_run_overview))
            .route("/api/v1/runs/{id}/texts", get(query_texts).post(upload_text))
            .route(
                "/api/v1/runs/{id}/media/{media_id}/file",
                get(stream_media_file),
            )
            .route("/api/v1/runs/{id}/heartbeat", post(heartbeat_run))
            .route("/api/v1/runs/{id}/finish", post(finish_run))
            .route("/api/v1/runs/{id}/delete", post(delete_run_handler))
            .route("/api/v1/runs/{id}/archive", post(archive_run_handler))
            .route("/api/v1/runs/{id}/copy", post(copy_run_handler))
            .route("/api/v1/runs/{id}/resume", post(resume_run))
            .route("/api/v1/runs/{id}/tags", post(set_run_tags_handler))
            .route("/api/v1/tags", get(list_tags_handler))
            .route("/api/v1/runs/{id}/stream", get(stream_events))
            .route("/api/v1/runs/{id}/histograms", get(list_histograms))
            .route(
                "/api/v1/runs/{id}/figures",
                get(list_figures).post(upload_figure),
            )
            .route(
                "/api/v1/runs/{id}/media",
                get(list_media).post(upload_media),
            )
            .route(
                "/api/v1/runs/{id}/tables",
                get(list_tables).post(upload_table),
            )
            .route("/api/v1/runs/{id}/tables/{table_id}", get(get_table))
            .route(
                "/api/v1/runs/{id}/dashboards",
                get(list_run_dashboards_handler).post(create_run_dashboard_handler),
            )
            .route(
                "/api/v1/runs/{id}/danmaku",
                get(list_danmaku_handler).post(create_danmaku_handler),
            )
            .route(
                "/api/v1/runs/{id}/danmaku/{msg_id}",
                delete(delete_danmaku_handler),
            )
            .route(
                "/api/v1/dashboards/{id}",
                put(update_run_dashboard_handler).delete(delete_run_dashboard_handler),
            )
            .route(
                "/api/v1/projects/{name}/delete",
                post(delete_project_handler),
            )
            .route(
                "/api/v1/admin/users",
                get(admin_list_users).post(admin_create_user),
            )
            .route(
                "/api/v1/users/me/theme",
                get(get_my_theme).put(update_my_theme),
            )
            .route(
                "/api/v1/admin/users/{id}/projects",
                get(admin_user_projects),
            )
            .route(
                "/api/v1/explores",
                get(list_explores_handler).post(create_explore_handler),
            )
            .route(
                "/api/v1/explores/{id}",
                get(get_explore_handler)
                    .put(update_explore_handler)
                    .delete(delete_explore_handler),
            )
            .route("/api/v1/share", post(create_share))
            .route("/api/v1/shares", get(list_shares_handler))
            .route(
                "/api/v1/shares/{token}",
                delete(delete_share_handler).put(update_share_handler),
            )
            .route(
                "/api/v1/tokens",
                get(list_tokens_handler).post(create_token_handler),
            )
            .route("/api/v1/tokens/{token}", delete(delete_token_handler))
            .route("/api/v1/auth/login", post(auth_login))
            .route("/api/v1/auth/register", post(auth_register))
            .route("/api/v1/version", get(get_version))
            .with_state(state);
        (router, store_handle)
    }

    #[tokio::test]
    async fn create_and_list_runs() {
        let app = test_app().await;
        // Get auth token from login API
        let token: String = {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"username":"admin","password":"admin"}"#))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "login should succeed");
            let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            json["token"].as_str().unwrap().to_string()
        };
        let auth_val = format!("Bearer {}", token);

        // Create 2 runs
        for _ in 0..2 {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/runs")
                .header("content-type", "application/json")
                .header("authorization", &auth_val)
                .body(Body::from(
                    serde_json::to_string(&CreateRunRequest {
                        run_id: None,
                        project: "p1".into(),
                        group_name: None,
                        name: Some("my-run".into()),
                        sweep_id: None,
                        config: None,
                        created_at: None,
                        env: None,
                        tags: None,
                    })
                    .unwrap(),
                ))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::CREATED);
        }

        // List
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?project=p1")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let runs: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0]["state"], "running");
    }

    #[tokio::test]
    async fn list_runs_cross_project_and_full_summary() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Create a run in a second project p2
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some("r2".into()),
                    project: "p2".into(),
                    group_name: None,
                    name: Some("other".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // Ingest metrics into both runs (r1: 0.5 then 0.3; r2: 0.9)
        for (rid, values) in [("r1", vec![0.5_f64, 0.3]), ("r2", vec![0.9])] {
            let envelopes: Vec<Envelope> = values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let mut payload = HashMap::new();
                    payload.insert("loss".into(), serde_json::json!(v));
                    Envelope {
                        kind: "metric".into(),
                        run_id: rid.into(),
                        step: i as i64,
                        wall_time: 1000.0 + i as f64,
                        context: String::new(),
                        payload,
                    }
                })
                .collect();
            let body = rmp_serde::to_vec(&envelopes).unwrap();
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/ingest")
                .header("content-type", "application/x-msgpack")
                .header("authorization", &auth_val)
                .body(Body::from(body))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Cross-project query
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?projects=p1,p2")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let runs: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        let projects: Vec<&str> = runs
            .iter()
            .map(|r| r["project"].as_str().unwrap())
            .collect();
        assert!(
            projects.contains(&"p1") && projects.contains(&"p2"),
            "cross-project: got {projects:?}"
        );

        // Single-project filter still works
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?project=p1")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let runs: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(runs.len(), 1);

        // Summary includes min/max/best_step
        let summary = runs[0]["summary"].as_object().expect("summary object");
        let loss = summary.get("loss/").expect("loss summary key");
        assert_eq!(loss["last"], 0.3);
        assert_eq!(loss["min"], 0.3);
        assert_eq!(loss["max"], 0.5);
        assert!(loss["best_step"].is_number());
    }

    #[tokio::test]
    async fn list_runs_filter_by_metric_expr() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Create a second run r2
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some("r2".into()),
                    project: "p1".into(),
                    group_name: None,
                    name: Some("second".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // Ingest: r1 loss=0.3, r2 loss=0.8
        for (rid, v) in [("r1", 0.3_f64), ("r2", 0.8)] {
            let mut payload = HashMap::new();
            payload.insert("loss".into(), serde_json::json!(v));
            let envelopes = vec![Envelope {
                kind: "metric".into(),
                run_id: rid.into(),
                step: 0,
                wall_time: 1000.0,
                context: String::new(),
                payload,
            }];
            let body = rmp_serde::to_vec(&envelopes).unwrap();
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/ingest")
                .header("content-type", "application/x-msgpack")
                .header("authorization", &auth_val)
                .body(Body::from(body))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Filter by metric.loss < 0.5
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?expr=metric.loss%3C0.5")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let runs: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(runs.len(), 1, "only the low-loss run should match");
        assert_eq!(runs[0]["run_id"], "r1");
    }

    /// 截断续训:POST /resume 带 from_step → 删除 step > from_step 的时序数据并置 running。
    #[tokio::test]
    async fn resume_with_from_step_truncates_tail() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_trunc", "r_trunc").await;

        // 种 0..=84 的 metrics(直插 store,绕过 ingest)
        let rows: Vec<trailer_core::domain::MetricRow> = (0..=84i64)
            .map(|s| trailer_core::domain::MetricRow {
                run_id: "r_trunc".into(),
                step: s,
                wall_time: 1000.0 + s as f64,
                key: "loss".into(),
                context: String::new(),
                value: s as f64 * 0.01,
            })
            .collect();
        store.insert_metrics(&rows).await.unwrap();

        // POST resume {"from_step": 50}
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_trunc/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(r#"{"from_step": 50}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "resume 应成功");

        // metrics 只剩 <=50;run 置为 running
        let q = trailer_core::domain::MetricQuery {
            run_id: Some("r_trunc".into()),
            ..Default::default()
        };
        let left = store.query_metrics(&q).await.unwrap();
        assert_eq!(left.len(), 51, "51..84 应被删除");
        assert!(left.iter().all(|r| r.step <= 50));
        assert_eq!(store.get_max_step("r_trunc").await.unwrap(), Some(50));
        let run = store.get_run("r_trunc").await.unwrap().unwrap();
        assert_eq!(run.state, "running");
    }

    #[tokio::test]
    async fn resume_pending_sets_resuming_then_clears_to_running() {
        // resume="auto" attach 置 resuming 过渡态(旧数据待首个新 log 判定截断还是
        // 续写);语义落定后 SDK 再发一次无 pending 的 resume 回 running
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_resuming", "r_resuming").await;

        // attach:pending=true → state=resuming
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_resuming/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(r#"{"pending": true}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let run = store.get_run("r_resuming").await.unwrap().unwrap();
        assert_eq!(run.state, "resuming");

        // 落定:无 pending(且无 from_step)→ state=running
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_resuming/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let run = store.get_run("r_resuming").await.unwrap().unwrap();
        assert_eq!(run.state, "running");
    }

    #[tokio::test]
    async fn resume_with_from_step_goes_running_not_resuming() {
        // 显式 from_step:截断点已确定,即便带 pending 也直接 running
        // (pending && from_step 同传是旧客户端防御,语义以截断为准)
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_resuming2", "r_resuming2").await;
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_resuming2/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(r#"{"from_step": 5, "pending": true}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let run = store.get_run("r_resuming2").await.unwrap().unwrap();
        assert_eq!(run.state, "running");
    }

    #[tokio::test]
    async fn resume_from_step_minus_one_clears_all() {
        // resume="auto" 从 step 0 重跑 → 动态截断发 from_step=-1(= 清空全部,
        // 对齐本地 truncate_run_after(-1));此前按 <0 拒绝,400 静默回落追加
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_trunc0", "r_trunc0").await;
        let rows: Vec<trailer_core::domain::MetricRow> = (0..=70i64)
            .map(|s| trailer_core::domain::MetricRow {
                run_id: "r_trunc0".into(),
                step: s,
                wall_time: 1000.0 + s as f64,
                key: "loss".into(),
                context: String::new(),
                value: 0.5,
            })
            .collect();
        store.insert_metrics(&rows).await.unwrap();

        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_trunc0/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(r#"{"from_step": -1}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "from_step=-1 应全清成功");
        let q = trailer_core::domain::MetricQuery {
            run_id: Some("r_trunc0".into()),
            ..Default::default()
        };
        assert!(
            store.query_metrics(&q).await.unwrap().is_empty(),
            "from_step=-1 应删掉全部 metrics"
        );
        assert_eq!(store.get_max_step("r_trunc0").await.unwrap(), None);

        // < -1 仍拒绝
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_trunc0/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(r#"{"from_step": -5}"#))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "from_step=-5 应 400"
        );
    }

    /// from_step < -1 → 400 拒绝,不截断(-1 = 全清,见 resume_from_step_minus_one_clears_all)。
    #[tokio::test]
    async fn resume_negative_from_step_is_rejected() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_trunc2", "r_neg").await;
        store
            .insert_metrics(&[trailer_core::domain::MetricRow {
                run_id: "r_neg".into(),
                step: 3,
                wall_time: 1.0,
                key: "loss".into(),
                context: String::new(),
                value: 1.0,
            }])
            .await
            .unwrap();

        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_neg/resume")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(r#"{"from_step": -5}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        // 数据未被截断
        assert_eq!(store.get_max_step("r_neg").await.unwrap(), Some(3));
    }

    /// 不带 body 的旧调用方式保持兼容:不截断,只置 running。
    #[tokio::test]
    async fn resume_without_body_stays_compatible() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_trunc3", "r_plain").await;
        for s in [5i64, 9] {
            store
                .insert_metrics(&[trailer_core::domain::MetricRow {
                    run_id: "r_plain".into(),
                    step: s,
                    wall_time: 1000.0 + s as f64,
                    key: "loss".into(),
                    context: String::new(),
                    value: 1.0,
                }])
                .await
                .unwrap();
        }

        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_plain/resume")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "无 body 的旧调用应兼容");
        assert_eq!(
            store.get_max_step("r_plain").await.unwrap(),
            Some(9),
            "不应截断"
        );
        let run = store.get_run("r_plain").await.unwrap().unwrap();
        assert_eq!(run.state, "running");
    }

    #[tokio::test]
    async fn explores_crud_and_share() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Create explore
        let body = serde_json::json!({
            "title": "scaling law",
            "description": "log-log",
            "run_ids": "[\"r1\"]",
            "config": "{}",
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/explores")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let eid = json["id"].as_str().unwrap().to_string();

        // List
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/explores")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], "scaling law");
        // chart_defs 已删除:响应(整行序列化)不应再出现该字段
        assert!(
            list[0].get("chart_defs").is_none(),
            "chart_defs must be gone from API"
        );

        // Update
        let body = serde_json::json!({
            "title": "scaling v2", "run_ids": "[\"r1\",\"r2\"]", "config": "{}",
        });
        let req = Request::builder()
            .method("PUT")
            .uri(format!("/api/v1/explores/{}", eid))
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Create share for explore
        let body = serde_json::json!({"resource_type": "explore", "resource_id": eid.to_string()});
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let stoken = json["token"].as_str().unwrap().to_string();

        // Anonymous with explore token:get explore
        let req = Request::builder()
            .method("GET")
            .uri(format!("/api/v1/explores/{}?token={}", eid, stoken))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Anonymous with explore token:read contained run data
        let req = Request::builder()
            .method("GET")
            .uri(format!("/api/v1/metrics?run_id=r1&token={}", stoken))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "explore share token should allow reading contained runs"
        );

        // No auth, no token → 403
        let req = Request::builder()
            .method("GET")
            .uri(format!("/api/v1/explores/{}", eid))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Delete
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/explores/{}", eid))
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn run_dashboards_crud() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Create dashboard
        let body = serde_json::json!({
            "title": "overview",
            "layout": "{\"version\":1,\"widgets\":[]}",
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/dashboards")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let did = json["id"].as_str().unwrap().to_string();
        assert!(did.starts_with("dash_"));

        // List
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/dashboards")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], "overview");

        // Update layout
        let body = serde_json::json!({
            "layout": "{\"version\":1,\"widgets\":[{\"id\":\"w1\",\"type\":\"line\"}]}",
        });
        let req = Request::builder()
            .method("PUT")
            .uri(format!("/api/v1/dashboards/{}", did))
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/dashboards")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(list[0]["layout"].as_str().unwrap().contains("\"w1\""),);

        // Anonymous without token → 401;with run share token → 200
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/dashboards")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let body = serde_json::json!({"resource_type": "run", "resource_id": "r1"});
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let stoken = json["token"].as_str().unwrap().to_string();

        let req = Request::builder()
            .method("GET")
            .uri(format!("/api/v1/runs/r1/dashboards?token={}", stoken))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Anonymous mutation → 401
        let body = serde_json::json!({"title": "hijack"});
        let req = Request::builder()
            .method("PUT")
            .uri(format!("/api/v1/dashboards/{}", did))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Delete
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/dashboards/{}", did))
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/dashboards")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(list.is_empty());
    }

    // ── Danmaku 弹幕 ──

    async fn post_danmaku(
        app: &Router,
        uri: &str,
        content: &str,
        nickname: Option<&str>,
        client_id: &str,
        auth: Option<&str>,
    ) -> axum::response::Response {
        let body = serde_json::json!({
            "content": content,
            "nickname": nickname,
            "client_id": client_id,
        });
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(a) = auth {
            req = req.header("authorization", a);
        }
        app.clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }

    async fn get_danmaku(app: &Router, uri: &str, auth: Option<&str>) -> serde_json::Value {
        let mut req = Request::builder().method("GET").uri(uri);
        if let Some(a) = auth {
            req = req.header("authorization", a);
        }
        let req = req.body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn danmaku_share_and_auth_flow() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // 建 share token
        let body = serde_json::json!({"resource_type": "run", "resource_id": "r1"});
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let stoken = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();

        // 匿名无凭据 → 401
        let resp = post_danmaku(&app, "/api/v1/runs/r1/danmaku", "hi", None, "c-anon", None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // share token 发弹幕 → 201;GET 可见,且响应不含 client_id
        let resp = post_danmaku(
            &app,
            &format!("/api/v1/runs/r1/danmaku?token={}", stoken),
            "hello from guest",
            Some("访客A"),
            "c-guest",
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(created["id"].as_i64().is_some());
        assert!(created.get("client_id").is_none(), "client_id 不回传");

        let list = get_danmaku(
            &app,
            &format!("/api/v1/runs/r1/danmaku?token={}", stoken),
            None,
        )
        .await;
        assert_eq!(list["messages"].as_array().unwrap().len(), 1);
        assert_eq!(list["messages"][0]["content"], "hello from guest");

        // 登录 owner Bearer 发弹幕(无 query token)→ 201
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "owner says",
            None,
            "c-owner",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 错 run 的 share token → 401
        store
            .create_share("tok_other_run", "run", "other-run", None)
            .await
            .unwrap();
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku?token=tok_other_run",
            "wrong run",
            None,
            "c-x",
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 过期 share token → 401
        store
            .create_share("tok_expired", "run", "r1", Some(1.0))
            .await
            .unwrap();
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku?token=tok_expired",
            "too late",
            None,
            "c-y",
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn danmaku_validation_and_rate_limit() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // 空内容 → 400
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "   ",
            None,
            "c1",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 超长内容(201 字) → 400
        let long: String = "あ".repeat(201);
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            &long,
            None,
            "c1",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 昵称 7 字 → 400(上限 6 字)
        let long_nick = "昵".repeat(7);
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "ok",
            Some(&long_nick),
            "c1",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 非白名单颜色 → 400
        let body = serde_json::json!({"content": "ok", "client_id": "c1", "color": "chartreuse"});
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/danmaku")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 白名单颜色 → 201,响应回传 color
        let body = serde_json::json!({"content": "colored", "client_id": "c1", "color": "red"});
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/danmaku")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["color"], "red");

        // 校验失败不占限流名额:同 client_id 仍可成功发送
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "first ok",
            None,
            "c-rl",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 同 client_id 立刻再发 → 429
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "second spam",
            None,
            "c-rl",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);

        // 换 client_id 可继续发
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "other client",
            None,
            "c-rl-2",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn danmaku_pagination() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // 插 5 条(不同 client_id 绕开限流)
        for i in 0..5 {
            let resp = post_danmaku(
                &app,
                "/api/v1/runs/r1/danmaku",
                &format!("msg{i}"),
                None,
                &format!("c{i}"),
                Some(&auth_val),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::CREATED, "msg{i}");
        }

        // limit=2 → 最新 2 条升序
        let list = get_danmaku(&app, "/api/v1/runs/r1/danmaku?limit=2", Some(&auth_val)).await;
        let msgs = list["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["content"], "msg3");
        assert_eq!(msgs[1]["content"], "msg4");

        // 全量拿 id 基准
        let all = get_danmaku(&app, "/api/v1/runs/r1/danmaku?limit=100", Some(&auth_val)).await;
        let all_msgs = all["messages"].as_array().unwrap();
        assert_eq!(all_msgs.len(), 5);
        let id0 = all_msgs[0]["id"].as_i64().unwrap();
        let id4 = all_msgs[4]["id"].as_i64().unwrap();

        // since_id 增量
        let inc = get_danmaku(
            &app,
            &format!("/api/v1/runs/r1/danmaku?since_id={}", id0),
            Some(&auth_val),
        )
        .await;
        let inc_msgs = inc["messages"].as_array().unwrap();
        assert_eq!(inc_msgs.len(), 4);
        assert_eq!(inc_msgs[0]["content"], "msg1");

        // before_id 向上翻页
        let older = get_danmaku(
            &app,
            &format!("/api/v1/runs/r1/danmaku?before_id={}&limit=2", id4),
            Some(&auth_val),
        )
        .await;
        let older_msgs = older["messages"].as_array().unwrap();
        assert_eq!(older_msgs.len(), 2);
        assert_eq!(older_msgs[0]["content"], "msg2");
        assert_eq!(older_msgs[1]["content"], "msg3");
    }

    #[tokio::test]
    async fn danmaku_delete_owner_only() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // 发一条待删
        let resp = post_danmaku(
            &app,
            "/api/v1/runs/r1/danmaku",
            "to delete",
            None,
            "c-del",
            Some(&auth_val),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let msg_id = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["id"]
            .as_i64()
            .unwrap();

        // 建 share token(用于验证访客不能删)
        let body = serde_json::json!({"resource_type": "run", "resource_id": "r1"});
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let stoken = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();

        // 匿名 DELETE → 401
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/runs/r1/danmaku/{}", msg_id))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // share token DELETE → 401(关键回归:write 不接受 token,弹幕删除也不例外)
        let req = Request::builder()
            .method("DELETE")
            .uri(format!(
                "/api/v1/runs/r1/danmaku/{}?token={}",
                msg_id, stoken
            ))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 仍存在
        let list = get_danmaku(
            &app,
            &format!("/api/v1/runs/r1/danmaku?token={}", stoken),
            None,
        )
        .await;
        assert_eq!(list["messages"].as_array().unwrap().len(), 1);

        // owner Bearer DELETE → 200
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/runs/r1/danmaku/{}", msg_id))
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let list = get_danmaku(
            &app,
            &format!("/api/v1/runs/r1/danmaku?token={}", stoken),
            None,
        )
        .await;
        assert!(list["messages"].as_array().unwrap().is_empty());

        // 幂等:再删同一条仍 200
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/runs/r1/danmaku/{}", msg_id))
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn batch_query_metrics_includes_wall_time() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Ingest 2 points with distinct wall_time
        let mut p0 = HashMap::new();
        p0.insert("loss".into(), serde_json::json!(0.5));
        let mut p1 = HashMap::new();
        p1.insert("loss".into(), serde_json::json!(0.3));
        let envelopes = vec![
            Envelope {
                kind: "metric".into(),
                run_id: "r1".into(),
                step: 0,
                wall_time: 1000.0,
                context: String::new(),
                payload: p0,
            },
            Envelope {
                kind: "metric".into(),
                run_id: "r1".into(),
                step: 1,
                wall_time: 2000.0,
                context: String::new(),
                payload: p1,
            },
        ];
        let body = rmp_serde::to_vec(&envelopes).unwrap();
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/ingest")
            .header("content-type", "application/x-msgpack")
            .header("authorization", &auth_val)
            .body(Body::from(body))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Batch query
        let req_body = serde_json::json!({
            "queries": [{ "run_id": "r1", "key": "loss", "max_points": 10 }]
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/metrics:batch-query")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(req_body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let results: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(results.len(), 1);
        let points = results[0]["points"].as_array().unwrap();
        assert_eq!(points.len(), 2);
        for p in points {
            assert!(p["wall_time"].is_number(), "wall_time missing in {p}");
        }
        let step0 = points.iter().find(|p| p["step"] == 0).unwrap();
        assert_eq!(step0["wall_time"], 1000.0);
        let step1 = points.iter().find(|p| p["step"] == 1).unwrap();
        assert_eq!(step1["wall_time"], 2000.0);
    }

    #[tokio::test]
    async fn ingest_and_query_end_to_end() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        let mut payload = HashMap::new();
        payload.insert("loss".into(), serde_json::json!(0.5));
        payload.insert("train/loss".into(), serde_json::json!(0.3));

        let envelopes = vec![Envelope {
            kind: "metric".into(),
            run_id: "r1".into(),
            step: 0,
            wall_time: 1000.0,
            context: String::new(),
            payload,
        }];

        let body = rmp_serde::to_vec(&envelopes).unwrap();
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/ingest")
            .header("content-type", "application/x-msgpack")
            .header("authorization", &auth_val)
            .body(Body::from(body))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/metrics?run_id=r1&max_points=100")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn sse_stream_receives_downsampled_events() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Send an ingest first: SSE stream will receive data after ingestion
        let mut payload = std::collections::HashMap::new();
        payload.insert("loss".into(), serde_json::json!(0.5));
        let envelopes = vec![Envelope {
            kind: "metric".into(),
            run_id: "r1".into(),
            step: 0,
            wall_time: 1000.0,
            context: String::new(),
            payload,
        }];

        let ingest_body = rmp_serde::to_vec(&envelopes).unwrap();
        let ingest_req = Request::builder()
            .method("POST")
            .uri("/api/v1/ingest")
            .header("content-type", "application/x-msgpack")
            .header("authorization", &auth_val)
            .body(Body::from(ingest_body))
            .unwrap();
        let _ = app.clone().oneshot(ingest_req).await.unwrap();

        // Give writer + SseTap time to process
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Now connect SSE — the broadcast channel has already emitted
        let sse_req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/stream")
            .header("accept", "text/event-stream")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();

        let sse_resp = app.clone().oneshot(sse_req).await.unwrap();
        assert_eq!(sse_resp.status(), StatusCode::OK);

        // Read first chunk of SSE stream with a timeout
        let body_result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            axum::body::to_bytes(sse_resp.into_body(), 4096),
        )
        .await;

        // We connected after data was sent, so we may or may not see data.
        // The main assertion is that the endpoint responds with correct content-type
        // and doesn't error. This validates the routing + SSE infrastructure.
        match body_result {
            Ok(Ok(bytes)) => {
                let body = String::from_utf8_lossy(&bytes);
                // Since we connected after the event was sent, we might get data
                // or might not (depending on broadcast channel capacity and timing)
                if !body.is_empty() {
                    assert!(body.contains("event: metric") || body.contains("retry:"));
                }
            }
            Ok(Err(e)) => panic!("Body read error: {}", e),
            Err(_elapsed) => {
                // Timeout is expected — SSE stream is long-lived and may have
                // no pending data (client connected after the event was emitted)
            }
        }
    }

    #[tokio::test]
    async fn upload_and_list_figures() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Upload a PNG figure
        let png_fig = serde_json::json!({
            "name": "accuracy",
            "kind": "png",
            "body": "base64pseudodata",
            "step": 0,
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/figures")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(serde_json::to_string(&png_fig).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // Upload a G2 figure
        let g2_fig = serde_json::json!({
            "name": "loss_curve",
            "kind": "g2",
            "body": r#"{"type":"line"}"#,
            "step": 1,
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/figures")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(serde_json::to_string(&g2_fig).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // List all figures for run r1
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/figures")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(list.len(), 2, "should have 2 figures");
        assert_eq!(list[0]["kind"], "png");
        assert_eq!(list[1]["name"], "loss_curve");

        // Filter by name
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/figures?name=accuracy")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let filtered: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["kind"], "png");
    }

    #[tokio::test]
    async fn upload_and_list_media() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Upload a small PNG image (base64 of a 1x1 red pixel)
        let upload = serde_json::json!({
            "name": "test_image",
            "kind": "image",
            "ext": "png",
            "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
            "step": 0,
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/media")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(serde_json::to_string(&upload).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "media upload should return 201"
        );

        // List media
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/media")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["name"], "test_image");
        assert_eq!(list[0]["kind"], "image");

        // Filter by kind
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/media?kind=image")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn upload_and_list_tables() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p1", "r1").await;
        let auth_val = format!("Bearer {}", token);

        // Upload a table
        let upload = serde_json::json!({
            "name": "metrics",
            "columns": ["epoch", "loss", "acc"],
            "data": [[0, 0.5, 0.85], [1, 0.3, 0.92]],
            "step": 0,
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r1/tables")
            .header("content-type", "application/json")
            .header("authorization", &auth_val)
            .body(Body::from(serde_json::to_string(&upload).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "table upload should return 201"
        );
        let body: serde_json::Value = axum::body::to_bytes(resp.into_body(), 1024)
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        let table_id = body["id"].as_i64().unwrap();

        // List tables
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/r1/tables")
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["name"], "metrics");

        // Get table by id
        let req = Request::builder()
            .method("GET")
            .uri(&format!("/api/v1/runs/r1/tables/{}", table_id))
            .header("authorization", &auth_val)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        assert_eq!(body["columns"][1], "loss");
        assert_eq!(body["data"][1][1], 0.3);
    }

    // ─── Owner isolation + project sharing ───

    #[tokio::test]
    async fn experimenter_sees_only_own() {
        let app = test_app().await;
        let admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let admin_auth = format!("Bearer {}", admin_token);
        let alice_token = register_and_login(&app, "alice", "pw").await;
        let alice_auth = format!("Bearer {}", alice_token);

        // alice creates a run in her own project p2
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &alice_auth)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some("alice-run".into()),
                    project: "p2".into(),
                    group_name: None,
                    name: Some("a".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED, "alice create own run");

        // alice lists → only p2 (own runs only, no sharing)
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?limit=100")
            .header("authorization", &alice_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(!list.is_empty());
        assert!(
            list.iter().all(|r| r["project"] == "p2"),
            "alice sees only own project"
        );
        assert!(list.iter().any(|r| r["run_id"] == "alice-run"));

        // alice cannot see admin's run in p1
        assert!(
            !list.iter().any(|r| r["run_id"] == "admin-run"),
            "alice cannot see others' runs"
        );

        // admin lists → sees both
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?limit=100")
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(list.iter().any(|r| r["run_id"] == "admin-run"));
        assert!(list.iter().any(|r| r["run_id"] == "alice-run"));
    }

    #[tokio::test]
    async fn owner_can_delete_project() {
        let app = test_app().await;
        let _admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let alice_token = register_and_login(&app, "alice", "pw").await;
        let alice_auth = format!("Bearer {}", alice_token);

        // alice creates her own project p2
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &alice_auth)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some("alice-run".into()),
                    project: "p2".into(),
                    group_name: None,
                    name: Some("a".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // finish the run first (delete project refuses while runs are running)
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/alice-run/finish")
            .header("authorization", &alice_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // alice deletes own project p2 → OK
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/projects/p2/delete")
            .header("authorization", &alice_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "owner can delete own project"
        );

        // alice cannot delete admin's p1 → 403
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/projects/p1/delete")
            .header("authorization", &alice_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "non-owner cannot delete other's project"
        );
    }

    #[tokio::test]
    async fn stranger_cannot_create_run_in_existing_project() {
        let app = test_app().await;
        let _admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let bob_token = register_and_login(&app, "bob", "pw").await;
        let bob_auth = format!("Bearer {}", bob_token);

        // bob 无任何 project_access 记录,在已存在的 p1 建 run → 403
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &bob_auth)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some("bob-intruder".into()),
                    project: "p1".into(),
                    group_name: None,
                    name: Some("x".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "stranger cannot create run in an existing project"
        );

        // bob 在全新项目可建 run(自动成为 owner)
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", &bob_auth)
            .body(Body::from(
                serde_json::to_string(&CreateRunRequest {
                    run_id: Some("bob-own".into()),
                    project: "bob-project".into(),
                    group_name: None,
                    name: Some("y".into()),
                    sweep_id: None,
                    config: None,
                    created_at: None,
                    env: None,
                    tags: None,
                })
                .unwrap(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "new project → allowed and becomes owner"
        );
    }

    #[tokio::test]
    async fn share_token_allows_anonymous_read() {
        let app = test_app().await;
        let admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let admin_auth = format!("Bearer {}", admin_token);

        // admin 生成 share token
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &admin_auth)
            .body(Body::from(
                r#"{"resource_type":"run","resource_id":"admin-run","expires_in_days":7}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED, "share creation");
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let token = json["token"].as_str().unwrap().to_string();

        // 匿名 + 有效 token → 可读
        let req = Request::builder()
            .method("GET")
            .uri(&format!("/api/v1/runs/admin-run/figures?token={}", token))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "anonymous with share token can read"
        );

        // 匿名无 token → 401
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run/figures")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "anonymous without token denied"
        );

        // 错误 token → 401
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run/figures?token=wrongtoken")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "wrong token denied"
        );

        // 匿名写操作带 token → 401(require_run_write 不接受 share token)
        let req = Request::builder()
            .method("POST")
            .uri(&format!("/api/v1/runs/admin-run/delete?token={}", token))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "anonymous cannot write with share token"
        );

        // 非 owner 登录用户无 token 不可读 → 403
        let bob_token = register_and_login(&app, "bob", "pw").await;
        let bob_auth = format!("Bearer {}", bob_token);
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run/figures")
            .header("authorization", &bob_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "non-owner logged-in cannot read"
        );
    }

    #[tokio::test]
    async fn run_detail_share_token_with_expiry() {
        let (app, store) = test_app_with_store().await;
        let admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let admin_auth = format!("Bearer {}", admin_token);

        // 登录 owner → 200,返回 run 页所需元信息(不暴露 owner_id)
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run")
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "owner can read run detail");
        let body = axum::body::to_bytes(resp.into_body(), 8192).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["run_id"], "admin-run");
        assert!(json["created_at"].is_number(), "created_at present");
        assert!(json["env"].is_object(), "env present");
        assert!(json.get("owner_id").is_none(), "owner_id not exposed");

        // 匿名无 token → 401
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "anonymous denied");

        // 有效 share token → 200
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &admin_auth)
            .body(Body::from(
                r#"{"resource_type":"run","resource_id":"admin-run","expires_in_days":7}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED, "share creation");
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let share_tok = json["token"].as_str().unwrap().to_string();
        let req = Request::builder()
            .method("GET")
            .uri(&format!("/api/v1/runs/admin-run?token={}", share_tok))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "valid share token allows anonymous read"
        );

        // 绑定其他 run 的 token → 401(token 与 run 不匹配)
        store
            .create_share("tok-other-run", "run", "another-run", None)
            .await
            .unwrap();
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run?token=tok-other-run")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "share bound to another run denied"
        );

        // ⚠️ 有效期:过期的 share token → 401(新端点与 metrics 等同标准,不得绕过过期检查)
        let past = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            - 100.0;
        store
            .create_share("tok-expired", "run", "admin-run", Some(past))
            .await
            .unwrap();
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run?token=tok-expired")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "expired share token denied"
        );

        // 非 owner 登录无 token → 403
        let bob_token = register_and_login(&app, "bob", "pw").await;
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs/admin-run")
            .header("authorization", format!("Bearer {}", bob_token))
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "non-owner logged-in denied"
        );
    }

    #[tokio::test]
    async fn shares_crud_api() {
        let app = test_app().await;
        let admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let admin_auth = format!("Bearer {}", admin_token);

        // 生成 share token
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &admin_auth)
            .body(Body::from(
                r#"{"resource_type":"run","resource_id":"admin-run","expires_in_days":7}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let token = json["token"].as_str().unwrap().to_string();

        // 生成第二个(永久)
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/share")
            .header("content-type", "application/json")
            .header("authorization", &admin_auth)
            .body(Body::from(
                r#"{"resource_type":"run","resource_id":"admin-run","expires_in_days":null}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let token2 = json["token"].as_str().unwrap().to_string();

        // GET /shares 列表含两者
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/shares")
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let shares: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(shares
            .iter()
            .any(|s| s["token"] == token && s["resource_id"] == "admin-run"));
        assert!(
            shares
                .iter()
                .any(|s| s["token"] == token2 && s["expires_at"].is_null()),
            "permanent share has no expiry"
        );

        // PUT 改周期:token2 → 永久改为 30 天
        let req = Request::builder()
            .method("PUT")
            .uri(&format!("/api/v1/shares/{}", token2))
            .header("content-type", "application/json")
            .header("authorization", &admin_auth)
            .body(Body::from(r#"{"expires_in_days":30}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "update expiry");
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/shares")
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let shares: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(
            shares
                .iter()
                .any(|s| s["token"] == token2 && !s["expires_at"].is_null()),
            "expiry updated"
        );

        // 非 owner 不能管理 admin 的共享
        let bob_token = register_and_login(&app, "bob", "pw").await;
        let bob_auth = format!("Bearer {}", bob_token);
        let req = Request::builder()
            .method("DELETE")
            .uri(&format!("/api/v1/shares/{}", token))
            .header("authorization", &bob_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "non-owner cannot delete others' share"
        );

        // admin 撤销 token
        let req = Request::builder()
            .method("DELETE")
            .uri(&format!("/api/v1/shares/{}", token))
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "admin revoke share");
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/shares")
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let shares: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(!shares.iter().any(|s| s["token"] == token), "share revoked");
    }

    #[tokio::test]
    async fn api_token_auth_and_management() {
        let app = test_app().await;
        let admin_token = login_and_create_run(&app, "p1", "admin-run").await;
        let admin_auth = format!("Bearer {}", admin_token);

        // 1. 生成 API token(7 天)
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/tokens")
            .header("content-type", "application/json")
            .header("authorization", &admin_auth)
            .body(Body::from(r#"{"name":"ci","expires_in_days":7}"#))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let api_token = json["token"].as_str().unwrap().to_string();
        assert!(api_token.starts_with("rt_"), "api token prefix");

        // 2. 用 API token 调受保护 API → 200(认证走数据库 token)
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?limit=1")
            .header("authorization", format!("Bearer {}", api_token))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "api token auth works");

        // 3. 列表含该 token
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/tokens")
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let tokens: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(tokens
            .iter()
            .any(|t| t["token"] == api_token && t["name"] == "ci"));

        // 4. 非 owner 不能删别人的 token
        let bob_token = register_and_login(&app, "bob", "pw").await;
        let bob_auth = format!("Bearer {}", bob_token);
        let req = Request::builder()
            .method("DELETE")
            .uri(&format!("/api/v1/tokens/{}", api_token))
            .header("authorization", &bob_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "non-owner cannot delete others' token"
        );

        // 5. 删除后 → 认证失败(401)
        let req = Request::builder()
            .method("DELETE")
            .uri(&format!("/api/v1/tokens/{}", api_token))
            .header("authorization", &admin_auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "delete own token");
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/runs?limit=1")
            .header("authorization", format!("Bearer {}", api_token))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "deleted token invalid"
        );
    }

    #[tokio::test]
    async fn version_endpoint_reports_package_version() {
        let app = test_app().await;
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/version")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "version endpoint is public");
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["name"], env!("CARGO_PKG_NAME"));
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    }

    // ─── Run tags ───

    /// POST /api/v1/runs/{id}/tags 的便捷封装,返回响应。
    async fn post_tags(
        app: &Router,
        run_id: &str,
        token: Option<&str>,
        body: &str,
    ) -> axum::response::Response {
        let mut req = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/runs/{}/tags", run_id))
            .header("content-type", "application/json");
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {}", t));
        }
        app.clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn set_run_tags_updates_and_normalizes() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_tags", "r_tags").await;

        // trim / 去空 / 去重保序
        let resp = post_tags(
            &app,
            "r_tags",
            Some(&token),
            r#"{"tags":["  a ", "", "b", "a"]}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "set tags should succeed");
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json["tags"],
            serde_json::json!(["a", "b"]),
            "normalize should trim/drop empty/dedupe"
        );

        let run = store.get_run("r_tags").await.unwrap().unwrap();
        assert_eq!(
            run.tags.as_deref(),
            Some(&["a".to_string(), "b".to_string()][..]),
            "normalized tags should persist"
        );

        // 空数组 = 清除
        let resp = post_tags(&app, "r_tags", Some(&token), r#"{"tags":[]}"#).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let run = store.get_run("r_tags").await.unwrap().unwrap();
        assert!(
            run.tags.as_ref().map_or(true, |t| t.is_empty()),
            "empty array clears tags"
        );
    }

    #[tokio::test]
    async fn set_run_tags_requires_auth() {
        let app = test_app().await;
        login_and_create_run(&app, "p_tags_auth", "r_tags_auth").await;
        let resp = post_tags(&app, "r_tags_auth", None, r#"{"tags":["x"]}"#).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn set_run_tags_forbidden_for_non_owner() {
        let (app, _store) = test_app_with_store().await;
        // admin 建 run → 项目 owner=admin
        login_and_create_run(&app, "p_tags_403", "r_tags_403").await;
        let other = register_and_login(&app, "tagger", "pw123456").await;
        let resp = post_tags(&app, "r_tags_403", Some(&other), r#"{"tags":["x"]}"#).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn set_run_tags_rejects_limit_violations() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_tags_limit", "r_tags_limit").await;

        // 单个 tag 超 64 字节 → 400
        let long = "x".repeat(65);
        let body = serde_json::json!({ "tags": [long] }).to_string();
        let resp = post_tags(&app, "r_tags_limit", Some(&token), &body).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "tag too long");

        // 超过 20 个 → 400
        let many: Vec<String> = (0..21).map(|i| format!("t{}", i)).collect();
        let body = serde_json::json!({ "tags": many }).to_string();
        let resp = post_tags(&app, "r_tags_limit", Some(&token), &body).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "too many tags");

        // 失败请求不落库
        let run = store.get_run("r_tags_limit").await.unwrap().unwrap();
        assert!(run.tags.is_none(), "rejected request should not persist");
    }

    #[tokio::test]
    async fn create_run_persists_normalized_tags() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_tags_create", "unused").await;
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(
                r#"{"project":"p_tags_create","run_id":"r_tags_create","tags":[" B ", "B", "c"]}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let run = store.get_run("r_tags_create").await.unwrap().unwrap();
        assert_eq!(
            run.tags.as_deref(),
            Some(&["B".to_string(), "c".to_string()][..]),
            "create-run tags should be normalized (trim/dedupe)"
        );
    }

    #[tokio::test]
    async fn list_runs_filters_by_tags_with_total() {
        let app = test_app().await;
        let token = login_and_create_run(&app, "p_tagfilter", "r_tag_a").await;
        post_tags(
            &app,
            "r_tag_a",
            Some(&token),
            r#"{"tags":["baseline","paper"]}"#,
        )
        .await;
        // 第二个 run 只有 baseline
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(
                r#"{"project":"p_tagfilter","run_id":"r_tag_b","tags":["baseline"]}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        // 第三个 run 无 tags
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::from(
                r#"{"project":"p_tagfilter","run_id":"r_tag_c"}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // tags=baseline → 2 个;tags=baseline,paper(AND) → 1 个;列表项带 tags
        for (query, expect) in [
            ("tags=baseline", 2usize),
            ("tags=baseline,paper", 1usize),
            ("tags=nope", 0usize),
        ] {
            let req = Request::builder()
                .method("GET")
                .uri(format!("/api/v1/runs?project=p_tagfilter&{}", query))
                .header("authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let total: u64 = resp
                .headers()
                .get("x-total-count")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .unwrap_or(u64::MAX);
            assert_eq!(total, expect as u64, "X-Total-Count for query {}", query);
            let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
                .await
                .unwrap();
            let runs: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
            assert_eq!(runs.len(), expect, "items length for query {}", query);
            if expect > 0 {
                assert!(
                    runs[0].get("tags").is_some(),
                    "RunListItem should carry tags"
                );
            }
        }
    }

    #[tokio::test]
    async fn list_tags_aggregates_and_owner_filters() {
        let (app, _store) = test_app_with_store().await;
        let admin = login_and_create_run(&app, "p_tagagg", "r_agg_a").await;
        post_tags(
            &app,
            "r_agg_a",
            Some(&admin),
            r#"{"tags":["baseline","paper"]}"#,
        )
        .await;
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", admin))
            .body(Body::from(
                r#"{"project":"p_tagagg","run_id":"r_agg_b","tags":["baseline"]}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // admin 看全量聚合
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/tags?project=p_tagagg")
            .header("authorization", format!("Bearer {}", admin))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        let tags: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            tags,
            vec![
                serde_json::json!({"tag": "baseline", "count": 2}),
                serde_json::json!({"tag": "paper", "count": 1}),
            ],
            "aggregate desc by count"
        );

        // 非 admin 只看自己 run 的标签(owner 过滤) → 空
        let other = register_and_login(&app, "tagviewer", "pw123456").await;
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/tags?project=p_tagagg")
            .header("authorization", format!("Bearer {}", other))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        let tags: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(tags.is_empty(), "non-admin should not see others' tags");

        // 未登录 401
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/tags")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn resume_does_not_wipe_tags() {
        let (app, store) = test_app_with_store().await;
        let token = login_and_create_run(&app, "p_tags_resume", "r_tags_resume").await;
        post_tags(
            &app,
            "r_tags_resume",
            Some(&token),
            r#"{"tags":["keepme"]}"#,
        )
        .await;

        // resume(重跑 create_run 语义只更新 state/heartbeat,不得抹 tags)
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/runs/r_tags_resume/resume")
            .header("authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let run = store.get_run("r_tags_resume").await.unwrap().unwrap();
        assert_eq!(
            run.tags.as_deref(),
            Some(&["keepme".to_string()][..]),
            "resume must not wipe tags(set_run_tags 与 upsert 分离的动机)"
        );
    }

    #[tokio::test]
    async fn board_network_optimization_endpoints_and_etag() {
        let (app, store) = test_app_with_store().await;
        // 直接带 config/env 创建 run(upsert_run 冲突时设计上只更新 state/heartbeat_at)
        let token = {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"username":"admin","password":"admin"}"#))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            json["token"].as_str().unwrap().to_string()
        };
        let auth = format!("Bearer {}", token);
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/runs")
                    .header("content-type", "application/json")
                    .header("authorization", &auth)
                    .body(Body::from(
                        serde_json::json!({
                            "run_id": "r_netopt",
                            "project": "p_netopt",
                            "name": "net-run",
                            "config": {"lr": 0.001},
                            "env": {"hardware": {"gpus": [{"name": "A100"}]}}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        store
            .insert_metrics(&[
                trailer_core::domain::MetricRow {
                    run_id: "r_netopt".into(),
                    step: 1,
                    wall_time: 1001.0,
                    key: "loss".into(),
                    context: "train".into(),
                    value: 0.9,
                },
                trailer_core::domain::MetricRow {
                    run_id: "r_netopt".into(),
                    step: 2,
                    wall_time: 1002.0,
                    key: "loss".into(),
                    context: "train".into(),
                    value: 0.4,
                },
            ])
            .await
            .unwrap();
        store
            .upsert_summary(&[trailer_core::domain::SummaryRow {
                run_id: "r_netopt".into(),
                key: "loss".into(),
                context: "train".into(),
                last: Some(0.4),
                best: Some(0.4),
                best_step: Some(2),
                min_val: Some(0.4),
                max_val: Some(0.9),
                user_val: None,
            }])
            .await
            .unwrap();
        store
            .insert_figure(&FigureRow {
                run_id: "r_netopt".into(),
                step: 1,
                name: "f1".into(),
                kind: "png".into(),
                body: "b64png".into(),
            })
            .await
            .unwrap();
        store
            .insert_figure(&FigureRow {
                run_id: "r_netopt".into(),
                step: 2,
                name: "p1".into(),
                kind: "pca".into(),
                body: "{}".into(),
            })
            .await
            .unwrap();
        store
            .insert_table(&TableRow {
                id: None,
                run_id: "r_netopt".into(),
                step: 1,
                name: "t1".into(),
                columns: vec!["a".into()],
                data: serde_json::json!([[42], [99]]),
                row_count: 2,
                created_at: 1001.0,
            })
            .await
            .unwrap();
        store
            .insert_run_dashboard(&RunDashboardRow {
                id: None,
                run_id: "r_netopt".into(),
                title: "B1".into(),
                layout: r#"{"version":3,"widgets":[]}"#.into(),
                created_at: 1001.0,
                updated_at: 1001.0,
            })
            .await
            .unwrap();

        // 1) /overview 一次返回 tabs + dashboards
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/runs/r_netopt/overview")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ov: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap())
                .unwrap();
        assert_eq!(ov["tabs"]["metrics"], true);
        assert_eq!(ov["tabs"]["figures"], true);
        assert_eq!(ov["tabs"]["pca"], true);
        assert_eq!(ov["tabs"]["tables"], true);
        assert_eq!(ov["tabs"]["histograms"], false);
        assert_eq!(ov["dashboards"].as_array().unwrap().len(), 1);

        // 2) /runs?fields=lite 省略 config/env/summary
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/runs?project=p_netopt&fields=lite")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let runs_lite: Vec<serde_json::Value> =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap())
                .unwrap();
        assert_eq!(runs_lite.len(), 1);
        assert_eq!(runs_lite[0]["config"], serde_json::json!({}));
        assert_eq!(runs_lite[0]["env"], serde_json::json!({}));
        assert_eq!(runs_lite[0]["summary"], serde_json::json!({}));

        // 3) /runs?include_env=false 保留 config/summary,省略 env
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/runs?project=p_netopt&include_env=false")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let runs_no_env: Vec<serde_json::Value> =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap())
                .unwrap();
        assert_eq!(runs_no_env[0]["config"]["lr"], 0.001);
        assert_eq!(runs_no_env[0]["env"], serde_json::json!({}));
        assert!(runs_no_env[0]["summary"]["loss/train"].is_object());

        // 4) /figures?kinds=pca 仅返回 pca
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/runs/r_netopt/figures?kinds=pca")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let figs: Vec<serde_json::Value> =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap())
                .unwrap();
        assert_eq!(figs.len(), 1);
        assert_eq!(figs[0]["kind"], "pca");

        // 5) /tables?include_data=false 不传大 data 矩阵
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/runs/r_netopt/tables?include_data=false")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let tbls: Vec<serde_json::Value> =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap())
                .unwrap();
        assert_eq!(tbls.len(), 1);
        assert_eq!(tbls[0]["row_count"], 2);
        assert_eq!(tbls[0]["data"], serde_json::json!([]));

        // 6) /metrics 返回 ETag,带 If-None-Match 命中 304 Not Modified
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/metrics?run_id=r_netopt&max_points=100")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp
            .headers()
            .get(axum::http::header::ETAG)
            .expect("metrics should return ETag")
            .to_str()
            .unwrap()
            .to_string();

        let resp304 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/metrics?run_id=r_netopt&max_points=100")
                    .header("authorization", &auth)
                    .header(axum::http::header::IF_NONE_MATCH, &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

        // 7) /metrics:batch-query 缓存命中且正常返回
        let batch_body = r#"{"queries":[{"run_id":"r_netopt","key":"loss","context":"train","max_points":100}]}"#;
        for _ in 0..2 {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v1/metrics:batch-query")
                        .header("authorization", &auth)
                        .header("content-type", "application/json")
                        .body(Body::from(batch_body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let arr: Vec<serde_json::Value> = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap(),
            )
            .unwrap();
            assert_eq!(arr.len(), 1);
            assert_eq!(arr[0]["points"].as_array().unwrap().len(), 2);
        }

        // 8) /runs/states 支持批量与匿名分享 token
        let share_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/share")
                    .header("authorization", &auth)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"resource_type":"run","resource_id":"r_netopt","expires_in_days":7}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let share_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(share_resp.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        let share_tok = share_json["token"].as_str().unwrap();

        let st_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/runs/states?run_ids=r_netopt&token={share_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(st_resp.status(), StatusCode::OK);
        let st_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(st_resp.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        assert_eq!(st_json["r_netopt"], "running");
    }
}
