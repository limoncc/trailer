//! File-based storage — TensorBoard-style directory layout.
//!
//! ```text
//! data/
//!   _users.json / _api_tokens.json / _shares.json / _reports.json
//!   [project]/
//!     .meta.json            ← {owner_id}
//!     [run_id]/
//!       run.json            ← RunMeta
//!       metrics/<key>@<ctx>.json
//!       histograms/<key>@<ctx>.json
//!       texts/<name>.json
//!       figures/<name>@<step>.json
//!       tables/<name>.json
//!       media/<name>@<step>.json
//! ```

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::domain::{
    ApiToken, ArtifactMeta, DanmakuMessage, ExploreRow, FigureRow, HistogramRow, MediaRow,
    MetricQuery, MetricRow, ReportRow, RunDashboardRow, RunFilter, RunMeta, RunTabCounts,
    ShareInfo, SummaryRow, TableRow, TextRow, UserRow,
};
use crate::error::{StorageError, StorageResult};
use crate::storage::Storage;

pub struct FileStorage {
    root: PathBuf,
}

impl FileStorage {
    pub async fn open(root: &str) -> StorageResult<Self> {
        let root = PathBuf::from(root);
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    // ── Path helpers ──

    fn run_dir(&self, project: &str, run_id: &str) -> PathBuf {
        self.root.join(project).join(run_id)
    }

    fn run_file(&self, project: &str, run_id: &str) -> PathBuf {
        self.run_dir(project, run_id).join("run.json")
    }

    fn metrics_file(&self, run_id: &str, project: &str, key: &str, context: &str) -> PathBuf {
        let name = format!("{}@{}.json", sanitize(key), sanitize(context));
        self.run_dir(project, run_id).join("metrics").join(name)
    }

    fn histograms_file(&self, run_id: &str, project: &str, key: &str, context: &str) -> PathBuf {
        let name = format!("{}@{}.json", sanitize(key), sanitize(context));
        self.run_dir(project, run_id).join("histograms").join(name)
    }

    fn texts_file(&self, run_id: &str, project: &str, name: &str) -> PathBuf {
        self.run_dir(project, run_id)
            .join("texts")
            .join(format!("{}.json", sanitize(name)))
    }

    fn figures_dir(&self, run_id: &str, project: &str) -> PathBuf {
        self.run_dir(project, run_id).join("figures")
    }

    fn tables_dir(&self, run_id: &str, project: &str) -> PathBuf {
        self.run_dir(project, run_id).join("tables")
    }

    fn media_dir(&self, run_id: &str, project: &str) -> PathBuf {
        self.run_dir(project, run_id).join("media")
    }

    /// 每 run 一个弹幕文件:delete_run 走 remove_dir_all 自然级联。
    fn danmaku_file(&self, run_id: &str, project: &str) -> PathBuf {
        self.run_dir(project, run_id).join("danmaku.json")
    }

    /// 全局自增 id(_seq.json),用于 tables/media/reports/users。
    async fn next_id(&self) -> StorageResult<i64> {
        let seq_path = self.root.join("_seq.json");
        let n = self.read_json::<i64>(&seq_path).await?.unwrap_or(0) + 1;
        self.write_json(&seq_path, &n).await?;
        Ok(n)
    }

    /// 读全局 JSON 数组文件(不存在返回空)。
    async fn load_json<T: DeserializeOwned>(&self, name: &str) -> StorageResult<Vec<T>> {
        let path = self.root.join(name);
        Ok(self.read_json::<Vec<T>>(&path).await?.unwrap_or_default())
    }

    async fn save_json<T: Serialize>(&self, name: &str, value: &T) -> StorageResult<()> {
        self.write_json(&self.root.join(name), value).await
    }

    // ── Atomic JSON IO ──

    /// 原子写 JSON:临时文件 + rename,避免并发读到半写。
    async fn write_json<T: Serialize>(&self, path: &Path, value: &T) -> StorageResult<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(value)?;
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    async fn read_json<T: DeserializeOwned>(&self, path: &Path) -> StorageResult<Option<T>> {
        if !path.exists() {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        Ok(Some(serde_json::from_slice(&data)?))
    }

    /// 扫描所有 run 目录(project/run_id/run.json)。
    async fn scan_runs(&self) -> StorageResult<Vec<RunMeta>> {
        let mut runs = Vec::new();
        let root = self.root.clone();
        let entries = std::fs::read_dir(&root)?;
        for proj in entries.flatten() {
            if !proj.path().is_dir() || is_global(&proj.file_name()) {
                continue;
            }
            let runs_dir = proj.path();
            for run in std::fs::read_dir(&runs_dir)? {
                let run = run?;
                if !run.path().is_dir() {
                    continue;
                }
                let run_file = run.path().join("run.json");
                if run_file.exists() {
                    if let Some(meta) = self.read_json::<RunMeta>(&run_file).await? {
                        runs.push(meta);
                    }
                }
            }
        }
        Ok(runs)
    }
}

fn sanitize(s: &str) -> String {
    s.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_")
}

/// 解析 "key@context.json" → (key, context);无 @ 时 context=""
fn parse_key_context(fname: &str) -> (String, String) {
    let stem = fname.strip_suffix(".json").unwrap_or(fname);
    if let Some(idx) = stem.rfind('@') {
        (stem[..idx].to_string(), stem[idx + 1..].to_string())
    } else {
        (stem.to_string(), String::new())
    }
}

fn is_global(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('_')
}

/// 目录中是否存在非 `.tmp` 的 `.json` 文件(若 `non_empty_array` 为 true,额外要求文件长度 > 2 字节以跳过截断残留的 `[]`)。
fn dir_has_json(dir: &Path, non_empty_array: bool) -> bool {
    if !dir.exists() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if !fname.ends_with(".json") || fname.ends_with(".tmp") {
            continue;
        }
        if non_empty_array {
            if entry.metadata().map(|m| m.len() > 2).unwrap_or(false) {
                return true;
            }
        } else {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
struct FigureKindOnly {
    kind: String,
}

#[async_trait]
impl Storage for FileStorage {
    // ── Runs ──

    async fn upsert_run(&self, run: &RunMeta) -> StorageResult<()> {
        self.write_json(&self.run_file(&run.project, &run.run_id), run)
            .await
    }

    async fn list_runs(&self, filter: &RunFilter) -> StorageResult<Vec<RunMeta>> {
        let mut runs = self.scan_runs().await?;
        if let Some(ref project) = filter.project {
            runs.retain(|r| &r.project == project);
        }
        if let Some(ref state) = filter.state {
            runs.retain(|r| &r.state == state);
        }
        if let Some(owner) = filter.owner_id {
            runs.retain(|r| r.owner_id == Some(owner));
        }
        if let Some(ref sweep_id) = filter.sweep_id {
            runs.retain(|r| r.sweep_id.as_deref() == Some(sweep_id));
        }
        // tags 过滤:AND 语义(run 须包含全部列出标签)
        if let Some(ref tags) = filter.tags {
            runs.retain(|r| {
                tags.iter()
                    .all(|t| r.tags.as_ref().is_some_and(|ts| ts.contains(t)))
            });
        }
        runs.sort_by(|a, b| {
            b.created_at
                .partial_cmp(&a.created_at)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if let Some(offset) = filter.offset {
            let offset = offset as usize;
            if offset >= runs.len() {
                runs.clear();
            } else {
                runs.drain(..offset);
            }
        }
        if let Some(limit) = filter.limit {
            runs.truncate(limit as usize);
        }
        Ok(runs)
    }

    async fn count_runs(&self, filter: &RunFilter) -> StorageResult<u64> {
        let mut runs = self.scan_runs().await?;
        if let Some(ref project) = filter.project {
            runs.retain(|r| &r.project == project);
        }
        if let Some(ref state) = filter.state {
            runs.retain(|r| &r.state == state);
        }
        if let Some(owner) = filter.owner_id {
            runs.retain(|r| r.owner_id == Some(owner));
        }
        if let Some(ref sweep_id) = filter.sweep_id {
            runs.retain(|r| r.sweep_id.as_deref() == Some(sweep_id));
        }
        // tags 过滤:AND 语义(与 list_runs 一致)
        if let Some(ref tags) = filter.tags {
            runs.retain(|r| {
                tags.iter()
                    .all(|t| r.tags.as_ref().is_some_and(|ts| ts.contains(t)))
            });
        }
        Ok(runs.len() as u64)
    }

    async fn get_run(&self, run_id: &str) -> StorageResult<Option<RunMeta>> {
        // 需扫描找到 project(project 是目录)
        for meta in self.scan_runs().await? {
            if meta.run_id == run_id {
                return Ok(Some(meta));
            }
        }
        Ok(None)
    }

    async fn get_runs_states(&self, run_ids: &[String]) -> StorageResult<HashMap<String, String>> {
        if run_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let wanted: HashSet<&str> = run_ids.iter().map(|s| s.as_str()).collect();
        let mut out = HashMap::with_capacity(wanted.len());
        for meta in self.scan_runs().await? {
            if wanted.contains(meta.run_id.as_str()) {
                out.insert(meta.run_id, meta.state);
            }
        }
        Ok(out)
    }

    async fn get_run_tab_counts(&self, run_id: &str) -> StorageResult<RunTabCounts> {
        let dashboards = self
            .load_json::<RunDashboardRow>("_run_dashboards.json")
            .await?
            .into_iter()
            .filter(|d| d.run_id == run_id)
            .count() as u64;

        let Some(run) = self.get_run(run_id).await? else {
            return Ok(RunTabCounts {
                dashboards,
                ..Default::default()
            });
        };
        let base = self.run_dir(&run.project, run_id);

        let mut figure_kinds = BTreeSet::new();
        let fig_dir = base.join("figures");
        if fig_dir.exists() {
            for entry in std::fs::read_dir(&fig_dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                if let Some(meta) = self.read_json::<FigureKindOnly>(&entry.path()).await? {
                    figure_kinds.insert(meta.kind);
                }
            }
        }

        Ok(RunTabCounts {
            metrics: dir_has_json(&base.join("metrics"), true),
            histograms: dir_has_json(&base.join("histograms"), true),
            texts: dir_has_json(&base.join("texts"), true),
            tables: dir_has_json(&base.join("tables"), false),
            media: dir_has_json(&base.join("media"), false),
            figure_kinds: figure_kinds.into_iter().collect(),
            dashboards,
        })
    }

    async fn heartbeat(&self, run_id: &str, ts: f64) -> StorageResult<()> {
        for meta in self.scan_runs().await? {
            if meta.run_id == run_id {
                let mut updated = meta;
                updated.heartbeat_at = Some(ts);
                return self.upsert_run(&updated).await;
            }
        }
        Err(StorageError::NotFound(run_id.into()))
    }

    async fn set_run_tags(&self, run_id: &str, tags: &[String]) -> StorageResult<()> {
        for meta in self.scan_runs().await? {
            if meta.run_id == run_id {
                let mut updated = meta;
                updated.tags = Some(tags.to_vec());
                return self.upsert_run(&updated).await;
            }
        }
        Ok(()) // run 不存在:幂等 no-op(与 SQL 后端语义一致)
    }

    async fn list_tags(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
    ) -> StorageResult<Vec<(String, u64)>> {
        use std::collections::HashMap;
        let runs = self.scan_runs().await?;
        let mut counts: HashMap<String, u64> = HashMap::new();
        for r in runs {
            if let Some(p) = project {
                if r.project != *p {
                    continue;
                }
            }
            if let Some(o) = owner_id {
                if r.owner_id != Some(o) {
                    continue;
                }
            }
            if let Some(tags) = &r.tags {
                for t in tags {
                    *counts.entry(t.clone()).or_insert(0) += 1;
                }
            }
        }
        let mut out: Vec<(String, u64)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(out)
    }

    async fn delete_run(&self, run_id: &str) -> StorageResult<()> {
        for meta in self.scan_runs().await? {
            if meta.run_id == run_id {
                std::fs::remove_dir_all(self.run_dir(&meta.project, &meta.run_id))?;
                return Ok(());
            }
        }
        Err(StorageError::NotFound(run_id.into()))
    }

    // ── Metrics ──

    async fn insert_metrics(&self, records: &[MetricRow]) -> StorageResult<()> {
        use std::collections::HashMap;
        let mut groups: HashMap<(String, String, String), Vec<MetricRow>> = HashMap::new();
        for r in records {
            groups
                .entry((r.run_id.clone(), r.key.clone(), r.context.clone()))
                .or_default()
                .push(r.clone());
        }
        for ((run_id, key, context), mut rows) in groups {
            let run = self
                .get_run(&run_id)
                .await?
                .ok_or_else(|| StorageError::NotFound(run_id.clone()))?;
            let path = self.metrics_file(&run_id, &run.project, &key, &context);
            let mut existing = self
                .read_json::<Vec<MetricRow>>(&path)
                .await?
                .unwrap_or_default();
            // 同 step 重写 = 覆盖(last-write-wins,与 sqlite/pg 唯一索引语义一致):
            // 后写替换同 (key,context,step) 旧行,而非追加重复
            for new_row in rows.drain(..) {
                if let Some(slot) = existing.iter_mut().find(|e| e.step == new_row.step) {
                    *slot = new_row;
                } else {
                    existing.push(new_row);
                }
            }
            self.write_json(&path, &existing).await?;
        }
        Ok(())
    }

    async fn query_metrics(&self, q: &MetricQuery) -> StorageResult<Vec<MetricRow>> {
        let run_id = q
            .run_id
            .as_deref()
            .ok_or_else(|| StorageError::InvalidOperation("run_id required".into()))?;
        let run = self
            .get_run(run_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(run_id.into()))?;
        let dir = self.run_dir(&run.project, run_id).join("metrics");
        let mut out = Vec::new();
        if dir.exists() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let (key, context) = parse_key_context(&fname);
                if let Some(fk) = &q.key {
                    if &key != fk {
                        continue;
                    }
                }
                if let Some(fc) = &q.context {
                    if &context != fc {
                        continue;
                    }
                }
                let mut rows = self
                    .read_json::<Vec<MetricRow>>(&entry.path())
                    .await?
                    .unwrap_or_default();
                // after_step 过滤:普通指标 / 单 key 精确查询严格 step > after;
                // 全 run 轮询下的系统指标(用行内未 sanitize 的 key/context 判定)保留独立 hw_step 全量可见语义
                let single_key = q.key.is_some();
                rows.retain(|r| match q.after_step {
                    Some(after) => {
                        let is_sys =
                            r.key.starts_with("system/") || r.context.starts_with("system/");
                        if !single_key && is_sys {
                            true
                        } else {
                            r.step > after
                        }
                    }
                    None => true,
                });
                rows.sort_by(|a, b| a.step.cmp(&b.step));
                // 每 metric 均匀采样到 q.max_points 个点(首/尾/每 k 个), 不截断历史
                if let Some(max) = q.max_points {
                    if rows.len() > max {
                        let total = rows.len();
                        let k = (total + max - 1) / max;
                        rows = rows
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| *i == 0 || *i == total - 1 || *i % k == 0)
                            .map(|(_, r)| r.clone())
                            .collect();
                    }
                }
                out.extend(rows);
            }
        }
        out.sort_by(|a, b| a.step.cmp(&b.step));
        Ok(out)
    }

    async fn get_max_step(&self, run_id: &str) -> StorageResult<Option<i64>> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        let dir = self.run_dir(&run.project, run_id).join("metrics");
        let mut max = None;
        if dir.exists() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let rows = self
                    .read_json::<Vec<MetricRow>>(&entry.path())
                    .await?
                    .unwrap_or_default();
                for r in rows {
                    max = Some(max.map_or(r.step, |m: i64| m.max(r.step)));
                }
            }
        }
        Ok(max)
    }

