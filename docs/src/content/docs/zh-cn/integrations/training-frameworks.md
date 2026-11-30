---
title: TRL / verl / AReaL
description: 在 TRL（transformers Trainer）、verl、AReaL 中把 trailer 作为一等实验追踪后端,断点续训自动续写同一 run。
---

Trailer 为三个主流开源训练框架内置了适配器。`pip install trailer` 即可使用——每个适配器都用框架自身的实验名派生**确定性 run id**,checkpoint 恢复时**自动续写同一个 run**(与 TensorBoard 确定性 logdir 同款体验),重跑的同 step 数据按 last-write-wins 覆盖而非产生重复行。

## Resume 语义

四套互补机制处理训练中断:

- **自动续训** — 适配器以 `Tracker(resume="auto")` 建模:run id 由 `(project, name)` 派生。若该身份的 run 已存在,trailer 续写同一 run(状态自动回 running,step 从最后写入处继续)。
- **动态截断** — 框架在 logger 构造期拿不到 checkpoint 步(verl/AReaL 的 logger 创建早于/独立于 checkpoint 加载),但**首个指标 log 会暴露它**:框架总是显式传 `global_step`,首个 step ≤ 旧数据末步即判定"从 checkpoint 重跑"。此刻 trailer 删除该步及之后的旧数据,曲线从重启点保持干净——零配置获得 TB 覆盖式 logdir 的效果。checkpoint 之前的数据完整保留;截断失败回落追加语义(warn,不阻塞训练);正常向前续写(无 checkpoint 回退)不删任何数据。
- **同 step 覆盖** — 存储层把对 `(run, key, context, step)` 的重写当作更新(last-write-wins,TB/W&B 同款)。
- **重启标记** — 续写时 trailer 自动写一条 `meta/restart` 指标(step = **精确重启步**,wall_time = 重启时刻);UI 还会在图上检测到 wall_time 倒退处画虚线(仅 legacy 追加语义的数据会有残留段)。

想完整保留历史(W&B `resume="allow"` 同款追加语义)?用显式 run id:`Tracker(resume_from=<run_id>)` 从不删除——残留数据以虚线段 + 边界标记呈现。想精确控制截断点?`Tracker(resume="auto", from_step=<ckpt_step>)` 在构造期立即截断。

## TRL / transformers Trainer

TRL 的所有 Trainer(SFT / DPO / GRPO / …)都是 transformers `Trainer` 子类,一个回调全部覆盖。版本安全(不碰 report_to 注册表):

```python
from trailer.integrations.huggingface import TrailerCallback
from trl import SFTTrainer

trainer = SFTTrainer(..., callbacks=[TrailerCallback()])
trainer.train(resume_from_checkpoint="checkpoint-500")  # 自动续写同一 run
```

run 身份:project 取 `TRAILER_PROJECT` 环境变量(默认 `huggingface`),name 取 `args.run_name` 或 `output_dir` 目录名。记录的超参 = `TrainingArguments.to_dict()` + 模型 config。仅主进程(rank 0)写入。

可选——让 `report_to="trailer"` 生效(尽力适配各版本 transformers,失败时请回退 callbacks 写法):

```python
from trailer.integrations.huggingface import register_report_to
register_report_to()
# TrainingArguments(..., report_to="trailer")
```

环境变量:`TRAILER_HOST` / `TRAILER_TOKEN` 走远程模式,否则写本地 `trailer.db`。

## verl

verl 的 `Tracking` 类没有插件机制——在训练入口脚本注册(两行),然后在 hydra 配置里选择:

```python
# 入口脚本,verl 初始化 Tracking 之前
import trailer.integrations.verl as tv
tv.register()
```

```yaml
# ppo_trainer.yaml / 启动参数
trainer:
  project_name: verl_examples
  experiment_name: gsm8k
  logger: ["console", "trailer"]
```

verl 在 `_load_checkpoint()` **之后**才创建 `Tracking`,恢复的 `global_steps` 与 trailer 的自动续训天然对齐——`trainer.resume_mode=auto` 重启即续写同一 run。适配器会把嵌套 config 展平为 `a/b/c` 指标,并把 verl 的 `finish(exit_code)` 记为 `meta/exit_code` 指标。

## AReaL

AReaL 的 `StatsLogger` 是具体类(wandb/swanlab/tensorboardX/trackio 硬编码)。在训练入口脚本、首个 `StatsLogger` 构造之前启用:

```python
import trailer.integrations.areal as tta
tta.enable()
```

Trailer 包装 `__init__` / `commit` / `close`:rank0 单写者,`commit` 的 step 跟随 AReaL 维护的单调 `_last_commit_step`(崩溃安全),确定性 id `{experiment_name}_{trial_name}` 与 AReaL 自身的 wandb id 惯例一致——recover 重启自动续写同一 run。`__count` 计数伴生键与非标量(如 `wandb.Table`)会被过滤。

## 环境变量(所有适配器通用)

| 变量 | 说明 |
|---|---|
| `TRAILER_HOST` / `TRAILER_TOKEN` | 远程模式——指向运行中的 trailer-server 与 API token |
| `TRAILER_PROJECT` | 覆盖项目名(各适配器默认值不同) |
| `TRAILER_DB_PATH` | 本地 SQLite 路径(默认 `trailer.db`) |
| `TRAILER_AUTO_COLLECT` | 设 `0` 关闭适配器进程的硬件采样 |
