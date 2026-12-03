use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::Row;
use std::collections::HashMap;
use std::str::FromStr;

use crate::domain::{
    ApiToken, ArtifactMeta, DanmakuMessage, ExploreRow, FigureRow, HistogramRow, MediaRow,
    MetricQuery, MetricRow, ReportRow, RunDashboardRow, RunFilter, RunMeta, RunTabCounts,
    ShareInfo, SummaryRow, TableRow, TextRow, UserRow,
};
use crate::error::{StorageError, StorageResult};
use crate::storage::Storage;

pub struct SqliteStorage {
    pool: SqlitePool,
}

impl SqliteStorage {
    pub async fn open(path: &str) -> StorageResult<Self> {
        let opts = SqliteConnectOptions::from_str(path)
            .map_err(|e| StorageError::Database(sqlx::Error::Protocol(e.to_string())))?
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            // sqlx 默认即 5s,显式化便于审计(并发写者遇 BUSY 最多等 5s 而非立即报错)
            .busy_timeout(std::time::Duration::from_secs(5))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            // 连接 30s 强制回收:WAL 读快照随连接生命周期钉住,同文件被其他进程
            // (本地模式 SDK 直写)持续追加时,长驻旧连接可能读到过期快照——
            // 表现为 UI 轮询拿到陈旧曲线(max_step 不变→LTTB 缓存键不换)。
            // 回收后新连接必见最新提交;配合 server 侧缓存键含 last_step,
            // 活跃 run 的 5s 轮询即时反映新数据。
            .max_lifetime(Some(std::time::Duration::from_secs(30)))
            // cache_size/mmap_size 是 per-connection pragma(默认页缓存仅 ~2MB,大库
            // 冷查询全靠磁盘;64MB 页缓存 + 256MB mmap)——须在每条连接建立时执行,
            // 事后 raw PRAGMA 只影响执行它的单条连接,sqlx 0.8 无对应 options 方法
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    let _ = sqlx::query("PRAGMA cache_size = -65536")
                        .execute(&mut *conn)
                        .await;
                    let _ = sqlx::query("PRAGMA mmap_size = 268435456")
                        .execute(&mut *conn)
                        .await;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await?;

        // Performance PRAGMAs (best-effort — WAL may fail on some filesystems)
        let _ = sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await;
        let _ = sqlx::query("PRAGMA synchronous = NORMAL")
            .execute(&pool)
            .await;
        let _ = sqlx::query("PRAGMA foreign_keys = ON").execute(&pool).await;
        // 限制 -wal 无界增长(TRUNCATE 任务间隙的兜底;64MB 足够大批量写入)
        let _ = sqlx::query("PRAGMA journal_size_limit = 67108864")
            .execute(&pool)
            .await;

        // 周期性 TRUNCATE checkpoint:把 WAL 合并回主 db 文件并截断 -wal。
        // 否则"只拷贝主 db 文件"的备份会丢最近写入(尚未 checkpoint 的都在 -wal 里)。
        // 忙碌时 checkpoint 失败无害,下个周期重试。
        // TRAILER_NO_CHECKPOINT=1 可跳过(实验二分开关,见 scripts/db-diagnostics/)。
        if std::env::var("TRAILER_NO_CHECKPOINT").ok().as_deref() != Some("1") {
            let checkpoint_pool = pool.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await; // 首个 tick 立即完成,跳过
                loop {
                    interval.tick().await;
                    let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                        .execute(&checkpoint_pool)
                        .await;
                }
            });
        }

        let store = Self { pool };
        store.run_migrations().await?;
        Ok(store)
    }

    async fn run_migrations(&self) -> StorageResult<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS runs (
                run_id       TEXT PRIMARY KEY,
                project      TEXT NOT NULL,
                group_name   TEXT,
                name         TEXT,
                state        TEXT NOT NULL DEFAULT 'running',
                config       TEXT NOT NULL DEFAULT '{}',
                env          TEXT NOT NULL DEFAULT '{}',
                git_commit   TEXT,
                sweep_id     TEXT,
                created_at   REAL NOT NULL,
                heartbeat_at REAL,
                tags         TEXT DEFAULT '[]',
                owner_id     INTEGER
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS metrics (
                run_id    TEXT NOT NULL,
                step      BIGINT NOT NULL,
                wall_time REAL NOT NULL,
                key       TEXT NOT NULL,
                context   TEXT NOT NULL DEFAULT '',
                value     REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        // metrics 同 step upsert(last-write-wins)迁移:仅在唯一索引尚未建立时执行一次去重,
        // 避免大库每次重启都做全表 GROUP BY / DELETE 扫描。
        let has_unique_idx: i64 = sqlx::query(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_metrics_unique'",
        )
        .fetch_one(&self.pool)
        .await?
        .get(0);
        if has_unique_idx == 0 {
            sqlx::query("DROP INDEX IF EXISTS idx_metrics_run_key")
                .execute(&self.pool)
                .await?;
            sqlx::query(
                "DELETE FROM metrics WHERE rowid NOT IN \
                 (SELECT MAX(rowid) FROM metrics GROUP BY run_id, key, context, step)",
            )
            .execute(&self.pool)
            .await?;
            sqlx::query(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_metrics_unique ON metrics(run_id, key, context, step)",
            )
            .execute(&self.pool)
            .await?;
        }

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS histograms (
                run_id        TEXT NOT NULL,
                step          BIGINT NOT NULL,
                wall_time     REAL NOT NULL,
                key           TEXT NOT NULL,
                context       TEXT NOT NULL DEFAULT '',
                bucket_limits TEXT NOT NULL DEFAULT '[]',
                bucket_counts TEXT NOT NULL DEFAULT '[]',
                min           REAL NOT NULL,
                max           REAL NOT NULL,
                num           BIGINT NOT NULL,
                sum           REAL NOT NULL,
                sum_squares   REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_histograms_run_key ON histograms(run_id, key, context, step)"
        ).execute(&self.pool).await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS run_summary (
                run_id    TEXT NOT NULL,
                key       TEXT NOT NULL,
                context   TEXT NOT NULL DEFAULT '',
                last      REAL,
                best      REAL,
                best_step BIGINT,
                min_val   REAL,
                max_val   REAL,
                user_val  REAL,
                PRIMARY KEY (run_id, key, context)
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS texts (
                run_id TEXT NOT NULL, step BIGINT NOT NULL,
                name TEXT NOT NULL, body TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS figures (
                run_id TEXT NOT NULL, step BIGINT NOT NULL,
                name TEXT NOT NULL, kind TEXT NOT NULL,
                body TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS trailer_users (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                username   TEXT UNIQUE NOT NULL,
                password   TEXT NOT NULL,
                role       TEXT NOT NULL DEFAULT 'experimenter',
                created_at REAL NOT NULL,
                theme      TEXT NOT NULL DEFAULT '{}'
            )",
        )
        .execute(&self.pool)
        .await?;
        // 兼容旧库:补 theme 列(若已存在则忽略)
        let _ =
            sqlx::query("ALTER TABLE trailer_users ADD COLUMN theme TEXT NOT NULL DEFAULT '{}'")
                .execute(&self.pool)
                .await;

        // 迁移:旧版 reports 表 id 为 INTEGER,重建为 TEXT(旧数据删除)
        {
            let old: i64 = sqlx::query(
                "SELECT COUNT(*) FROM pragma_table_info('reports') WHERE name='id' AND type LIKE '%INT%'"
            ).fetch_one(&self.pool).await?.get(0);
            if old > 0 {
                sqlx::query("DROP TABLE reports")
                    .execute(&self.pool)
                    .await?;
            }
        }
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS reports (
                id         TEXT PRIMARY KEY,
                owner_id   INTEGER,
                project    TEXT NOT NULL,
                title      TEXT NOT NULL,
                body       TEXT NOT NULL,
                created_at REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        // 迁移:旧版 explores 表 id 为 INTEGER,重建为 TEXT(旧数据删除)
        {
            let old: i64 = sqlx::query(
                "SELECT COUNT(*) FROM pragma_table_info('explores') WHERE name='id' AND type LIKE '%INT%'"
            ).fetch_one(&self.pool).await?.get(0);
            if old > 0 {
                sqlx::query("DROP TABLE explores")
                    .execute(&self.pool)
                    .await?;
            }
        }
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS explores (
                id          TEXT PRIMARY KEY,
                owner_id    INTEGER NOT NULL,
                project     TEXT NOT NULL DEFAULT '',
                title       TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                run_ids     TEXT NOT NULL,
                config      TEXT NOT NULL DEFAULT '{}',
                created_at  REAL NOT NULL,
                updated_at  REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        // 迁移:chart_defs 已并入 explores.config(layout JSON),旧库删列
        // (新库该列不存在,报 Duplicate column/无该列容错忽略——同 ADD COLUMN 先例)。
        // 必须执行:旧列 NOT NULL 而 INSERT 不再写它,不删则每次插入必失败。
        let _ = sqlx::query("ALTER TABLE explores DROP COLUMN chart_defs")
            .execute(&self.pool)
            .await;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS run_dashboards (
                id         TEXT PRIMARY KEY,
                run_id     TEXT NOT NULL,
                title      TEXT NOT NULL,
                layout     TEXT NOT NULL DEFAULT '{\"version\":1,\"widgets\":[]}',
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_run_dashboards_run ON run_dashboards(run_id)")
            .execute(&self.pool)
            .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS tables (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id     TEXT NOT NULL,
                step       BIGINT NOT NULL,
                name       TEXT NOT NULL,
                columns    TEXT NOT NULL,
                data       TEXT NOT NULL,
                row_count  BIGINT NOT NULL,
                created_at REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS media (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id     TEXT NOT NULL,
                step       BIGINT NOT NULL,
                name       TEXT NOT NULL,
                kind       TEXT NOT NULL,
                ext        TEXT NOT NULL,
                hash       TEXT NOT NULL,
                file_path  TEXT NOT NULL,
                size       BIGINT NOT NULL,
                created_at REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS artifacts (
                id        INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id    TEXT NOT NULL,
                step      BIGINT,
                name      TEXT NOT NULL,
                kind      TEXT NOT NULL,
                hash      TEXT NOT NULL,
                rel_path  TEXT NOT NULL,
                size      BIGINT,
                created_at REAL,
                UNIQUE(run_id, name, step, hash)
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS shares (
                token         TEXT PRIMARY KEY,
                resource_type TEXT NOT NULL,
                resource_id   TEXT NOT NULL,
                created_at    REAL NOT NULL,
                expires_at    REAL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS api_tokens (
                token      TEXT PRIMARY KEY,
                user_id    INTEGER NOT NULL,
                name       TEXT,
                created_at REAL NOT NULL,
                expires_at REAL
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_api_tokens_user ON api_tokens(user_id)")
            .execute(&self.pool)
            .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS danmaku_messages (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id     TEXT NOT NULL,
                nickname   TEXT NOT NULL,
                content    TEXT NOT NULL,
                color      TEXT NOT NULL DEFAULT '',
                client_id  TEXT NOT NULL DEFAULT '',
                created_at REAL NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_danmaku_run ON danmaku_messages(run_id, id)")
            .execute(&self.pool)
            .await?;
        // 补齐日志与 runs 常用查询索引(幂等,消除 board 打开与轮询时的全表扫描)
        for ddl in [
            "CREATE INDEX IF NOT EXISTS idx_figures_run_kind_step ON figures(run_id, kind, step)",
            "CREATE INDEX IF NOT EXISTS idx_tables_run_step ON tables(run_id, step)",
            "CREATE INDEX IF NOT EXISTS idx_media_run_kind_step ON media(run_id, kind, step)",
            "CREATE INDEX IF NOT EXISTS idx_texts_run_step ON texts(run_id, step)",
            "CREATE INDEX IF NOT EXISTS idx_runs_project_created ON runs(project, created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_runs_state ON runs(state)",
        ] {
            sqlx::query(ddl).execute(&self.pool).await?;
        }
        // 旧库补 color 列(重复执行报 Duplicate column,容错忽略)
        let _ =
            sqlx::query("ALTER TABLE danmaku_messages ADD COLUMN color TEXT NOT NULL DEFAULT ''")
                .execute(&self.pool)
                .await;

        Ok(())
    }
}

#[async_trait]
impl Storage for SqliteStorage {
    async fn insert_metrics(&self, records: &[MetricRow]) -> StorageResult<()> {
        // 同 step 重写 = 覆盖(last-write-wins,TB/W&B 同款):resume 续训重跑
        // step N 时新值覆盖旧值,而非追加重复行。依赖 run_migrations 建的
        // idx_metrics_unique(run_id,key,context,step)。
        let mut tx = self.pool.begin().await?;
        for rec in records {
            sqlx::query(
                "INSERT INTO metrics (run_id, step, wall_time, key, context, value)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT (run_id, key, context, step)
                 DO UPDATE SET value = excluded.value, wall_time = excluded.wall_time",
            )
            .bind(&rec.run_id)
            .bind(rec.step)
            .bind(rec.wall_time)
            .bind(&rec.key)
            .bind(&rec.context)
            .bind(rec.value)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn query_metrics(&self, q: &MetricQuery) -> StorageResult<Vec<MetricRow>> {
        // 两段式采样:
        //   ① bounds: 按 (run_id, [key], [context]) 走 idx_metrics_unique 覆盖索引聚合 MIN/MAX/COUNT
        //   ② 每分区按需过滤 after_step(干净的 `step > ?` 走索引,不再用 `OR key LIKE 'system/%'` 破坏索引)
        //      - 普通指标 / 单 key 精确查询:若 MAX(step) <= after_step 直接跳过该分区不查库
        //      - 全 run 轮询下的系统指标(system/*):保留独立 hw_step 全量可见语义
        let max_points = q.max_points.unwrap_or(100_000) as i64;
        let mut bb = sqlx::QueryBuilder::new(
            "SELECT key, context, MIN(step), MAX(step), COUNT(*) FROM metrics WHERE 1=1",
        );
        if let Some(v) = &q.run_id {
            bb.push(" AND run_id = ");
            bb.push_bind(v.as_str());
        }
        if let Some(v) = &q.key {
            bb.push(" AND key = ");
            bb.push_bind(v.as_str());
        }
        if let Some(v) = &q.context {
            bb.push(" AND context = ");
            bb.push_bind(v.as_str());
        }
        bb.push(" GROUP BY key, context");
        let bounds = bb.build().fetch_all(&self.pool).await?;

        let mut out: Vec<MetricRow> = Vec::with_capacity(bounds.len() * 64);
        for b in bounds {
            let key: String = b.get(0);
            let context: String = b.get(1);
            let mn: i64 = b.get(2);
            let mx: i64 = b.get(3);
            let count: i64 = b.get(4);
            let is_sys = key.starts_with("system/") || context.starts_with("system/");
            let apply_after = q.after_step.filter(|_| !is_sys || q.key.is_some());

            if let Some(after) = apply_after {
                if mx <= after {
                    continue;
                }
            }

            let (eff_mn, stride) = if let Some(after) = apply_after {
                if count <= max_points {
                    (mn, 1)
                } else {
                    let mut cb = sqlx::QueryBuilder::new(
                        "SELECT MIN(step), COUNT(*) FROM metrics WHERE 1=1",
                    );
                    if let Some(v) = &q.run_id {
                        cb.push(" AND run_id = ");
                        cb.push_bind(v.as_str());
                    }
                    cb.push(" AND key = ");
                    cb.push_bind(key.as_str());
                    cb.push(" AND context = ");
                    cb.push_bind(context.as_str());
                    cb.push(" AND step > ");
                    cb.push_bind(after);
                    let r = cb.build().fetch_one(&self.pool).await?;
                    let c: i64 = r.get(1);
                    if c == 0 {
                        continue;
                    }
                    let m: i64 = r.get(0);
                    let s = if c <= max_points {
                        1
                    } else {
                        (c + max_points - 1) / max_points
                    };
                    (m, s)
                }
            } else {
                let s = if count <= max_points {
                    1
                } else {
                    (count + max_points - 1) / max_points
                };
                (mn, s)
            };

            let mut sb = sqlx::QueryBuilder::new(
                "SELECT run_id, step, wall_time, key, context, value FROM metrics WHERE 1=1",
            );
            if let Some(v) = &q.run_id {
                sb.push(" AND run_id = ");
                sb.push_bind(v.as_str());
            }
            sb.push(" AND key = ");
            sb.push_bind(key.as_str());
            sb.push(" AND context = ");
            sb.push_bind(context.as_str());
            if let Some(after) = apply_after {
                sb.push(" AND step > ");
                sb.push_bind(after);
            }
            if stride > 1 {
                sb.push(" AND ((step - ");
                sb.push_bind(eff_mn);
                sb.push(") % ");
                sb.push_bind(stride);
                sb.push(" = 0 OR step = ");
                sb.push_bind(mx);
                sb.push(")");
            }
            sb.push(" ORDER BY step ASC");
            let rows = sb.build().fetch_all(&self.pool).await?;
            out.extend(rows.iter().map(|r| MetricRow {
                run_id: r.get("run_id"),
                step: r.get("step"),
                wall_time: r.get("wall_time"),
                key: r.get("key"),
                context: r.get("context"),
                value: r.get("value"),
            }));
        }
        // 与旧 SQL 的 ORDER BY step ASC 对齐(跨分区交错序,同 step 跨 key 本就不确定)
        out.sort_by_key(|r| r.step);
        Ok(out)
    }

    async fn get_max_step(&self, run_id: &str) -> StorageResult<Option<i64>> {
        // 无行 → NULL → None；有行但 MAX=0 → Some(0)。
        // ⚠️ 不能写 COALESCE(MAX(step),0)+filter(>0):那会把"只有 step 0 的 run"
        // 误判为不存在,resume 协商(Tracker._probe_last_step / last_step 端点)随之误判。
        let row: Option<(Option<i64>,)> =
            sqlx::query_as("SELECT MAX(step) FROM metrics WHERE run_id = ?")
                .bind(run_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|r| r.0))
    }

    async fn delete_metrics_for_run(&self, run_id: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM metrics WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn truncate_after_step(&self, run_id: &str, keep_step: i64) -> StorageResult<()> {
        // 1) 删除 6 张时序表中 step > keep_step 的行(与 delete_run 涉及的带 step 表一致)
        for table in [
            "metrics",
            "histograms",
            "texts",
            "figures",
            "tables",
            "media",
        ] {
            sqlx::query(&format!(
                "DELETE FROM {table} WHERE run_id = ? AND step > ?"
            ))
            .bind(run_id)
            .bind(keep_step)
            .execute(&self.pool)
            .await?;
        }

        // 2) 清掉已无保留数据的 (key, context) summary 行(手工 user_val 随行删除;
        //    仍有数据的行由 upsert 的 COALESCE 保留 user_val)
        sqlx::query(
            "DELETE FROM run_summary WHERE run_id = ?
             AND NOT EXISTS (
                 SELECT 1 FROM metrics m
                 WHERE m.run_id = run_summary.run_id
                   AND m.key = run_summary.key
                   AND m.context = run_summary.context)",
        )
        .bind(run_id)
        .execute(&self.pool)
        .await?;

        // 3) 截断后全量读保留行(重算 summary 用;truncate 是低频运维操作)
        let rows: Vec<(i64, f64, String, String, f64)> = sqlx::query_as(
            "SELECT step, wall_time, key, context, value FROM metrics WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;

        // 4) 重算 run_summary(last/best/min/max 只反映保留区间)
        if rows.is_empty() {
            sqlx::query("DELETE FROM run_summary WHERE run_id = ?")
                .bind(run_id)
                .execute(&self.pool)
                .await?;
        } else {
            let config = self
                .get_run(run_id)
                .await?
                .map(|r| r.config)
                .unwrap_or_else(|| serde_json::json!({}));
            let metric_rows: Vec<MetricRow> = rows
                .into_iter()
                .map(|(step, wall_time, key, context, value)| MetricRow {
                    run_id: run_id.to_string(),
                    step,
                    wall_time,
                    key,
                    context,
                    value,
                })
                .collect();
            let sums = super::summarize_rows_for_run(run_id, &config, &metric_rows);
            self.upsert_summary(&sums).await?;
        }
        Ok(())
    }

    async fn insert_histograms(&self, records: &[HistogramRow]) -> StorageResult<()> {
        let mut tx = self.pool.begin().await?;
        for rec in records {
            let limits_json = serde_json::to_string(&rec.bucket_limits).unwrap_or_default();
            let counts_json = serde_json::to_string(&rec.bucket_counts).unwrap_or_default();
            sqlx::query(
                "INSERT INTO histograms (run_id, step, wall_time, key, context,
                 bucket_limits, bucket_counts, min, max, num, sum, sum_squares)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&rec.run_id)
            .bind(rec.step)
            .bind(rec.wall_time)
            .bind(&rec.key)
            .bind(&rec.context)
            .bind(&limits_json)
            .bind(&counts_json)
            .bind(rec.min)
            .bind(rec.max)
            .bind(rec.num)
            .bind(rec.sum)
            .bind(rec.sum_squares)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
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
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT run_id, step, wall_time, key, context,
                    bucket_limits, bucket_counts, min, max, num, sum, sum_squares
             FROM histograms
             WHERE run_id = ",
        );
        qb.push_bind(run_id);
        if let Some(k) = key {
            qb.push(" AND key = ");
            qb.push_bind(k);
        }
        if let Some(c) = context {
            qb.push(" AND context = ");
            qb.push_bind(c);
        }
        if let Some(after) = after_step {
            qb.push(" AND step > ");
            qb.push_bind(after);
        }
        qb.push(" ORDER BY step ASC");
        let rows = qb.build().fetch_all(&self.pool).await?;

        Ok(rows
            .iter()
            .map(|r| HistogramRow {
                run_id: r.get("run_id"),
                step: r.get("step"),
                wall_time: r.get("wall_time"),
                key: r.get("key"),
                context: r.get("context"),
                bucket_limits: serde_json::from_str(r.get::<&str, _>("bucket_limits"))
                    .unwrap_or_default(),
                bucket_counts: serde_json::from_str(r.get::<&str, _>("bucket_counts"))
                    .unwrap_or_default(),
                min: r.get("min"),
                max: r.get("max"),
                num: r.get("num"),
                sum: r.get("sum"),
                sum_squares: r.get("sum_squares"),
            })
            .collect())
    }

    async fn delete_histograms_for_run(&self, run_id: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM histograms WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_run(&self, run_id: &str) -> StorageResult<()> {
        // Delete related data first
        sqlx::query("DELETE FROM metrics WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM histograms WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM texts WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM figures WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM tables WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM media WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM run_summary WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM run_dashboards WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM danmaku_messages WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM runs WHERE run_id = ?")
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_runs_by_project(&self, project: &str) -> StorageResult<usize> {
        let runs = self
            .list_runs(&RunFilter {
                project: Some(project.into()),
                ..Default::default()
            })
            .await?;
        let running = runs.iter().filter(|r| r.state == "running").count();
        if running > 0 {
            return Err(StorageError::InvalidOperation(format!(
                "project has {} running run(s)",
                running
            )));
        }
        let ids: Vec<String> = runs.into_iter().map(|r| r.run_id).collect();
        let count = ids.len();
        for id in &ids {
            self.delete_run(id).await?;
        }
        sqlx::query("DELETE FROM reports WHERE project = ?")
            .bind(project)
            .execute(&self.pool)
            .await?;
        Ok(count)
    }

    async fn upsert_run(&self, run: &RunMeta) -> StorageResult<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO runs (run_id, project, group_name, name, state, config, env,
                               git_commit, sweep_id, created_at, heartbeat_at, tags, owner_id)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(run_id) DO UPDATE SET
                 state = excluded.state,
                 heartbeat_at = excluded.heartbeat_at",
        )
        .bind(&run.run_id)
        .bind(&run.project)
        .bind(&run.group_name)
        .bind(&run.name)
        .bind(&run.state)
        .bind(serde_json::to_string(&run.config).unwrap_or_default())
        .bind(serde_json::to_string(&run.env).unwrap_or_default())
        .bind(&run.git_commit)
        .bind(&run.sweep_id)
        .bind(run.created_at)
        .bind(run.heartbeat_at)
        .bind(serde_json::to_string(&run.tags).unwrap_or_default())
        .bind(run.owner_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    async fn list_runs(&self, filter: &RunFilter) -> StorageResult<Vec<RunMeta>> {
        // tags 过滤动态追加 EXISTS 子句(sqlite 编号占位符按 bind 序对应,与出现顺序无关)
        let mut sql = String::from(
            "SELECT run_id, project, group_name, name, state, config, env,
                    git_commit, sweep_id, created_at, heartbeat_at, tags, owner_id
             FROM runs
             WHERE (?1 IS NULL OR project = ?1)
               AND (?2 IS NULL OR state = ?2)
               AND (?3 IS NULL OR runs.owner_id = ?3)
               AND (?4 IS NULL OR sweep_id = ?4)",
        );
        let tags_n = filter.tags.as_ref().map_or(0, |t| t.len());
        for i in 0..tags_n {
            sql.push_str(&format!(
                "\n               AND EXISTS (SELECT 1 FROM json_each(runs.tags) je WHERE je.value = ?{})",
                7 + i
            ));
        }
        sql.push_str("\n             ORDER BY created_at DESC\n             LIMIT ?5 OFFSET ?6");
        let mut q = sqlx::query(&sql)
            .bind(&filter.project)
            .bind(&filter.state)
            .bind(filter.owner_id)
            .bind(&filter.sweep_id)
            .bind(filter.limit.unwrap_or(100))
            .bind(filter.offset.unwrap_or(0));
        if let Some(ref tags) = filter.tags {
            for t in tags {
                q = q.bind(t);
            }
        }
        let rows = q.fetch_all(&self.pool).await?;

        Ok(rows
            .iter()
            .map(|r| RunMeta {
                run_id: r.get("run_id"),
                project: r.get("project"),
                group_name: r.get("group_name"),
                name: r.get("name"),
                state: r.get("state"),
                config: serde_json::from_str(r.get::<&str, _>("config")).unwrap_or_default(),
                env: serde_json::from_str(r.get::<&str, _>("env")).unwrap_or_default(),
                git_commit: r.get("git_commit"),
                sweep_id: r.get("sweep_id"),
                created_at: r.get("created_at"),
                heartbeat_at: r.get("heartbeat_at"),
                tags: r
                    .get::<Option<&str>, _>("tags")
                    .and_then(|s| serde_json::from_str(s).ok()),
                owner_id: r.get::<Option<i64>, _>("owner_id"),
            })
            .collect())
    }

    async fn count_runs(&self, filter: &RunFilter) -> StorageResult<u64> {
        let mut sql = String::from(
            "SELECT COUNT(*) FROM runs
             WHERE (?1 IS NULL OR project = ?1)
               AND (?2 IS NULL OR state = ?2)
               AND (?3 IS NULL OR runs.owner_id = ?3)
               AND (?4 IS NULL OR sweep_id = ?4)",
        );
        let tags_n = filter.tags.as_ref().map_or(0, |t| t.len());
        for i in 0..tags_n {
            sql.push_str(&format!(
                "\n               AND EXISTS (SELECT 1 FROM json_each(runs.tags) je WHERE je.value = ?{})",
                5 + i
            ));
        }
        let mut q = sqlx::query(&sql)
            .bind(&filter.project)
            .bind(&filter.state)
            .bind(filter.owner_id)
            .bind(&filter.sweep_id);
        if let Some(ref tags) = filter.tags {
            for t in tags {
                q = q.bind(t);
            }
        }
        let row = q.fetch_one(&self.pool).await?;
        Ok(row.get::<i64, _>("COUNT(*)") as u64)
    }

    async fn get_run(&self, run_id: &str) -> StorageResult<Option<RunMeta>> {
        let row = sqlx::query(
            "SELECT run_id, project, group_name, name, state, config, env,
                    git_commit, sweep_id, created_at, heartbeat_at, tags, owner_id
             FROM runs WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| RunMeta {
            run_id: r.get("run_id"),
            project: r.get("project"),
            group_name: r.get("group_name"),
            name: r.get("name"),
            state: r.get("state"),
            config: serde_json::from_str(r.get::<&str, _>("config")).unwrap_or_default(),
            env: serde_json::from_str(r.get::<&str, _>("env")).unwrap_or_default(),
            git_commit: r.get("git_commit"),
            sweep_id: r.get("sweep_id"),
            created_at: r.get("created_at"),
            heartbeat_at: r.get("heartbeat_at"),
            tags: r
                .get::<Option<&str>, _>("tags")
                .and_then(|s| serde_json::from_str(s).ok()),
            owner_id: r.get::<Option<i64>, _>("owner_id"),
        }))
    }

    async fn get_runs_states(&self, run_ids: &[String]) -> StorageResult<HashMap<String, String>> {
        if run_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut qb = sqlx::QueryBuilder::new("SELECT run_id, state FROM runs WHERE run_id IN (");
        {
            let mut sep = qb.separated(", ");
            for rid in run_ids {
                sep.push_bind(rid.as_str());
            }
        }
        qb.push(")");
        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut out = HashMap::with_capacity(rows.len());
        for r in rows {
            out.insert(r.get::<String, _>(0), r.get::<String, _>(1));
        }
        Ok(out)
    }

    async fn get_run_tab_counts(&self, run_id: &str) -> StorageResult<RunTabCounts> {
        let row = sqlx::query(
            "SELECT
                EXISTS(SELECT 1 FROM metrics WHERE run_id = ?1),
                EXISTS(SELECT 1 FROM histograms WHERE run_id = ?1),
                EXISTS(SELECT 1 FROM texts WHERE run_id = ?1),
                EXISTS(SELECT 1 FROM tables WHERE run_id = ?1),
                EXISTS(SELECT 1 FROM media WHERE run_id = ?1),
                (SELECT COUNT(*) FROM run_dashboards WHERE run_id = ?1)",
        )
        .bind(run_id)
        .fetch_one(&self.pool)
        .await?;

        let kind_rows = sqlx::query(
            "SELECT DISTINCT kind FROM figures WHERE run_id = ?1 ORDER BY kind ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(RunTabCounts {
            metrics: row.get::<i64, _>(0) > 0,
            histograms: row.get::<i64, _>(1) > 0,
            texts: row.get::<i64, _>(2) > 0,
            tables: row.get::<i64, _>(3) > 0,
            media: row.get::<i64, _>(4) > 0,
            figure_kinds: kind_rows.into_iter().map(|r| r.get::<String, _>(0)).collect(),
            dashboards: row.get::<i64, _>(5) as u64,
        })
    }

    async fn heartbeat(&self, run_id: &str, ts: f64) -> StorageResult<()> {
        let n = sqlx::query("UPDATE runs SET heartbeat_at = ? WHERE run_id = ?")
            .bind(ts)
            .bind(run_id)
            .execute(&self.pool)
            .await?
            .rows_affected();

        if n == 0 {
            return Err(StorageError::NotFound(run_id.into()));
        }
        Ok(())
    }

    async fn set_run_tags(&self, run_id: &str, tags: &[String]) -> StorageResult<()> {
        sqlx::query("UPDATE runs SET tags = ? WHERE run_id = ?")
            .bind(serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into()))
            .bind(run_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_tags(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
    ) -> StorageResult<Vec<(String, u64)>> {
        // json_each 对 'null'/'[]' 各返回 0/0 个元素;value IS NOT NULL 防御 JSON null 标量
        let rows = sqlx::query(
            "SELECT je.value AS tag, COUNT(*) AS cnt
             FROM runs, json_each(runs.tags) AS je
             WHERE (?1 IS NULL OR project = ?1)
               AND (?2 IS NULL OR runs.owner_id = ?2)
               AND je.value IS NOT NULL
             GROUP BY je.value
             ORDER BY cnt DESC, tag ASC",
        )
        .bind(project)
        .bind(owner_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get::<String, _>("tag"), r.get::<i64, _>("cnt") as u64))
            .collect())
    }

    async fn upsert_summary(&self, summaries: &[SummaryRow]) -> StorageResult<()> {
        for s in summaries {
            sqlx::query(
                "INSERT INTO run_summary (run_id, key, context, last, best, best_step,
                                           min_val, max_val, user_val)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(run_id, key, context) DO UPDATE SET
                     last = COALESCE(excluded.last, run_summary.last),
                     best = COALESCE(excluded.best, run_summary.best),
                     best_step = COALESCE(excluded.best_step, run_summary.best_step),
                     min_val = COALESCE(excluded.min_val, run_summary.min_val),
                     max_val = COALESCE(excluded.max_val, run_summary.max_val),
                     user_val = COALESCE(excluded.user_val, run_summary.user_val)",
            )
            .bind(&s.run_id)
            .bind(&s.key)
            .bind(&s.context)
            .bind(s.last)
            .bind(s.best)
            .bind(s.best_step)
            .bind(s.min_val)
            .bind(s.max_val)
            .bind(s.user_val)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    async fn get_summary(&self, run_ids: &[String]) -> StorageResult<Vec<SummaryRow>> {
        if run_ids.is_empty() {
            return Ok(vec![]);
        }
        let placeholders = run_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let query = format!(
            "SELECT run_id, key, context, last, best, best_step, min_val, max_val, user_val
             FROM run_summary WHERE run_id IN ({})",
            placeholders
        );
        let mut q = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                Option<f64>,
                Option<f64>,
                Option<i64>,
                Option<f64>,
                Option<f64>,
                Option<f64>,
            ),
        >(&query);
        for id in run_ids {
            q = q.bind(id);
        }
        let rows = q.fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(
                |(run_id, key, context, last, best, best_step, min_val, max_val, user_val)| {
                    SummaryRow {
                        run_id: run_id.clone(),
                        key: key.clone(),
                        context: context.clone(),
                        last: *last,
                        best: *best,
                        best_step: *best_step,
                        min_val: *min_val,
                        max_val: *max_val,
                        user_val: *user_val,
                    }
                },
            )
            .collect())
    }

    async fn insert_texts(&self, texts: &[TextRow]) -> StorageResult<()> {
        for t in texts {
            sqlx::query(
                "INSERT OR REPLACE INTO texts (run_id, step, name, body) VALUES (?, ?, ?, ?)",
            )
            .bind(&t.run_id)
            .bind(t.step)
            .bind(&t.name)
            .bind(&t.body)
            .execute(&self.pool)
            .await?;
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
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT run_id, step, name, body FROM texts WHERE run_id = ",
        );
        qb.push_bind(run_id);
        if !name.is_empty() {
            qb.push(" AND name = ");
            qb.push_bind(name);
        }
        if let Some(after) = after_step {
            qb.push(" AND step > ");
            qb.push_bind(after);
        }
        qb.push(" ORDER BY step ASC");
        if let Some(lim) = limit {
            qb.push(" LIMIT ");
            qb.push_bind(lim as i64);
        }
        let rows = qb.build().fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| TextRow {
                run_id: r.get(0),
                step: r.get(1),
                name: r.get(2),
                body: r.get(3),
            })
            .collect())
    }

    async fn insert_figure(&self, fig: &FigureRow) -> StorageResult<()> {
        sqlx::query("INSERT INTO figures (run_id, step, name, kind, body) VALUES (?, ?, ?, ?, ?)")
            .bind(&fig.run_id)
            .bind(fig.step)
            .bind(&fig.name)
            .bind(&fig.kind)
            .bind(&fig.body)
            .execute(&self.pool)
            .await?;
        Ok(())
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
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT run_id, step, name, kind, body FROM figures WHERE run_id = ",
        );
        qb.push_bind(run_id);
        if let Some(n) = name {
            qb.push(" AND name = ");
            qb.push_bind(n);
        }
        if let Some(ks) = kinds {
            qb.push(" AND kind IN (");
            let mut sep = qb.separated(", ");
            for k in ks {
                sep.push_bind(k.as_str());
            }
            qb.push(")");
        }
        if let Some(after) = after_step {
            qb.push(" AND step > ");
            qb.push_bind(after);
        }
        qb.push(" ORDER BY step ASC");
        let rows = qb.build().fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| FigureRow {
                run_id: r.get(0),
                step: r.get(1),
                name: r.get(2),
                kind: r.get(3),
                body: r.get(4),
            })
            .collect())
    }

    async fn insert_user(&self, u: &UserRow) -> StorageResult<i64> {
        let r = sqlx::query(
            "INSERT INTO trailer_users (username, password, role, created_at, theme) VALUES (?, ?, ?, ?, ?)"
        )
        .bind(&u.username).bind(&u.password).bind(&u.role).bind(u.created_at).bind(&u.theme)
        .execute(&self.pool).await?;
        Ok(r.last_insert_rowid())
    }

    async fn get_user_by_username(&self, username: &str) -> StorageResult<Option<UserRow>> {
        let rows = sqlx::query("SELECT id, username, password, role, created_at, theme FROM trailer_users WHERE username = ?")
            .bind(username).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| UserRow {
                id: Some(r.get("id")),
                username: r.get("username"),
                password: r.get("password"),
                role: r.get("role"),
                created_at: r.get("created_at"),
                theme: r.get("theme"),
            })
            .next())
    }

    async fn get_user_by_id(&self, id: i64) -> StorageResult<Option<UserRow>> {
        let rows = sqlx::query("SELECT id, username, password, role, created_at, theme FROM trailer_users WHERE id = ?")
            .bind(id).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| UserRow {
                id: Some(r.get("id")),
                username: r.get("username"),
                password: r.get("password"),
                role: r.get("role"),
                created_at: r.get("created_at"),
                theme: r.get("theme"),
            })
            .next())
    }

    async fn list_users(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<UserRow>> {
        let rows = sqlx::query(
            "SELECT id, username, password, role, created_at, theme FROM trailer_users ORDER BY id LIMIT ? OFFSET ?"
        )
        .bind(limit.unwrap_or(100)).bind(offset.unwrap_or(0))
        .fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| UserRow {
                id: Some(r.get("id")),
                username: r.get("username"),
                password: r.get("password"),
                role: r.get("role"),
                created_at: r.get("created_at"),
                theme: r.get("theme"),
            })
            .collect())
    }

    async fn count_users(&self) -> StorageResult<u64> {
        let row = sqlx::query("SELECT COUNT(*) FROM trailer_users")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.get::<i64, _>("COUNT(*)") as u64)
    }

    async fn get_user_theme(&self, user_id: i64) -> StorageResult<String> {
        let rows = sqlx::query("SELECT theme FROM trailer_users WHERE id = ?")
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .first()
            .map(|r| r.get::<String, _>("theme"))
            .unwrap_or_else(|| "{}".into()))
    }

    async fn update_user_theme(&self, user_id: i64, theme_json: &str) -> StorageResult<()> {
        sqlx::query("UPDATE trailer_users SET theme = ? WHERE id = ?")
            .bind(theme_json)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn update_user_role(&self, id: i64, role: &str) -> StorageResult<()> {
        sqlx::query("UPDATE trailer_users SET role = ? WHERE id = ?")
            .bind(role)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn update_user_password(&self, id: i64, password: &str) -> StorageResult<()> {
        sqlx::query("UPDATE trailer_users SET password = ? WHERE id = ?")
            .bind(password)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_user(&self, id: i64) -> StorageResult<()> {
        sqlx::query("DELETE FROM trailer_users WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn insert_report(&self, r: &ReportRow) -> StorageResult<String> {
        let id = format!("report_{:x}", rand::random::<u64>());
        sqlx::query(
            "INSERT INTO reports (id, owner_id, project, title, body, created_at) VALUES (?, ?, ?, ?, ?, ?)"
        )
        .bind(&id).bind(r.owner_id).bind(&r.project).bind(&r.title).bind(&r.body).bind(r.created_at)
        .execute(&self.pool).await?;
        Ok(id)
    }

    async fn update_report(&self, id: &str, title: &str, body: &str) -> StorageResult<()> {
        sqlx::query("UPDATE reports SET title = ?, body = ? WHERE id = ?")
            .bind(title)
            .bind(body)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_report(&self, id: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM reports WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_reports(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ReportRow>> {
        let rows = sqlx::query(
            "SELECT id, owner_id, project, title, body, created_at FROM reports
             WHERE (?1 IS NULL OR project = ?1)
               AND (?2 IS NULL OR owner_id = ?2)
             ORDER BY created_at DESC LIMIT ?3 OFFSET ?4",
        )
        .bind(project)
        .bind(owner_id)
        .bind(limit.unwrap_or(100))
        .bind(offset.unwrap_or(0))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ReportRow {
                id: Some(r.get("id")),
                owner_id: r.get("owner_id"),
                project: r.get("project"),
                title: r.get("title"),
                body: r.get("body"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    async fn count_reports(
        &self,
        project: Option<&str>,
        owner_id: Option<i64>,
    ) -> StorageResult<u64> {
        let row = sqlx::query(
            "SELECT COUNT(*) FROM reports WHERE (?1 IS NULL OR project = ?1) AND (?2 IS NULL OR owner_id = ?2)",
        )
        .bind(project)
        .bind(owner_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get::<i64, _>("COUNT(*)") as u64)
    }

    async fn get_report(&self, id: &str) -> StorageResult<Option<ReportRow>> {
        let rows = sqlx::query(
            "SELECT id, owner_id, project, title, body, created_at FROM reports WHERE id = ?",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ReportRow {
                id: Some(r.get("id")),
                owner_id: r.get("owner_id"),
                project: r.get("project"),
                title: r.get("title"),
                body: r.get("body"),
                created_at: r.get("created_at"),
            })
            .next())
    }

    // ── Explores ──
    async fn insert_explore(&self, e: &ExploreRow) -> StorageResult<String> {
        let id = format!("explore_{:x}", rand::random::<u64>());
        sqlx::query(
            "INSERT INTO explores (id, owner_id, project, title, description, run_ids, config, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )
        .bind(&id).bind(e.owner_id).bind(&e.project).bind(&e.title).bind(&e.description)
        .bind(&e.run_ids).bind(&e.config)
        .bind(e.created_at).bind(e.updated_at)
        .execute(&self.pool).await?;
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
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        sqlx::query(
            "UPDATE explores SET title = ?, description = ?, run_ids = ?, config = ?, updated_at = ? WHERE id = ?"
        )
        .bind(title).bind(description).bind(run_ids).bind(config).bind(now).bind(id)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn delete_explore(&self, id: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM explores WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_explores(
        &self,
        owner_id: i64,
        project: Option<&str>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ExploreRow>> {
        // owner_id = 0 表示不过滤(admin 看全部)
        let rows = sqlx::query(
            "SELECT id, owner_id, project, title, description, run_ids, config, created_at, updated_at
             FROM explores
             WHERE (?1 = 0 OR owner_id = ?1)
               AND (?2 IS NULL OR project = ?2)
             ORDER BY updated_at DESC LIMIT ?3 OFFSET ?4"
        )
        .bind(owner_id).bind(project).bind(limit.unwrap_or(100)).bind(offset.unwrap_or(0))
        .fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| ExploreRow {
                id: Some(r.get("id")),
                owner_id: r.get("owner_id"),
                project: r.get("project"),
                title: r.get("title"),
                description: r.get("description"),
                run_ids: r.get("run_ids"),
                config: r.get("config"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
            .collect())
    }

    async fn count_explores(&self, owner_id: i64, project: Option<&str>) -> StorageResult<u64> {
        let row = sqlx::query(
            "SELECT COUNT(*) FROM explores WHERE (?1 = 0 OR owner_id = ?1) AND (?2 IS NULL OR project = ?2)"
        )
        .bind(owner_id).bind(project).fetch_one(&self.pool).await?;
        Ok(row.get::<i64, _>("COUNT(*)") as u64)
    }

    async fn get_explore(&self, id: &str) -> StorageResult<Option<ExploreRow>> {
        let rows = sqlx::query(
            "SELECT id, owner_id, project, title, description, run_ids, config, created_at, updated_at
             FROM explores WHERE id = ?"
        )
        .bind(id).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| ExploreRow {
                id: Some(r.get("id")),
                owner_id: r.get("owner_id"),
                project: r.get("project"),
                title: r.get("title"),
                description: r.get("description"),
                run_ids: r.get("run_ids"),
                config: r.get("config"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
            .next())
    }

    // ── Run dashboards ──
    async fn insert_run_dashboard(&self, d: &RunDashboardRow) -> StorageResult<String> {
        let id = format!("dash_{:x}", rand::random::<u64>());
        sqlx::query(
            "INSERT INTO run_dashboards (id, run_id, title, layout, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&d.run_id)
        .bind(&d.title)
        .bind(&d.layout)
        .bind(d.created_at)
        .bind(d.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    async fn update_run_dashboard(&self, id: &str, title: &str, layout: &str) -> StorageResult<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        sqlx::query("UPDATE run_dashboards SET title = ?, layout = ?, updated_at = ? WHERE id = ?")
            .bind(title)
            .bind(layout)
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_run_dashboard(&self, id: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM run_dashboards WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_run_dashboards(&self, run_id: &str) -> StorageResult<Vec<RunDashboardRow>> {
        let rows = sqlx::query(
            "SELECT id, run_id, title, layout, created_at, updated_at
             FROM run_dashboards WHERE run_id = ? ORDER BY created_at ASC, id ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| RunDashboardRow {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                title: r.get("title"),
                layout: r.get("layout"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
            .collect())
    }

    async fn get_run_dashboard(&self, id: &str) -> StorageResult<Option<RunDashboardRow>> {
        let rows = sqlx::query(
            "SELECT id, run_id, title, layout, created_at, updated_at
             FROM run_dashboards WHERE id = ?",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| RunDashboardRow {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                title: r.get("title"),
                layout: r.get("layout"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
            .next())
    }

    // ── Danmaku ──

    async fn insert_danmaku(&self, msg: &DanmakuMessage) -> StorageResult<i64> {
        let result = sqlx::query(
            "INSERT INTO danmaku_messages (run_id, nickname, content, color, client_id, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&msg.run_id)
        .bind(&msg.nickname)
        .bind(&msg.content)
        .bind(&msg.color)
        .bind(&msg.client_id)
        .bind(msg.created_at)
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
    }

    async fn list_danmaku(
        &self,
        run_id: &str,
        before_id: Option<i64>,
        since_id: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<DanmakuMessage>> {
        // 三种语义统一:DESC 取最新 limit 条,最后反转为升序
        let rows = match (since_id, before_id) {
            (Some(sid), _) => {
                sqlx::query(
                    "SELECT id, run_id, nickname, content, color, client_id, created_at
                     FROM danmaku_messages WHERE run_id = ?1 AND id > ?2
                     ORDER BY id DESC LIMIT ?3",
                )
                .bind(run_id)
                .bind(sid)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            (None, Some(bid)) => {
                sqlx::query(
                    "SELECT id, run_id, nickname, content, color, client_id, created_at
                     FROM danmaku_messages WHERE run_id = ?1 AND id < ?2
                     ORDER BY id DESC LIMIT ?3",
                )
                .bind(run_id)
                .bind(bid)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            (None, None) => {
                sqlx::query(
                    "SELECT id, run_id, nickname, content, color, client_id, created_at
                     FROM danmaku_messages WHERE run_id = ?1
                     ORDER BY id DESC LIMIT ?2",
                )
                .bind(run_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        let mut msgs: Vec<DanmakuMessage> = rows
            .iter()
            .map(|r| DanmakuMessage {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                nickname: r.get("nickname"),
                content: r.get("content"),
                color: r.get("color"),
                client_id: r.get("client_id"),
                created_at: r.get("created_at"),
            })
            .collect();
        msgs.reverse();
        Ok(msgs)
    }

    async fn count_danmaku(&self, run_id: &str) -> StorageResult<u64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM danmaku_messages WHERE run_id = ?")
            .bind(run_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(row.get::<i64, _>("n").max(0) as u64)
    }

    async fn delete_danmaku(&self, run_id: &str, id: i64) -> StorageResult<()> {
        sqlx::query("DELETE FROM danmaku_messages WHERE run_id = ? AND id = ?")
            .bind(run_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn insert_table(&self, t: &TableRow) -> StorageResult<i64> {
        let columns = serde_json::to_string(&t.columns).unwrap_or_default();
        let data = t.data.to_string();
        let result = sqlx::query(
            "INSERT INTO tables (run_id, step, name, columns, data, row_count, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&t.run_id)
        .bind(t.step)
        .bind(&t.name)
        .bind(&columns)
        .bind(&data)
        .bind(t.row_count)
        .bind(t.created_at)
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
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
        let select = if include_data {
            "SELECT id, run_id, step, name, columns, data, row_count, created_at FROM tables WHERE run_id = "
        } else {
            "SELECT id, run_id, step, name, columns, row_count, created_at FROM tables WHERE run_id = "
        };
        let mut qb = sqlx::QueryBuilder::new(select);
        qb.push_bind(run_id);
        if let Some(n) = name {
            qb.push(" AND name = ");
            qb.push_bind(n);
        }
        if let Some(after) = after_step {
            qb.push(" AND step > ");
            qb.push_bind(after);
        }
        qb.push(" ORDER BY step ASC");
        let rows = qb.build().fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| TableRow {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                step: r.get("step"),
                name: r.get("name"),
                columns: serde_json::from_str(r.get::<&str, _>("columns")).unwrap_or_default(),
                data: if include_data {
                    serde_json::from_str(r.get::<&str, _>("data"))
                        .unwrap_or(serde_json::Value::Null)
                } else {
                    serde_json::Value::Array(Vec::new())
                },
                row_count: r.get("row_count"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    async fn get_table_by_id(&self, id: i64) -> StorageResult<Option<TableRow>> {
        let rows = sqlx::query(
            "SELECT id, run_id, step, name, columns, data, row_count, created_at FROM tables WHERE id = ?"
        ).bind(id).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| TableRow {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                step: r.get("step"),
                name: r.get("name"),
                columns: serde_json::from_str(r.get::<&str, _>("columns")).unwrap_or_default(),
                data: serde_json::from_str(r.get::<&str, _>("data"))
                    .unwrap_or(serde_json::Value::Null),
                row_count: r.get("row_count"),
                created_at: r.get("created_at"),
            })
            .next())
    }

    async fn insert_media(&self, m: &MediaRow) -> StorageResult<i64> {
        let result = sqlx::query(
            "INSERT INTO media (run_id, step, name, kind, ext, hash, file_path, size, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&m.run_id)
        .bind(m.step)
        .bind(&m.name)
        .bind(&m.kind)
        .bind(&m.ext)
        .bind(&m.hash)
        .bind(&m.file_path)
        .bind(m.size)
        .bind(m.created_at)
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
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
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT id, run_id, step, name, kind, ext, hash, file_path, size, created_at
             FROM media
             WHERE run_id = ",
        );
        qb.push_bind(run_id);
        if let Some(k) = kind {
            qb.push(" AND kind = ");
            qb.push_bind(k);
        }
        if let Some(after) = after_step {
            qb.push(" AND step > ");
            qb.push_bind(after);
        }
        qb.push(" ORDER BY step ASC");
        let rows = qb.build().fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| MediaRow {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                step: r.get("step"),
                name: r.get("name"),
                kind: r.get("kind"),
                ext: r.get("ext"),
                hash: r.get("hash"),
                file_path: r.get("file_path"),
                size: r.get("size"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    async fn get_media_by_id(&self, id: i64) -> StorageResult<Option<MediaRow>> {
        let rows = sqlx::query(
            "SELECT id, run_id, step, name, kind, ext, hash, file_path, size, created_at
             FROM media WHERE id = ?",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| MediaRow {
                id: Some(r.get("id")),
                run_id: r.get("run_id"),
                step: r.get("step"),
                name: r.get("name"),
                kind: r.get("kind"),
                ext: r.get("ext"),
                hash: r.get("hash"),
                file_path: r.get("file_path"),
                size: r.get("size"),
                created_at: r.get("created_at"),
            })
            .next())
    }

    async fn insert_artifact(&self, _meta: &ArtifactMeta) -> StorageResult<()> {
        // Stub — full implementation in M1
        Ok(())
    }

    async fn create_share(
        &self,
        token: &str,
        resource_type: &str,
        resource_id: &str,
        expires_at: Option<f64>,
    ) -> StorageResult<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        sqlx::query("INSERT INTO shares (token, resource_type, resource_id, created_at, expires_at) VALUES (?, ?, ?, ?, ?)")
            .bind(token).bind(resource_type).bind(resource_id).bind(now).bind(expires_at)
            .execute(&self.pool).await?;
        Ok(())
    }

    async fn get_share(&self, token: &str) -> StorageResult<Option<(String, String, Option<f64>)>> {
        let row = sqlx::query_as::<_, (String, String, Option<f64>)>(
            "SELECT resource_type, resource_id, expires_at FROM shares WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn list_shares(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> StorageResult<Vec<ShareInfo>> {
        let rows = sqlx::query(
            "SELECT token, resource_type, resource_id, created_at, expires_at FROM shares ORDER BY created_at DESC LIMIT ?1 OFFSET ?2"
        )
        .bind(limit.unwrap_or(100)).bind(offset.unwrap_or(0))
        .fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| ShareInfo {
                token: r.get("token"),
                resource_type: r.get("resource_type"),
                resource_id: r.get("resource_id"),
                created_at: r.get("created_at"),
                expires_at: r.get("expires_at"),
            })
            .collect())
    }

    async fn count_shares(&self) -> StorageResult<u64> {
        let row = sqlx::query("SELECT COUNT(*) FROM shares")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.get::<i64, _>("COUNT(*)") as u64)
    }

    async fn delete_share(&self, token: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM shares WHERE token = ?")
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn update_share_expiry(&self, token: &str, expires_at: Option<f64>) -> StorageResult<()> {
        sqlx::query("UPDATE shares SET expires_at = ? WHERE token = ?")
            .bind(expires_at)
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_expired_shares(&self) -> StorageResult<usize> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let result =
            sqlx::query("DELETE FROM shares WHERE expires_at IS NOT NULL AND expires_at < ?")
                .bind(now)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() as usize)
    }

    // ── API Tokens ──

    async fn create_api_token(
        &self,
        token: &str,
        user_id: i64,
        name: Option<&str>,
        expires_at: Option<f64>,
    ) -> StorageResult<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        sqlx::query("INSERT INTO api_tokens (token, user_id, name, created_at, expires_at) VALUES (?, ?, ?, ?, ?)")
            .bind(token).bind(user_id).bind(name).bind(now).bind(expires_at)
            .execute(&self.pool).await?;
        Ok(())
    }

    async fn list_api_tokens(&self, user_id: i64) -> StorageResult<Vec<ApiToken>> {
        let rows = sqlx::query(
            "SELECT token, user_id, name, created_at, expires_at FROM api_tokens WHERE user_id = ? ORDER BY created_at DESC"
        ).bind(user_id).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| ApiToken {
                token: r.get("token"),
                user_id: r.get("user_id"),
                name: r.get("name"),
                created_at: r.get("created_at"),
                expires_at: r.get("expires_at"),
            })
            .collect())
    }

    async fn delete_api_token(&self, token: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM api_tokens WHERE token = ?")
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_api_tokens_by_name(&self, name: &str) -> StorageResult<usize> {
        let res = sqlx::query("DELETE FROM api_tokens WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() as usize)
    }

    async fn update_api_token_expiry(
        &self,
        token: &str,
        expires_at: Option<f64>,
    ) -> StorageResult<()> {
        sqlx::query("UPDATE api_tokens SET expires_at = ? WHERE token = ?")
            .bind(expires_at)
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn get_user_by_api_token(&self, token: &str) -> StorageResult<Option<UserRow>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let row = sqlx::query_as::<_, (i64, String, String, String, f64)>(
            "SELECT u.id, u.username, u.password, u.role, u.created_at
             FROM api_tokens t JOIN trailer_users u ON u.id = t.user_id
             WHERE t.token = ? AND (t.expires_at IS NULL OR t.expires_at > ?)",
        )
        .bind(token)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(
            row.map(|(id, username, password, role, created_at)| UserRow {
                id: Some(id),
                username,
                password,
                role,
                created_at,
                theme: "{}".into(),
            }),
        )
    }

    // ── Project Ownership ──

    /// 项目 owner = 该项目下第一个 run 的 owner_id(由 runs 表推导)。
    async fn get_project_owner(&self, project: &str) -> StorageResult<Option<i64>> {
        let row = sqlx::query_as::<_, (i64,)>(
            "SELECT owner_id FROM runs WHERE project = ? AND owner_id IS NOT NULL ORDER BY created_at LIMIT 1"
        ).bind(project).fetch_optional(&self.pool).await?;
        Ok(row.map(|r| r.0))
    }
}
