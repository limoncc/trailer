# Run 标签（tags）功能方案

> 需求：run 名不可修改，run 一多难以定位——给 run 打标签，支持列表展示、筛选、编辑与批量操作。全程 TDD。

## 一、现状与差距分析

**探索结论（已核实源码）**：tags 数据层**已存在**，无需迁移——

- `RunMeta.tags: Option<Vec<String>>`（`crates/trailer-core/src/domain/mod.rs:55`），自初始提交 dcaaf52 即有；
- 三后端列齐全：SQLite `tags TEXT DEFAULT '[]'`（sqlite.rs:104）、PG `tags JSONB DEFAULT '[]'`（postgres.rs:42）、file 后端随 run.json 序列化；
- `get_run`/`list_runs`（storage 层返回 `Vec<RunMeta>`）已读写 tags；`RunDetailResponse.tags`（单 run 详情）已下发；`copy_run` 已复制 tags。

**缺口**：

1. **无任何写入 API**：`CreateRunRequest` 不收 tags（routes/mod.rs:620，handler 硬编码 `tags: None` :670）；PyO3 `create_run` 同样硬编码（lib.rs:175）；无"修改 run 元数据"端点。
2. **列表不返回**：`RunListItem`（routes/mod.rs:725-737）不含 tags，前端 ExperimentTable 拿不到。
3. **无过滤**：`RunFilter`（domain/mod.rs:77-86）无 tags 字段；expr 引擎只有 6 个标量操作符（Eq/Neq/Gt/Gte/Lt/Lte，expr.rs），无数组语义。
4. **UI 无处显示/编辑**：ExperimentTable 的 `RunItem` 接口无 tags，无任何入口。
5. ⚠️ **upsert_run 不能用来写 tags**：SQL 后端 `ON CONFLICT DO UPDATE` 只更新 state/heartbeat_at（sqlite.rs:746-774）。若把 tags 加进 DO UPDATE，SDK resume 重跑 create_run（恒传 `tags:None`）会静默抹掉已设标签——必须走专用方法。

## 二、核心设计

### 2.1 数据模型与约束

- 沿用列内 JSON 数组（不建规范化 tags 表）。
- 归一化：trim、去空串、去重保序；**区分大小写**；每 run ≤20 个、单个 ≤64 字符（超限 400）。
- 语义：POST body 即最终状态（全量替换）；空数组 = 清除全部。

### 2.2 存储层（trailer-core）

```rust
// Storage trait 新增（仿 heartbeat 语义：run 不存在静默 Ok）
async fn set_run_tags(&self, run_id: &str, tags: &[String]) -> StorageResult<()>;
// 聚合：(tag, count)，count 降序、同名升序；project/owner 过滤
async fn list_tags(&self, project: Option<&str>, owner_id: Option<i64>)
    -> StorageResult<Vec<(String, u64)>>;
```

- `RunFilter` 加 `tags: Option<Vec<String>>`（**AND 语义**：run 须含全部列出 tag）。
- SQLite：list/count SQL 动态追加 `AND EXISTS (SELECT 1 FROM json_each(runs.tags) WHERE value = ?N)`（bundled SQLite ≥3.38 内建 JSON1；`'null'`/NULL 对 json_each 安全返回 0 行）；bind 参数尾追加，注意占位符顺序。
- PG：`EXISTS (SELECT 1 FROM json_array_elements_text(runs.tags) je WHERE je.value = $N)`。
- file：内存 retain。
- **不扩展 upsert_run 的 DO UPDATE**（见 1.5）。

### 2.3 Server API（trailer-server）

| 端点 | 说明 |
|---|---|
| `POST /api/v1/runs/{id}/tags` | body `{"tags": ["a","b"]}`；`require_run_write`（与 archive/copy/resume 同款，share token 只读不可写）→ `normalize_tags` → `set_run_tags` → 200 `{"tags":[...]}` |
| `GET /api/v1/tags?project=X` | authenticate；非 admin 强制 `owner_id=user.id`；返回 `[{tag,count}]`（供筛选下拉） |
| `GET /api/v1/runs` 新参 `tags=a&tags=b` | `ListRunsParams.tags: Vec<String>` → `RunFilter.tags`；SQL 下推 + `count_runs` 同步（X-Total-Count 正确） |
| `POST /api/v1/runs`（建 run） | `CreateRunRequest.tags: Option<Vec<String>>` → 归一化落 RunMeta |

- `RunListItem` 加 `tags`。
- 归一化 helper `normalize_tags` 收敛在 routes/mod.rs 一处；超限返回 400。
- expr 引擎 v1 **不支持** tags 过滤（保持标量语义；结构化 `?tags=` 已覆盖 UI 场景，文档注明）。

### 2.4 SDK（trailer-sdk）

