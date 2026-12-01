use pyo3::prelude::*;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use trailer_core::domain::{Envelope, FigureRow, RunMeta, TableRow, TextRow};
use trailer_core::ingest::run_ingestion_writer_with_taps;
use trailer_core::storage::{new_file_storage, new_sqlite_storage};
use trailer_core::system_monitor::HardwareSample;
use trailer_core::taps::SummaryTap;

/// Python-facing Rust tracker. Handles ingestion directly (no HTTP).
///
/// 生命周期:log_batch 仅入队(有界 10_000 批),由后台 writer 任务异步落库;
/// `drain()` 关闭通道并阻塞等待 writer 把存量全部落库,必须在 finish_run 前调用。
/// Drop 兜底执行同一排空,防止进程退出时 Runtime 关闭丢弃未落库批次。
/// 注:每实例独占一个 multi-thread Runtime,属既有架构(资源优化另行)。
/// tx 在 Mutex<Option<_>> 内:关闭通道需要 drop 唯一的 Sender(tokio mpsc 的
/// close 在 Receiver 侧,Sender 无 close);drain 与 blocking_send 互斥——
/// channel 满时 drain 等待在途 send 完成后自然继续,无死锁。
#[pyclass]
struct RustTracker {
    tx: Mutex<Option<mpsc::Sender<Vec<Envelope>>>>,
    writer_handle: Mutex<Option<JoinHandle<()>>>,
    store: Arc<dyn trailer_core::Storage>,
    /// 与 writer 共享的 SummaryTap —— truncate_run_after(截断续训)时
    /// 需要清掉该 run 的内存 accumulator,否则下一批 flush 会用已删区间的旧统计覆盖。
    summary_tap: Arc<SummaryTap>,
    _rt: tokio::runtime::Runtime,
}

#[pymethods]
impl RustTracker {
    #[new]
    #[pyo3(signature = (db_path, storage=None, data_dir=None))]
    fn new(db_path: String, storage: Option<String>, data_dir: Option<String>) -> PyResult<Self> {
        let rt = tokio::runtime::Runtime::new()
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;

        let store = rt
            .block_on(async {
                match storage.as_deref() {
                    // 文件模式：TensorBoard 风格 data/[project]/[run_id]/ 目录树
                    Some("file") => {
                        let root = data_dir.unwrap_or_else(|| "data".to_string());
                        new_file_storage(&root).await
                    }
                    // 默认 / "sqlite"：SQLite 数据库
                    _ => new_sqlite_storage(&db_path).await,
                }
            })
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;

        let (tx, rx) = mpsc::channel::<Vec<Envelope>>(10_000);

        let writer_store = store.clone();
        // Arc 共享:writer 做增量 upsert;truncate_run_after 时 reset 内存状态
        let summary_tap = Arc::new(SummaryTap::new(store.clone()));
        let writer_summary_tap = summary_tap.clone();
        let writer_handle = rt.spawn(async move {
            run_ingestion_writer_with_taps(
                rx,
                writer_store,
                vec![Box::new(writer_summary_tap)],
            )
            .await;
        });

        Ok(RustTracker {
            tx: Mutex::new(Some(tx)),
            writer_handle: Mutex::new(Some(writer_handle)),
            store,
            summary_tap,
            _rt: rt,
        })
    }

