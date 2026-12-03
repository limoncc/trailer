pub mod file;
pub mod sqlite;

#[cfg(feature = "pg")]
pub mod postgres;

use crate::domain::{
    ApiToken, ArtifactMeta, DanmakuMessage, ExploreRow, FigureRow, HistogramRow, MediaRow,
    MetricQuery, MetricRow, ReportRow, RunDashboardRow, RunFilter, RunMeta, RunTabCounts,
    ShareInfo, SummaryRow, TableRow, TextRow, UserRow,
};
use crate::error::StorageResult;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;

/// Core storage abstraction — one trait, two backends (SQLite, PostgreSQL).
/// Contract tests run against both implementations via the `storage_contract_tests!` macro.
#[async_trait]
pub trait Storage: Send + Sync {
    // ── Metrics ──
    async fn insert_metrics(&self, records: &[MetricRow]) -> StorageResult<()>;
    async fn query_metrics(&self, q: &MetricQuery) -> StorageResult<Vec<MetricRow>>;
    async fn get_max_step(&self, run_id: &str) -> StorageResult<Option<i64>>;
    async fn delete_metrics_for_run(&self, run_id: &str) -> StorageResult<()>;
    /// 截断续训(resume from checkpoint):删除该 run 中 **step > keep_step** 的所有
    /// 时序数据(metrics / histograms / texts / figures / tables / media),
    /// 并重算 run_summary(见 [`summarize_rows_for_run`])。
    /// 保留 `<= keep_step` 的行,与"从 checkpoint(keep_step) 恢复、keep_step+1 起重训"对齐。
    async fn truncate_after_step(&self, run_id: &str, keep_step: i64) -> StorageResult<()>;