    async fn delete_metrics_for_run(&self, run_id: &str) -> StorageResult<()> {
        if let Some(run) = self.get_run(run_id).await? {
            let dir = self.run_dir(&run.project, run_id).join("metrics");
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
        }
        Ok(())
    }

    async fn truncate_after_step(&self, run_id: &str, keep_step: i64) -> StorageResult<()> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(()),
        };
        let base = self.run_dir(&run.project, run_id);

        // 1) metrics:逐文件过滤 Vec<MetricRow>,并收集全量行供 summary 重算
        let mut all_metrics: Vec<MetricRow> = Vec::new();
        let metrics_dir = base.join("metrics");
        if metrics_dir.exists() {
            for entry in std::fs::read_dir(&metrics_dir)? {
                let entry = entry?;
                let path = entry.path();
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let rows = self
                    .read_json::<Vec<MetricRow>>(&path)
                    .await?
                    .unwrap_or_default();
                let kept: Vec<MetricRow> =
                    rows.into_iter().filter(|r| r.step <= keep_step).collect();
                all_metrics.extend(kept.iter().cloned());
                self.write_json(&path, &kept).await?;
            }
        }

        // 2) histograms / texts:逐文件过滤 Vec<T>
        let hist_dir = base.join("histograms");
        if hist_dir.exists() {
            for entry in std::fs::read_dir(&hist_dir)? {
                let entry = entry?;
                let path = entry.path();
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let rows = self
                    .read_json::<Vec<HistogramRow>>(&path)
                    .await?
                    .unwrap_or_default();
                let kept: Vec<HistogramRow> =
                    rows.into_iter().filter(|r| r.step <= keep_step).collect();
                self.write_json(&path, &kept).await?;
            }
        }
        let texts_dir = base.join("texts");
        if texts_dir.exists() {
            for entry in std::fs::read_dir(&texts_dir)? {
                let entry = entry?;
                let path = entry.path();
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let rows = self
                    .read_json::<Vec<TextRow>>(&path)
                    .await?
                    .unwrap_or_default();
                let kept: Vec<TextRow> = rows.into_iter().filter(|r| r.step <= keep_step).collect();
                self.write_json(&path, &kept).await?;
            }
        }

        // 3) figures / tables / media:单行 JSON 文件,step > keep 直接删文件
        for dir_name in ["figures", "tables", "media"] {
            let dir = base.join(dir_name);
            if !dir.exists() {
                continue;
            }
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                // 三种单行结构都含 step 字段,用 Value 通用提取
                if let Some(v) = self.read_json::<serde_json::Value>(&path).await? {
                    if v.get("step")
                        .and_then(|s| s.as_i64())
                        .is_some_and(|s| s > keep_step)
                    {
                        std::fs::remove_file(&path)?;
                    }
                }
            }
        }

        // 4) summary:删掉已无保留数据的 (key,context),其余重算覆盖。
        //    file 模式的 SummaryRow 是整行单文件、无法部分更新,重算前先取回
        //    现有手工 user_val 一并写回(SQLite/PG 后端经 upsert COALESCE 保留)。
        let summary_dir = base.join("summary");
        if all_metrics.is_empty() {
            if summary_dir.exists() {
                std::fs::remove_dir_all(&summary_dir)?;
            }
            return Ok(());
        }
        let valid: std::collections::HashSet<(String, String)> = all_metrics
            .iter()
            .map(|m| (m.key.clone(), m.context.clone()))
            .collect();
        let mut user_vals: std::collections::HashMap<(String, String), Option<f64>> =
            std::collections::HashMap::new();
        if summary_dir.exists() {
            for entry in std::fs::read_dir(&summary_dir)? {
                let entry = entry?;
                let path = entry.path();
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                if let Some(s) = self.read_json::<SummaryRow>(&path).await? {
                    if valid.contains(&(s.key.clone(), s.context.clone())) {
                        user_vals.insert((s.key, s.context), s.user_val);
                    } else {
                        std::fs::remove_file(&path)?;
                    }
                }
            }
        }
        let mut sums = super::summarize_rows_for_run(run_id, &run.config, &all_metrics);
        for s in &mut sums {
            s.user_val = user_vals
                .get(&(s.key.clone(), s.context.clone()))
                .copied()
                .flatten();
        }
        self.upsert_summary(&sums).await?;
        Ok(())
    }

    // ── Histograms ──

    async fn insert_histograms(&self, records: &[HistogramRow]) -> StorageResult<()> {
        use std::collections::HashMap;
        let mut groups: HashMap<(String, String, String), Vec<HistogramRow>> = HashMap::new();
        for r in records {
            groups
                .entry((r.run_id.clone(), r.key.clone(), r.context.clone()))
                .or_default()
                .push(r.clone());
        }
        for ((run_id, key, context), mut rows) in groups {
            let run = self
                .get_run(&run_id)
                .await?
                .ok_or_else(|| StorageError::NotFound(run_id.clone()))?;
            let path = self.histograms_file(&run_id, &run.project, &key, &context);
            let mut existing = self
                .read_json::<Vec<HistogramRow>>(&path)
                .await?
                .unwrap_or_default();
            existing.append(&mut rows);
            self.write_json(&path, &existing).await?;
        }
        Ok(())
    }

    async fn query_histograms(
        &self,
        run_id: &str,
        key: Option<&str>,
        context: Option<&str>,
    ) -> StorageResult<Vec<HistogramRow>> {
        self.query_histograms_filtered(run_id, key, context, None)
            .await
    }

    async fn query_histograms_filtered(
        &self,
        run_id: &str,
        key: Option<&str>,
        context: Option<&str>,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<HistogramRow>> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let dir = self.run_dir(&run.project, run_id).join("histograms");
        let mut out = Vec::new();
        if dir.exists() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let (k, c) = parse_key_context(&fname);
                if let Some(fk) = key {
                    if k != sanitize(fk) && k != fk {
                        continue;
                    }
                }
                if let Some(fc) = context {
                    if c != sanitize(fc) && c != fc {
                        continue;
                    }
                }
                let rows = self
                    .read_json::<Vec<HistogramRow>>(&entry.path())
                    .await?
                    .unwrap_or_default();
                for h in rows {
                    if let Some(fk) = key {
                        if h.key != fk {
                            continue;
                        }
                    }
                    if let Some(fc) = context {
                        if h.context != fc {
                            continue;
                        }
                    }
                    if let Some(after) = after_step {
                        if h.step <= after {
                            continue;
                        }
                    }
                    out.push(h);
                }
            }
        }
        out.sort_by(|a, b| a.step.cmp(&b.step));
        Ok(out)
    }

    async fn delete_histograms_for_run(&self, run_id: &str) -> StorageResult<()> {
        if let Some(run) = self.get_run(run_id).await? {
            let dir = self.run_dir(&run.project, run_id).join("histograms");
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
        }
        Ok(())
    }

    // ── Project Ownership ──

    async fn get_project_owner(&self, project: &str) -> StorageResult<Option<i64>> {
        let mut runs = self.scan_runs().await?;
        runs.retain(|r| &r.project == project);
        runs.sort_by(|a, b| {
            a.created_at
                .partial_cmp(&b.created_at)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(runs.into_iter().find_map(|r| r.owner_id))
    }

    // ── Summary ──

    async fn upsert_summary(&self, summary: &[SummaryRow]) -> StorageResult<()> {
        for s in summary {
            let run = self
                .get_run(&s.run_id)
                .await?
                .ok_or_else(|| StorageError::NotFound(s.run_id.clone()))?;
            let path = self
                .run_dir(&run.project, &s.run_id)
                .join("summary")
                .join(format!(
                    "{}@{}.json",
                    sanitize(&s.key),
                    sanitize(&s.context)
                ));
            self.write_json(&path, s).await?;
        }
        Ok(())
    }

    async fn get_summary(&self, run_ids: &[String]) -> StorageResult<Vec<SummaryRow>> {
        if run_ids.is_empty() {
            return Ok(Vec::new());
        }
        // 单次 scan_runs 建映射,消除原先逐 run_id 调 get_run 造成的 O(R^2) 目录扫描
        let wanted: HashSet<&str> = run_ids.iter().map(|s| s.as_str()).collect();
        let proj_by_run: HashMap<String, String> = self
            .scan_runs()
            .await?
            .into_iter()
            .filter(|r| wanted.contains(r.run_id.as_str()))
            .map(|r| (r.run_id, r.project))
            .collect();
        let mut out = Vec::new();
        for rid in run_ids {
            if let Some(project) = proj_by_run.get(rid) {
                let dir = self.run_dir(project, rid).join("summary");
                if dir.exists() {
                    for entry in std::fs::read_dir(&dir)? {
                        let entry = entry?;
                        let fname = entry.file_name().to_string_lossy().to_string();
                        if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                            continue;
                        }
                        if let Some(s) = self.read_json::<SummaryRow>(&entry.path()).await? {
                            out.push(s);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    // ── Texts ──

    async fn insert_texts(&self, texts: &[TextRow]) -> StorageResult<()> {
        use std::collections::HashMap;
        let mut groups: HashMap<(String, String), Vec<TextRow>> = HashMap::new();
        for t in texts {
            groups
                .entry((t.run_id.clone(), t.name.clone()))
                .or_default()
                .push(t.clone());
        }
        for ((run_id, name), mut rows) in groups {
            let run = self
                .get_run(&run_id)
                .await?
                .ok_or_else(|| StorageError::NotFound(run_id.clone()))?;
            let path = self.texts_file(&run_id, &run.project, &name);
            let mut existing = self
                .read_json::<Vec<TextRow>>(&path)
                .await?
                .unwrap_or_default();
            existing.append(&mut rows);
            self.write_json(&path, &existing).await?;
        }
        Ok(())
    }

    async fn query_texts(
        &self,
        run_id: &str,
        name: &str,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<TextRow>> {
        self.query_texts_limited(run_id, name, after_step, None)
            .await
    }

    async fn query_texts_limited(
        &self,
        run_id: &str,
        name: &str,
        after_step: Option<i64>,
        limit: Option<usize>,
    ) -> StorageResult<Vec<TextRow>> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let mut out = Vec::new();
        if name.is_empty() {
            // 与 SQLite/PG 对齐:name 为空时返回该 run 下全部 texts 文件
            let dir = self.run_dir(&run.project, run_id).join("texts");
            if dir.exists() {
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let fname = entry.file_name().to_string_lossy().to_string();
                    if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                        continue;
                    }
                    let rows = self
                        .read_json::<Vec<TextRow>>(&entry.path())
                        .await?
                        .unwrap_or_default();
                    out.extend(
                        rows.into_iter()
                            .filter(|t| after_step.map_or(true, |a| t.step > a)),
                    );
                }
            }
        } else {
            let path = self.texts_file(run_id, &run.project, name);
            let rows = self
                .read_json::<Vec<TextRow>>(&path)
                .await?
                .unwrap_or_default();
            out.extend(
                rows.into_iter()
                    .filter(|t| after_step.map_or(true, |a| t.step > a)),
            );
        }
        out.sort_by(|a, b| a.step.cmp(&b.step));
        if let Some(lim) = limit {
            out.truncate(lim);
        }
        Ok(out)
    }

    // ── Figures ──

    async fn insert_figure(&self, fig: &FigureRow) -> StorageResult<()> {
        let run = self
            .get_run(&fig.run_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(fig.run_id.clone()))?;
        let path = self.figures_dir(&fig.run_id, &run.project).join(format!(
            "{}@{}.json",
            sanitize(&fig.name),
            fig.step
        ));
        self.write_json(&path, fig).await
    }

    async fn query_figures(
        &self,
        run_id: &str,
        name: Option<&str>,
    ) -> StorageResult<Vec<FigureRow>> {
        self.query_figures_filtered(run_id, name, None, None).await
    }

    async fn query_figures_filtered(
        &self,
        run_id: &str,
        name: Option<&str>,
        kinds: Option<&[String]>,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<FigureRow>> {
        if let Some(ks) = kinds {
            if ks.is_empty() {
                return Ok(Vec::new());
            }
        }
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let dir = self.figures_dir(run_id, &run.project);
        let name_sanitized = name.map(sanitize);
        let mut out = Vec::new();
        if dir.exists() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                let (fig_name, step_str) = parse_key_context(&fname);
                if let Some(ref ns) = name_sanitized {
                    if &fig_name != ns && name != Some(fig_name.as_str()) {
                        continue;
                    }
                }
                if let Some(after) = after_step {
                    if let Ok(step_num) = step_str.parse::<i64>() {
                        if step_num <= after {
                            continue;
                        }
                    }
                }
                if let Some(fig) = self.read_json::<FigureRow>(&entry.path()).await? {
                    if let Some(n) = name {
                        if fig.name != n {
                            continue;
                        }
                    }
                    if let Some(ks) = kinds {
                        if !ks.iter().any(|k| k == &fig.kind) {
                            continue;
                        }
                    }
                    if let Some(after) = after_step {
                        if fig.step <= after {
                            continue;
                        }
                    }
                    out.push(fig);
                }
            }
        }
        out.sort_by(|a, b| a.step.cmp(&b.step));
        Ok(out)
    }

    // ── Users ──

    async fn insert_user(&self, user: &UserRow) -> StorageResult<i64> {
        let mut users = self.load_json::<UserRow>("_users.json").await?;
        if users.iter().any(|u| u.username == user.username) {
            return Err(StorageError::InvalidOperation(
                "username already exists".into(),
            ));
        }
        let id = self.next_id().await?;
        let mut u = user.clone();
        u.id = Some(id);
        users.push(u);
        self.save_json("_users.json", &users).await?;
        Ok(id)
    }

    async fn get_user_by_username(&self, username: &str) -> StorageResult<Option<UserRow>> {
        Ok(self
            .load_json::<UserRow>("_users.json")
            .await?
            .into_iter()
            .find(|u| u.username == username))
    }

    async fn get_user_by_id(&self, id: i64) -> StorageResult<Option<UserRow>> {
        Ok(self
            .load_json::<UserRow>("_users.json")
            .await?
            .into_iter()
            .find(|u| u.id == Some(id)))
    }

    async fn list_users(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<UserRow>> {
        let users = self.load_json::<UserRow>("_users.json").await?;
        Ok(users
            .into_iter()
            .skip(offset.unwrap_or(0) as usize)
            .take(limit.unwrap_or(100) as usize)
            .collect())
    }

    async fn count_users(&self) -> StorageResult<u64> {
        Ok(self.load_json::<UserRow>("_users.json").await?.len() as u64)
    }

    async fn get_user_theme(&self, user_id: i64) -> StorageResult<String> {
        let users = self.load_json::<UserRow>("_users.json").await?;
        Ok(users
            .into_iter()
            .find(|u| u.id == Some(user_id))
            .map(|u| u.theme)
            .unwrap_or_else(|| "{}".into()))
    }

    async fn update_user_theme(&self, user_id: i64, theme_json: &str) -> StorageResult<()> {
        let mut users = self.load_json::<UserRow>("_users.json").await?;
        for u in users.iter_mut() {
            if u.id == Some(user_id) {
                u.theme = theme_json.into();
            }
        }
        self.save_json("_users.json", &users).await
    }

    async fn update_user_role(&self, id: i64, role: &str) -> StorageResult<()> {
        let mut users = self.load_json::<UserRow>("_users.json").await?;
        let mut found = false;
        for u in users.iter_mut() {
            if u.id == Some(id) {
                u.role = role.into();
                found = true;
            }
        }
        if found {
            self.save_json("_users.json", &users).await?;
        }
        Ok(())
    }

    async fn update_user_password(&self, id: i64, password: &str) -> StorageResult<()> {
        let mut users = self.load_json::<UserRow>("_users.json").await?;
        let mut found = false;
        for u in users.iter_mut() {
            if u.id == Some(id) {
                u.password = password.into();
                found = true;
            }
        }
        if found {
            self.save_json("_users.json", &users).await?;
        }
        Ok(())
    }

    async fn delete_user(&self, id: i64) -> StorageResult<()> {
        let mut users = self.load_json::<UserRow>("_users.json").await?;
        users.retain(|u| u.id != Some(id));
        self.save_json("_users.json", &users).await
    }

    // ── Reports ──

    async fn insert_report(&self, report: &ReportRow) -> StorageResult<String> {
        let mut reports = self.load_json::<ReportRow>("_reports.json").await?;
        let id = format!("report_{:x}", rand::random::<u64>());
        let mut r = report.clone();
        r.id = Some(id.clone());
        reports.push(r);
        self.save_json("_reports.json", &reports).await?;
        Ok(id)
    }

    async fn update_report(&self, id: &str, title: &str, body: &str) -> StorageResult<()> {
        let mut reports = self.load_json::<ReportRow>("_reports.json").await?;
        for r in reports.iter_mut() {
            if r.id.as_deref() == Some(id) {
                r.title = title.into();
                r.body = body.into();
            }
        }
        self.save_json("_reports.json", &reports).await
    }

    async fn delete_report(&self, id: &str) -> StorageResult<()> {
        let mut reports = self.load_json::<ReportRow>("_reports.json").await?;
        reports.retain(|r| r.id.as_deref() != Some(id));
        self.save_json("_reports.json", &reports).await
    }

    async fn list_reports(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ReportRow>> {
        let reports = self.load_json::<ReportRow>("_reports.json").await?;
        let filtered: Vec<_> = reports
            .into_iter()
            .filter(|r| project.map_or(true, |p| r.project == p))
            .filter(|r| owner_id.map_or(true, |o| r.owner_id == Some(o)))
            .collect();
        Ok(filtered
            .into_iter()
            .skip(offset.unwrap_or(0) as usize)
            .take(limit.unwrap_or(100) as usize)
            .collect())
    }

    async fn count_reports(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
    ) -> StorageResult<u64> {
        let reports = self.load_json::<ReportRow>("_reports.json").await?;
        Ok(reports
            .into_iter()
            .filter(|r| project.map_or(true, |p| r.project == p))
            .filter(|r| owner_id.map_or(true, |o| r.owner_id == Some(o)))
            .count() as u64)
    }

    async fn delete_runs_by_project(&self, project: &str) -> StorageResult<usize> {
        let runs = self.scan_runs().await?;
        let project_runs: Vec<_> = runs.into_iter().filter(|r| r.project == project).collect();
        let count = project_runs.len();
        for r in &project_runs {
            let dir = self.run_dir(&r.project, &r.run_id);
            let _ = std::fs::remove_dir_all(&dir);
        }
        // 清理项目目录
        let proj_dir = self.root.join(project);
        if proj_dir.exists() {
            let _ = std::fs::remove_dir_all(&proj_dir);
        }
        // 清理该项目 reports
        let mut reports = self.load_json::<ReportRow>("_reports.json").await?;
        reports.retain(|r| r.project != project);
        self.save_json("_reports.json", &reports).await?;
        Ok(count)
    }

    async fn get_report(&self, id: &str) -> StorageResult<Option<ReportRow>> {
        Ok(self
            .load_json::<ReportRow>("_reports.json")
            .await?
            .into_iter()
            .find(|r| r.id.as_deref() == Some(id)))
    }

    // ── Explores ──
    async fn insert_explore(&self, e: &ExploreRow) -> StorageResult<String> {
        let mut explores = self.load_json::<ExploreRow>("_explores.json").await?;
        let id = format!("explore_{:x}", rand::random::<u64>());
        let mut x = e.clone();
        x.id = Some(id.clone());
        explores.push(x);
        self.save_json("_explores.json", &explores).await?;
        Ok(id)
    }

    async fn update_explore(
        &self,
        id: &str,
        title: &str,
        description: &str,
        run_ids: &str,
        config: &str,
    ) -> StorageResult<()> {
        let mut explores = self.load_json::<ExploreRow>("_explores.json").await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        for x in explores.iter_mut() {
            if x.id.as_deref() == Some(id) {
                x.title = title.into();
                x.description = description.into();
                x.run_ids = run_ids.into();
                x.config = config.into();
                x.updated_at = now;
            }
        }
        self.save_json("_explores.json", &explores).await
    }

    async fn delete_explore(&self, id: &str) -> StorageResult<()> {
        let mut explores = self.load_json::<ExploreRow>("_explores.json").await?;
        explores.retain(|x| x.id.as_deref() != Some(id));
        self.save_json("_explores.json", &explores).await
    }

    async fn list_explores(
        &self,
        owner_id: i64,
        project: Option<&str>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ExploreRow>> {
        let explores = self.load_json::<ExploreRow>("_explores.json").await?;
        let filtered: Vec<_> = explores
            .into_iter()
            .filter(|x| owner_id == 0 || x.owner_id == owner_id)
            .filter(|x| project.map_or(true, |p| x.project == p))
            .collect();
        Ok(filtered
            .into_iter()
            .skip(offset.unwrap_or(0) as usize)
            .take(limit.unwrap_or(100) as usize)
            .collect())
    }

    async fn count_explores(&self, owner_id: i64, project: Option<&str>) -> StorageResult<u64> {
        let explores = self.load_json::<ExploreRow>("_explores.json").await?;
        Ok(explores
            .into_iter()
            .filter(|x| owner_id == 0 || x.owner_id == owner_id)
            .filter(|x| project.map_or(true, |p| x.project == p))
            .count() as u64)
    }

    async fn get_explore(&self, id: &str) -> StorageResult<Option<ExploreRow>> {
        Ok(self
            .load_json::<ExploreRow>("_explores.json")
            .await?
            .into_iter()
            .find(|x| x.id.as_deref() == Some(id)))
    }

    // ── Run dashboards ──
    async fn insert_run_dashboard(&self, d: &RunDashboardRow) -> StorageResult<String> {
        let mut dashes = self
            .load_json::<RunDashboardRow>("_run_dashboards.json")
            .await?;
        let id = format!("dash_{:x}", rand::random::<u64>());
        let mut row = d.clone();
        row.id = Some(id.clone());
        dashes.push(row);
        self.save_json("_run_dashboards.json", &dashes).await?;
        Ok(id)
    }

    async fn update_run_dashboard(&self, id: &str, title: &str, layout: &str) -> StorageResult<()> {
        let mut dashes = self
            .load_json::<RunDashboardRow>("_run_dashboards.json")
            .await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        for x in dashes.iter_mut() {
            if x.id.as_deref() == Some(id) {
                x.title = title.into();
                x.layout = layout.into();
                x.updated_at = now;
            }
        }
        self.save_json("_run_dashboards.json", &dashes).await
    }

    async fn delete_run_dashboard(&self, id: &str) -> StorageResult<()> {
        let mut dashes = self
            .load_json::<RunDashboardRow>("_run_dashboards.json")
            .await?;
        dashes.retain(|x| x.id.as_deref() != Some(id));
        self.save_json("_run_dashboards.json", &dashes).await
    }

    async fn list_run_dashboards(&self, run_id: &str) -> StorageResult<Vec<RunDashboardRow>> {
        let mut dashes: Vec<_> = self
            .load_json::<RunDashboardRow>("_run_dashboards.json")
            .await?
            .into_iter()
            .filter(|x| x.run_id == run_id)
            .collect();
        dashes.sort_by(|a, b| a.created_at.total_cmp(&b.created_at).then(a.id.cmp(&b.id)));
        Ok(dashes)
    }

    async fn get_run_dashboard(&self, id: &str) -> StorageResult<Option<RunDashboardRow>> {
        Ok(self
            .load_json::<RunDashboardRow>("_run_dashboards.json")
            .await?
            .into_iter()
            .find(|x| x.id.as_deref() == Some(id)))
    }

    // ── Danmaku ──

    async fn insert_danmaku(&self, msg: &DanmakuMessage) -> StorageResult<i64> {
        let run = self
            .get_run(&msg.run_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(msg.run_id.clone()))?;
        let id = self.next_id().await?;
        let path = self.danmaku_file(&msg.run_id, &run.project);
        let mut msgs = self
            .read_json::<Vec<DanmakuMessage>>(&path)
            .await?
            .unwrap_or_default();
        let mut row = msg.clone();
        row.id = Some(id);
        msgs.push(row);
        self.write_json(&path, &msgs).await?;
        Ok(id)
    }

    async fn list_danmaku(
        &self,
        run_id: &str,
        before_id: Option<i64>,
        since_id: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<DanmakuMessage>> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let path = self.danmaku_file(run_id, &run.project);
        let mut msgs = self
            .read_json::<Vec<DanmakuMessage>>(&path)
            .await?
            .unwrap_or_default();
        msgs.sort_by_key(|m| m.id.unwrap_or(0));
        let filtered: Vec<DanmakuMessage> = match (since_id, before_id) {
            (Some(sid), _) => msgs
                .into_iter()
                .filter(|m| m.id.unwrap_or(0) > sid)
                .collect(),
            (None, Some(bid)) => msgs
                .into_iter()
                .filter(|m| m.id.unwrap_or(0) < bid)
                .collect(),
            (None, None) => msgs,
        };
        // 取最新 limit 条(排序后尾部),保持升序
        let take = limit.max(0) as usize;
        let start = filtered.len().saturating_sub(take);
        Ok(filtered[start..].to_vec())
    }

    async fn count_danmaku(&self, run_id: &str) -> StorageResult<u64> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(0),
        };
        let path = self.danmaku_file(run_id, &run.project);
        let msgs = self
            .read_json::<Vec<DanmakuMessage>>(&path)
            .await?
            .unwrap_or_default();
        Ok(msgs.len() as u64)
    }

    async fn delete_danmaku(&self, run_id: &str, id: i64) -> StorageResult<()> {
        // 文件不存在 / run 不存在 → 幂等成功
        let path = match self.get_run(run_id).await? {
            Some(r) => self.danmaku_file(run_id, &r.project),
            None => return Ok(()),
        };
        let mut msgs = match self.read_json::<Vec<DanmakuMessage>>(&path).await? {
            Some(v) => v,
            None => return Ok(()),
        };
        let before = msgs.len();
        msgs.retain(|m| m.id != Some(id));
        if msgs.len() != before {
            self.write_json(&path, &msgs).await?;
        }
        Ok(())
    }

    // ── Tables ──

    async fn insert_table(&self, table: &TableRow) -> StorageResult<i64> {
        let id = self.next_id().await?;
        let run = self
            .get_run(&table.run_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(table.run_id.clone()))?;
        let mut t = table.clone();
        t.id = Some(id);
        let path = self.tables_dir(&table.run_id, &run.project).join(format!(
            "{}_{}.json",
            sanitize(&table.name),
            id
        ));
        self.write_json(&path, &t).await?;
        Ok(id)
    }

    async fn query_tables(&self, run_id: &str, name: Option<&str>) -> StorageResult<Vec<TableRow>> {
        self.query_tables_filtered(run_id, name, true, None).await
    }

    async fn query_tables_filtered(
        &self,
        run_id: &str,
        name: Option<&str>,
        include_data: bool,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<TableRow>> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let dir = self.tables_dir(run_id, &run.project);
        let mut out = Vec::new();
        if dir.exists() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                if let Some(mut t) = self.read_json::<TableRow>(&entry.path()).await? {
                    if let Some(n) = name {
                        if t.name != n {
                            continue;
                        }
                    }
                    if let Some(after) = after_step {
                        if t.step <= after {
                            continue;
                        }
                    }
                    if !include_data {
                        t.data = serde_json::Value::Array(Vec::new());
                    }
                    out.push(t);
                }
            }
        }
        out.sort_by(|a, b| a.step.cmp(&b.step));
        Ok(out)
    }

    async fn get_table_by_id(&self, id: i64) -> StorageResult<Option<TableRow>> {
        for run in self.scan_runs().await? {
            let dir = self.tables_dir(&run.run_id, &run.project);
            if dir.exists() {
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let fname = entry.file_name().to_string_lossy().to_string();
                    if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                        continue;
                    }
                    if let Some(t) = self.read_json::<TableRow>(&entry.path()).await? {
                        if t.id == Some(id) {
                            return Ok(Some(t));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    // ── Media ──

    async fn insert_media(&self, media: &MediaRow) -> StorageResult<i64> {
        let id = self.next_id().await?;
        let run = self
            .get_run(&media.run_id)
            .await?
            .ok_or_else(|| StorageError::NotFound(media.run_id.clone()))?;
        let mut m = media.clone();
        m.id = Some(id);
        let path = self.media_dir(&media.run_id, &run.project).join(format!(
            "{}_{}.json",
            sanitize(&media.name),
            id
        ));
        self.write_json(&path, &m).await?;
        Ok(id)
    }

    async fn query_media(&self, run_id: &str, kind: Option<&str>) -> StorageResult<Vec<MediaRow>> {
        self.query_media_filtered(run_id, kind, None).await
    }

    async fn query_media_filtered(
        &self,
        run_id: &str,
        kind: Option<&str>,
        after_step: Option<i64>,
    ) -> StorageResult<Vec<MediaRow>> {
        let run = match self.get_run(run_id).await? {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let dir = self.media_dir(run_id, &run.project);
        let mut out = Vec::new();
        if dir.exists() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                    continue;
                }
                if let Some(m) = self.read_json::<MediaRow>(&entry.path()).await? {
                    if let Some(k) = kind {
                        if m.kind != k {
                            continue;
                        }
                    }
                    if let Some(after) = after_step {
                        if m.step <= after {
                            continue;
                        }
                    }
                    out.push(m);
                }
            }
        }
        out.sort_by(|a, b| a.step.cmp(&b.step));
        Ok(out)
    }

    async fn get_media_by_id(&self, id: i64) -> StorageResult<Option<MediaRow>> {
        for run in self.scan_runs().await? {
            let dir = self.media_dir(&run.run_id, &run.project);
            if dir.exists() {
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let fname = entry.file_name().to_string_lossy().to_string();
                    if !fname.ends_with(".json") || fname.ends_with(".tmp") {
                        continue;
                    }
                    if let Some(m) = self.read_json::<MediaRow>(&entry.path()).await? {
                        if m.id == Some(id) {
                            return Ok(Some(m));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    // ── Artifacts ──

    async fn insert_artifact(&self, _meta: &ArtifactMeta) -> StorageResult<()> {
        Ok(())
    }

    // ── Shares ──

    async fn create_share(
        &self,
        token: &str,
        resource_type: &str,
        resource_id: &str,
        expires_at: Option<f64>,
    ) -> StorageResult<()> {
        let mut shares = self.load_json::<ShareInfo>("_shares.json").await?;
        if shares.iter().any(|s| s.token == token) {
            return Err(StorageError::InvalidOperation(
                "share token already exists".into(),
            ));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        shares.push(ShareInfo {
            token: token.into(),
            resource_type: resource_type.into(),
            resource_id: resource_id.into(),
            created_at: now,
            expires_at,
        });
        self.save_json("_shares.json", &shares).await
    }

    async fn get_share(&self, token: &str) -> StorageResult<Option<(String, String, Option<f64>)>> {
        Ok(self
            .load_json::<ShareInfo>("_shares.json")
            .await?
            .into_iter()
            .find(|s| s.token == token)
            .map(|s| (s.resource_type, s.resource_id, s.expires_at)))
    }

    async fn list_shares(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ShareInfo>> {
        let shares = self.load_json::<ShareInfo>("_shares.json").await?;
        Ok(shares
            .into_iter()
            .skip(offset.unwrap_or(0) as usize)
            .take(limit.unwrap_or(100) as usize)
            .collect())
    }

    async fn count_shares(&self) -> StorageResult<u64> {
        Ok(self.load_json::<ShareInfo>("_shares.json").await?.len() as u64)
    }

    async fn delete_share(&self, token: &str) -> StorageResult<()> {
        let mut shares = self.load_json::<ShareInfo>("_shares.json").await?;
        shares.retain(|s| s.token != token);
        self.save_json("_shares.json", &shares).await
    }

    async fn update_share_expiry(&self, token: &str, expires_at: Option<f64>) -> StorageResult<()> {
        let mut shares = self.load_json::<ShareInfo>("_shares.json").await?;
        for s in shares.iter_mut() {
            if s.token == token {
                s.expires_at = expires_at;
            }
        }
        self.save_json("_shares.json", &shares).await
    }

    async fn delete_expired_shares(&self) -> StorageResult<usize> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let mut shares = self.load_json::<ShareInfo>("_shares.json").await?;
        let before = shares.len();
        shares.retain(|s| s.expires_at.map_or(true, |e| e > now));
        let removed = before - shares.len();
        self.save_json("_shares.json", &shares).await?;
        Ok(removed)
    }

    // ── API Tokens ──

    async fn create_api_token(
        &self,
        token: &str,
        user_id: i64,
        name: Option<&str>,
        expires_at: Option<f64>,
    ) -> StorageResult<()> {
        let mut tokens = self.load_json::<ApiToken>("_api_tokens.json").await?;
        if tokens.iter().any(|t| t.token == token) {
            return Err(StorageError::InvalidOperation(
                "api token already exists".into(),
            ));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        tokens.push(ApiToken {
            token: token.into(),
            user_id,
            name: name.map(String::from),
            created_at: now,
            expires_at,
        });
        self.save_json("_api_tokens.json", &tokens).await
    }

    async fn list_api_tokens(&self, user_id: i64) -> StorageResult<Vec<ApiToken>> {
        Ok(self
            .load_json::<ApiToken>("_api_tokens.json")
            .await?
            .into_iter()
            .filter(|t| t.user_id == user_id)
            .collect())
    }

    async fn delete_api_token(&self, token: &str) -> StorageResult<()> {
        let mut tokens = self.load_json::<ApiToken>("_api_tokens.json").await?;
        tokens.retain(|t| t.token != token);
        self.save_json("_api_tokens.json", &tokens).await
    }

    async fn delete_api_tokens_by_name(&self, name: &str) -> StorageResult<usize> {
        let mut tokens = self.load_json::<ApiToken>("_api_tokens.json").await?;
        let before = tokens.len();
        tokens.retain(|t| t.name.as_deref() != Some(name));
        let removed = before - tokens.len();
        self.save_json("_api_tokens.json", &tokens).await?;
        Ok(removed)
    }

    async fn update_api_token_expiry(
        &self,
        token: &str,
        expires_at: Option<f64>,
    ) -> StorageResult<()> {
        let mut tokens = self.load_json::<ApiToken>("_api_tokens.json").await?;
        for t in tokens.iter_mut() {
            if t.token == token {
                t.expires_at = expires_at;
            }
        }
        self.save_json("_api_tokens.json", &tokens).await
    }

    async fn get_user_by_api_token(&self, token: &str) -> StorageResult<Option<UserRow>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let tokens = self.load_json::<ApiToken>("_api_tokens.json").await?;
        let found = tokens
            .into_iter()
            .find(|t| t.token == token && t.expires_at.map_or(true, |e| e > now));
        match found {
            Some(t) => self.get_user_by_id(t.user_id).await,
            None => Ok(None),
        }
    }
}