    /// Accept msgpack bytes of Vec<Envelope>, push to ingestion channel.
    fn log_batch(&self, batch_bytes: &[u8]) -> PyResult<()> {
        let batch: Vec<Envelope> = rmp_serde::from_slice(batch_bytes)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        let tx = guard.as_ref().ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err(
                "RustTracker is drained (finish() was called); cannot accept new batches",
            )
        })?;
        tx.blocking_send(batch)
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }

    /// Close the ingestion channel and block until the writer has flushed
    /// every queued batch to storage. Idempotent; called by finish().
    fn drain(&self) -> PyResult<()> {
        self.drain_impl()
    }

    /// 截断续训(resume from checkpoint):删除该 run 中 step > keep_step 的全部时序
    /// 数据(metrics/histograms/texts/figures/tables/media)并重算 run_summary,
    /// 同时清掉 writer SummaryTap 的内存 accumulator。返回保留后的 last_step。
    fn truncate_run_after(&self, run_id: String, keep_step: i64) -> PyResult<Option<i64>> {
        self._rt
            .block_on(async {
                self.store.truncate_after_step(&run_id, keep_step).await?;
                self.summary_tap.reset_run(&run_id).await;
                self.store.get_max_step(&run_id).await
            })
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// 该 run 当前最大 step(resume 自动步进用;无数据返回 None)。
    fn get_max_step(&self, run_id: String) -> PyResult<Option<i64>> {
        self._rt
            .block_on(self.store.get_max_step(&run_id))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Update heartbeat timestamp for an active run.
    fn heartbeat(&self, run_id: String) -> PyResult<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        self._rt
            .block_on(self.store.heartbeat(&run_id, now))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }

    /// Update run state to "finished".
    fn finish_run(&self, run_id: String) -> PyResult<()> {
        if let Ok(Some(mut run)) = self._rt.block_on(self.store.get_run(&run_id)) {
            run.state = "finished".into();
            self._rt
                .block_on(self.store.upsert_run(&run))
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        }
        Ok(())
    }

    /// Create a run entry in the runs table.
    #[pyo3(signature = (run_id, project, name, sweep_id=None, config_json=None, owner_id=None, env_json=None, tags_json=None))]
    fn create_run(
        &self,
        run_id: String,
        project: String,
        name: String,
        sweep_id: Option<String>,
        config_json: Option<String>,
        owner_id: Option<i64>,
        env_json: Option<String>,
        tags_json: Option<String>,
    ) -> PyResult<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let config = config_json
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(serde_json::json!({}));
        let env = env_json
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(serde_json::json!({}));
        let tags: Option<Vec<String>> = tags_json
            .and_then(|s| serde_json::from_str(&s).ok())
            .filter(|t: &Vec<String>| !t.is_empty());
        let run = RunMeta {
            run_id,
            project,
            group_name: None,
            name: Some(name),
            state: "running".into(),
            config,
            env,
            git_commit: None,
            sweep_id,
            created_at: now,
            heartbeat_at: Some(now),
            tags,
            owner_id,
        };
        self._rt
            .block_on(self.store.upsert_run(&run))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// 设置 run 的标签(全量替换;tags_json 为 JSON 数组字符串,空数组 = 清除)。
    /// 走存储层专用方法,不经 upsert_run——SQL 后端 upsert 冲突时不更新 tags,
    /// 且 SDK resume 重跑 create_run 恒传 tags:None,不可借此清空。
    fn set_run_tags(&self, run_id: String, tags_json: String) -> PyResult<()> {
        let tags: Vec<String> = serde_json::from_str(&tags_json)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        self._rt
            .block_on(self.store.set_run_tags(&run_id, &tags))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Store a figure directly to storage.
    fn save_figure(
        &self,
        name: String,
        kind: String,
        body: String,
        step: i64,
        run_id: String,
    ) -> PyResult<()> {
        let fig = FigureRow {
            run_id,
            step,
            name,
            kind,
            body,
        };
        self._rt
            .block_on(self.store.insert_figure(&fig))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }

    /// Store a table directly to storage.
    fn save_table(
        &self,
        name: String,
        columns: Vec<String>,
        data_json: String,
        step: i64,
        row_count: i64,
        run_id: String,
    ) -> PyResult<()> {
        let data: serde_json::Value = serde_json::from_str(&data_json)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let table = TableRow {
            id: None,
            run_id,
            step,
            name,
            columns,
            data,
            row_count,
            created_at: now,
        };
        self._rt
            .block_on(self.store.insert_table(&table))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }

    /// Store a text sample directly to storage.
    fn save_text(&self, run_id: String, step: i64, name: String, body: String) -> PyResult<()> {
        let text = TextRow {
            run_id,
            step,
            name,
            body,
        };
        self._rt
            .block_on(self.store.insert_texts(&[text]))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }

    /// Store a media file reference directly to storage.
    fn save_media(
        &self,
        name: String,
        kind: String,
        ext: String,
        file_path: String,
        size: i64,
        step: i64,
        run_id: String,
    ) -> PyResult<()> {
        use trailer_core::domain::MediaRow;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let media = MediaRow {
            id: None,
            run_id,
            step,
            name,
            kind,
            ext,
            hash: String::new(),
            file_path,
            size,
            created_at: now,
        };
        self._rt
            .block_on(self.store.insert_media(&media))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }
}

/// Sample hardware metrics (CPU, memory, GPU) on the current machine.
/// Returns a JSON string — Python side parses it into dicts.
#[pyfunction]
fn sample_hardware() -> PyResult<String> {
    let sample = HardwareSample::collect();
    serde_json::to_string(&sample)
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
}

impl RustTracker {
    /// 关闭发送端并阻塞等待 writer 把 channel 存量全部落库。幂等。
    /// Python 侧经 finish() → drain() 显式调用;Drop 兜底再调一次。
    fn drain_impl(&self) -> PyResult<()> {
        {
            // take 并 drop 唯一的 Sender = 关闭通道:
            // writer 排空存量后 recv()=None 自然退出。二次 drain 时已是 None,幂等。
            let mut guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            drop(guard.take());
        }
        let handle = self
            .writer_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = handle {
            // Python GC/主线程非 runtime worker,此处 block_on 安全;
            // writer 是纯消费者不调用 block_on,无死锁路径。
            self._rt.block_on(handle).map_err(|e| {
                pyo3::exceptions::PyRuntimeError::new_err(format!("ingestion writer panicked: {e}"))
            })?;
        }
        Ok(())
    }
}

impl Drop for RustTracker {
    fn drop(&mut self) {
        // 字段尚未析构,_rt 仍存活;尽力排空(忽略错误),防止 Runtime 关闭丢批
        let _ = self.drain_impl();
    }
}

#[pymodule]
fn trailer(_py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<RustTracker>()?;
    m.add_function(wrap_pyfunction!(sample_hardware, m)?)?;
    Ok(())
}