- `Tracker(..., tags: list[str] | None = None)`：构造期归一化；本地模式 PyO3 `create_run(..., tags_json=...)`，远程模式 POST body 仅在非空时带 `tags`（兼容旧 server）。
- `Tracker.set_tags(tags)`：本地 `PyO3 set_run_tags` / 远程 `POST /runs/{id}/tags` 双路径。
- `QueryClient.set_tags(run_id, tags)`：批量脚本场景（HTTP-only）。
- PyO3：`create_run` 加 `tags_json=None` 关键字参数（向后兼容）+ 新增 `set_run_tags(run_id, tags_json)`。

### 2.5 UI（trailer-ui）

- **ExperimentTable**（项目列表页实验表格）：
  - 新 `tags` 列（进 ColumnKey/ALL_COLUMNS/columnConfig DEFAULTS；chips 展示，颜色按 tag 名 hash 自动生成 inline style——避开 Tailwind 动态类名陷阱；点击 chip = 设为筛选）；
  - 工具栏 tag 筛选 `<select>`（仿 state 筛选，选项来自 `GET /api/v1/tags`，选中拼 `&tags=` 并重置分页；`/api/v1/tags` 请求失败静默降级为空选项，兼容旧 server）；
  - kebab 菜单加「Edit tags…」→ 手写 overlay 弹窗 + `TagInput.svelte`；
  - 多选工具栏加批量「Tag (n)」（canWrite）：输入 tag → Add to selected / Remove from selected，逐 run 读-改-写 POST（仿 Archive 的 Promise.all 模式）；
  - 轮询 merge 按 run_id 自然带上 tags。
- **Run 详情页头部**：tags chips + 铅笔编辑（`{#if !shareView}` 内）；share 只读视图展示不隐藏。
- **columnConfig 迁移修复**：`loadColumnConfig` 现在原样返回旧配置——老用户 localStorage 里没有 tags 键，需把 DEFAULTS 缺失列合并进 visible/order/widths，否则永远看不到新列。
- `RunMetaInfo`（utils/runMeta.ts）加 `tags?: string[]`。
- compare/explore/RunPicker/dashboard 不在本批（RunListItem 带 tags 后，后续接入零后端改动）。

### 2.6 已知限制

- expr 过滤不支持 tags（用 `?tags=` 参数）；
- tags 参与排序不支持（列表按 created_at 排序不变）；
- 批量操作为逐 run 请求（与 Archive 同模式，无事务）；
- 旧 server（无 tags 端点）：前端 fetch 失败静默降级，不出错；SDK 远程模式仅非空 tags 才带字段。

## 三、TDD 用例清单

| 层 | 文件 | 用例 |
|---|---|---|
| 契约 | `contract.rs`（三后端共享） | set_run_tags 往返/覆盖/空数组清除/未知 run 静默 Ok；list_tags 聚合 + project/owner 过滤 + 空库；RunFilter.tags 单 tag 命中/不命中/多 tag AND；count_runs 同步 |
| server | routes/mod.rs `#[cfg(test)]` | POST tags 200/401 匿名/403 非 owner/400 超限；归一化（trim/去重/去空）落库；GET /api/v1/tags 聚合 + 非 admin owner 过滤；list `?tags=` 过滤 + X-Total-Count；CreateRunRequest.tags 落库；resume 重跑不抹 tags（upsert 分离动机回归） |
| SDK | `tests/test_tags.py` | Tracker(tags=) 本地建跑落库（tmp sqlite 直查）；远程 POST body 带 tags（fake_urlopen）；set_tags 双路径；QueryClient.set_tags；归一化 |
| 前端 | `tagColor.test.ts` / `columnConfig.test.ts` / `TagInput.test.ts` | hash 稳定同色；旧列配置自动迁出 tags 列；chips 输入/删除/建议/save 事件 |

## 四、里程碑

1. **M0** 本文档。
2. **M1** 存储层：trait + RunFilter + 三后端实现 + 契约测试（GitNexus impact 先行）。
3. **M2** Server API + 测试（⚠️ 新路由同时注册 `router()` 与测试 router）。
4. **M3** PyO3 + SDK + test_tags.py。
5. **M4** 前端纯函数 + TagInput + ExperimentTable + run 页。
6. **M5** E2E（build.py/maturin/pnpm build 后手工全清单）+ 导航指南 4.13 + PR squash。

## 五、验证矩阵

```bash
cargo test --workspace                     # 契约三后端（PG 在跑时加 --features pg --test contract）
uv run pytest trailer-sdk/
cd trailer-ui && pnpm vitest run
cargo clippy --workspace -- -D warnings
```

E2E：SDK 打标多个 run → UI 筛选下拉/点 chip 筛选/Edit tags/批量加删/run 页编辑 → 刷新持久、share 只读、旧 wheel 降级不报错。