    // ── Histograms ──
    async fn insert_histograms(&self, records: &[HistogramRow]) -> StorageResult<()>;
    async fn query_histograms(
        &self,
        run_id: &str,
        key: Option<&str>,
        context: Option<&str>,
    ) -> StorageResult<Vec<HistogramRow>>;
    /// 带增量 step 过滤的直方图查询(after_step = Some(s) 时仅返回 step > s)。
    async fn query_histograms_filtered(
        &self,
        run_id: &str,
        key: Option<&str>,
        context: Option<&str>,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<HistogramRow>>;
    async fn delete_histograms_for_run(&self, run_id: &str) -> StorageResult<()>;

    // ── Runs ──
    async fn upsert_run(&self, run: &RunMeta) -> StorageResult<()>;
    async fn list_runs(&self, filter: &RunFilter) -> StorageResult<Vec<RunMeta>>;
    async fn count_runs(&self, filter: &RunFilter) -> StorageResult<u64>;
    async fn get_run(&self, run_id: &str) -> StorageResult<Option<RunMeta>>;
    /// 批量轻量查多个 run 的 state(不反序列化 config/env)。
    async fn get_runs_states(&self, run_ids: &[String]) -> StorageResult<HashMap<String, String>>;
    /// 轻量探测单个 run 各类数据是否存在及 figures 的去重 kind(不读 body/data/bucket)。
    async fn get_run_tab_counts(&self, run_id: &str) -> StorageResult<RunTabCounts>;
    async fn heartbeat(&self, run_id: &str, ts: f64) -> StorageResult<()>;
    /// 设置 run 的标签(**全量替换**语义,空切片 = 清除)。
    /// 走专用 UPDATE 而非 upsert_run——SQL 后端 upsert 冲突时只更新 state/heartbeat_at,
    /// 且 SDK resume 重跑 create_run 恒传 tags:None,扩展 DO UPDATE 会静默抹掉已设标签。
    /// run 不存在按成功处理(幂等,仿 [`Storage::delete_danmaku`];存在性校验在 API 层)。
    async fn set_run_tags(&self, run_id: &str, tags: &[String]) -> StorageResult<()>;
    /// 标签聚合:(tag, count)。project/owner 可选过滤;count 降序、同名升序。
    async fn list_tags(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
    ) -> StorageResult<Vec<(String, u64)>>;
    async fn delete_run(&self, run_id: &str) -> StorageResult<()>;

    // ── Project Ownership ──
    /// 项目 owner = 该项目下第一个 run 的 owner_id(由 runs 表推导)。
    async fn get_project_owner(&self, project: &str) -> StorageResult<Option<i64>>;

    // ── Summary ──
    async fn upsert_summary(&self, summary: &[SummaryRow]) -> StorageResult<()>;
    async fn get_summary(&self, run_ids: &[String]) -> StorageResult<Vec<SummaryRow>>;

    // ── Texts ──
    async fn insert_texts(&self, texts: &[TextRow]) -> StorageResult<()>;
    async fn query_texts(
        &self,
        run_id: &str,
        name: &str,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<TextRow>>;
    /// 下推 LIMIT 的文本查询(limit = None 表示不截断)。
    async fn query_texts_limited(
        &self,
        run_id: &str,
        name: &str,
        after_step: Option<i64>,
        limit: Option<usize>,
    ) -> StorageResult<Vec<TextRow>>;

    // ── Figures ──
    async fn insert_figure(&self, fig: &FigureRow) -> StorageResult<()>;
    async fn query_figures(
        &self,
        run_id: &str,
        name: Option<&str>,
    ) -> StorageResult<Vec<FigureRow>>;
    /// 支持按 kinds 白名单与 after_step 增量的图查询。
    async fn query_figures_filtered(
        &self,
        run_id: &str,
        name: Option<&str>,
        kinds: Option<&[String]>,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<FigureRow>>;

    // ── Users ──
    async fn insert_user(&self, user: &UserRow) -> StorageResult<i64>;
    async fn get_user_by_username(&self, username: &str) -> StorageResult<Option<UserRow>>;
    async fn get_user_by_id(&self, id: i64) -> StorageResult<Option<UserRow>>;
    async fn list_users(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<UserRow>>;
    async fn count_users(&self) -> StorageResult<u64>;
    async fn update_user_role(&self, id: i64, role: &str) -> StorageResult<()>;
    async fn update_user_password(&self, id: i64, password: &str) -> StorageResult<()>;
    async fn delete_user(&self, id: i64) -> StorageResult<()>;
    /// 用户主题偏好(JSON)
    async fn get_user_theme(&self, user_id: i64) -> StorageResult<String>;
    async fn update_user_theme(&self, user_id: i64, theme_json: &str) -> StorageResult<()>;

    // ── Reports ──
    async fn insert_report(&self, report: &ReportRow) -> StorageResult<String>;
    async fn update_report(&self, id: &str, title: &str, body: &str) -> StorageResult<()>;
    async fn delete_report(&self, id: &str) -> StorageResult<()>;
    async fn list_reports(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ReportRow>>;
    async fn count_reports(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
    ) -> StorageResult<u64>;
    async fn delete_runs_by_project(&self, project: &str) -> StorageResult<usize>;
    async fn get_report(&self, id: &str) -> StorageResult<Option<ReportRow>>;

    // ── Explores (saved analysis workspaces) ──
    async fn insert_explore(&self, explore: &ExploreRow) -> StorageResult<String>;
    async fn update_explore(
        &self,
        id: &str,
        title: &str,
        description: &str,
        run_ids: &str,
        config: &str,
    ) -> StorageResult<()>;
    async fn delete_explore(&self, id: &str) -> StorageResult<()>;
    async fn list_explores(
        &self,
        owner_id: i64,
        project: Option<&str>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ExploreRow>>;
    async fn count_explores(&self, owner_id: i64, project: Option<&str>) -> StorageResult<u64>;
    async fn get_explore(&self, id: &str) -> StorageResult<Option<ExploreRow>>;

    // ── Run dashboards (per-run boards) ──
    async fn insert_run_dashboard(&self, dash: &RunDashboardRow) -> StorageResult<String>;
    async fn update_run_dashboard(&self, id: &str, title: &str, layout: &str) -> StorageResult<()>;
    async fn delete_run_dashboard(&self, id: &str) -> StorageResult<()>;
    async fn list_run_dashboards(&self, run_id: &str) -> StorageResult<Vec<RunDashboardRow>>;
    async fn get_run_dashboard(&self, id: &str) -> StorageResult<Option<RunDashboardRow>>;

    // ── Danmaku(per-run 弹幕,永久保存,无清理) ──
    /// 插入一条弹幕,返回自增 id。
    async fn insert_danmaku(&self, msg: &DanmakuMessage) -> StorageResult<i64>;
    /// 按 id 升序返回:
    /// - `since_id = Some(x)` → id > x 的最新 limit 条(升序,增量拉取)
    /// - 否则 `before_id = Some(x)` → id < x 的较早 limit 条(升序,列表向上翻页)
    /// - 两者皆 None → 该 run 最新 limit 条(升序)
    async fn list_danmaku(
        &self,
        run_id: &str,
        before_id: Option<i64>,
        since_id: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<DanmakuMessage>>;
    /// 该 run 的弹幕总数(列表弹窗头部展示)。
    async fn count_danmaku(&self, run_id: &str) -> StorageResult<u64>;
    /// 删除一条弹幕(run_id 双条件防跨 run 误删);不存在按成功处理(幂等)。
    async fn delete_danmaku(&self, run_id: &str, id: i64) -> StorageResult<()>;

    // ── Tables ──
    async fn insert_table(&self, table: &TableRow) -> StorageResult<i64>;
    async fn query_tables(&self, run_id: &str, name: Option<&str>) -> StorageResult<Vec<TableRow>>;
    /// 支持 include_data=false(仅返回元数据,不读大二维矩阵)与 after_step 增量。
    async fn query_tables_filtered(
        &self,
        run_id: &str,
        name: Option<&str>,
        include_data: bool,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<TableRow>>;
    async fn get_table_by_id(&self, id: i64) -> StorageResult<Option<TableRow>>;

    // ── Media ──
    async fn insert_media(&self, media: &MediaRow) -> StorageResult<i64>;
    async fn query_media(&self, run_id: &str, kind: Option<&str>) -> StorageResult<Vec<MediaRow>>;
    /// 支持按 kind 与 after_step 增量的媒体元数据查询。
    async fn query_media_filtered(
        &self,
        run_id: &str,
        kind: Option<&str>,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<MediaRow>>;
    async fn get_media_by_id(&self, id: i64) -> StorageResult<Option<MediaRow>>;

    // ── Artifacts ──
    async fn insert_artifact(&self, meta: &ArtifactMeta) -> StorageResult<()>;

    // ── Shares ──
    async fn create_share(
        &self,
        token: &str,
        resource_type: &str,
        resource_id: &str,
        expires_at: Option<f64>,
    ) -> StorageResult<()>;
    async fn get_share(&self, token: &str) -> StorageResult<Option<(String, String, Option<f64>)>>;
    async fn list_shares(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ShareInfo>>;
    async fn count_shares(&self) -> StorageResult<u64>;
    async fn delete_share(&self, token: &str) -> StorageResult<()>;
    async fn update_share_expiry(&self, token: &str, expires_at: Option<f64>) -> StorageResult<()>;
    async fn delete_expired_shares(&self) -> StorageResult<usize>;

    // ── API Tokens(持久化认证)──
    async fn create_api_token(
        &self,
        token: &str,
        user_id: i64,
        name: Option<&str>,
        expires_at: Option<f64>,
    ) -> StorageResult<()>;
    async fn list_api_tokens(&self, user_id: i64) -> StorageResult<Vec<ApiToken>>;
    async fn delete_api_token(&self, token: &str) -> StorageResult<()>;
    /// 按名称删除 API token(用于清理历史 login 记录)。
    async fn delete_api_tokens_by_name(&self, name: &str) -> StorageResult<usize>;
    async fn update_api_token_expiry(
        &self,
        token: &str,
        expires_at: Option<f64>,
    ) -> StorageResult<()>;
    /// 按 token 查用户(JOIN users + 过期检查);None = 无效/过期。
    async fn get_user_by_api_token(&self, token: &str) -> StorageResult<Option<UserRow>>;
}

/// Helper to construct storage instances. Allows test code to be backend-agnostic.
pub async fn new_sqlite_storage(path: &str) -> StorageResult<Arc<dyn Storage>> {
    let store = crate::storage::sqlite::SqliteStorage::open(path).await?;
    Ok(Arc::new(store))
}

/// 截断续训后从该 run 的**全量** metrics 行重算 summary 聚合。
/// best 方向与 [`crate::taps::SummaryTap`] 同源:
/// config.metric_directions > 命名约定([`crate::taps::infer_direction`]) > 默认 minimize。
/// 返回 upsert 用的 SummaryRow 列表;user_val 恒为 None → upsert 的 COALESCE 保留手工值。
/// 空输入返回空 Vec(调用方应删除该 run 的 summary 行)。
/// 注意:不可用 `query_metrics` 取行——它带 stride 采样,会丢点导致 best 错算。
pub fn summarize_rows_for_run(
    run_id: &str,
    config: &serde_json::Value,
    rows: &[crate::domain::MetricRow],
) -> Vec<crate::domain::SummaryRow> {
    use crate::domain::SummaryRow;
    use crate::taps::{infer_direction, MetricDirection};
    use std::collections::HashMap;

    // 方向表:config.metric_directions(显式声明 > 命名约定)
    let mut dirs: HashMap<&str, MetricDirection> = HashMap::new();
    if let Some(obj) = config.get("metric_directions").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                let d = if s.eq_ignore_ascii_case("max") || s.eq_ignore_ascii_case("maximize") {
                    MetricDirection::Maximize
                } else {
                    MetricDirection::Minimize
                };
                dirs.insert(k.as_str(), d);
            }
        }
    }

    struct Acc {
        last: f64,
        last_step: i64,
        last_wall: f64,
        min: f64,
        max: f64,
        best: f64,
        best_step: i64,
    }
    let mut map: HashMap<(String, String), Acc> = HashMap::new();
    for r in rows {
        let direction = dirs
            .get(r.key.as_str())
            .copied()
            .unwrap_or_else(|| infer_direction(&r.key));
        let e = map
            .entry((r.key.clone(), r.context.clone()))
            .or_insert(Acc {
                last: r.value,
                last_step: r.step,
                last_wall: r.wall_time,
                min: r.value,
                max: r.value,
                best: r.value,
                best_step: r.step,
            });
        // last = 最大 (step, wall_time) 处的值(同 step 取 wall_time 更新者)
        if r.step > e.last_step || (r.step == e.last_step && r.wall_time >= e.last_wall) {
            e.last = r.value;
            e.last_step = r.step;
            e.last_wall = r.wall_time;
        }
        e.min = e.min.min(r.value);
        e.max = e.max.max(r.value);
        match direction {
            MetricDirection::Minimize => {
                if r.value < e.best {
                    e.best = r.value;
                    e.best_step = r.step;
                }
            }
            MetricDirection::Maximize => {
                if r.value > e.best {
                    e.best = r.value;
                    e.best_step = r.step;
                }
            }
        }
    }

    map.into_iter()
        .map(|((key, context), a)| SummaryRow {
            run_id: run_id.to_string(),
            key,
            context,
            last: Some(a.last),
            best: Some(a.best),
            best_step: Some(a.best_step),
            min_val: Some(a.min),
            max_val: Some(a.max),
            user_val: None,
        })
        .collect()
}

/// 文件模式存储(本地目录,TensorBoard 风格)。
pub async fn new_file_storage(root: &str) -> StorageResult<Arc<dyn Storage>> {
    let store = crate::storage::file::FileStorage::open(root).await?;
    Ok(Arc::new(store))
}

#[cfg(feature = "pg")]
pub async fn new_pg_storage(url: &str) -> StorageResult<Arc<dyn Storage>> {
    use crate::storage::postgres::PgStorage;
    let store = PgStorage::open(url).await?;
    Ok(Arc::new(store))
}

/// 检测 PG "database does not exist" 错误(3D000),返回错误消息。
pub fn is_database_missing_error(err: &crate::error::StorageError) -> Option<String> {
    if let crate::error::StorageError::Database(sqlx::Error::Database(db_err)) = err {
        if db_err.code().as_deref() == Some("3D000") {
            return Some(db_err.message().to_string());
        }
    }
    None
}
