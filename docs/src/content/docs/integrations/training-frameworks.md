---
title: TRL / verl / AReaL
description: Use trailer as a first-class tracker in TRL (transformers Trainer), verl, and AReaL — with automatic resume handling.
---

Trailer ships adapters for the three most common open-source training frameworks. `pip install trailer` is all you need — every adapter derives a **deterministic run id** from the framework's experiment name, so checkpoint resume **automatically continues the same run** (same behavior as TensorBoard's deterministic logdir), and re-logged steps are overwritten last-write-wins instead of duplicated.

## Resume semantics

Three complementary mechanisms handle broken training runs:

- **Auto resume** — adapters create the Tracker with `Tracker(resume="auto")`: the run id is derived from `(project, name)`. If a run with that identity exists, trailer continues writing into it (state flips back to running, steps continue from the last written step).
- **Dynamic truncation** — the framework cannot tell trailer the checkpoint step at construction time (verl/AReaL construct their logger before/away from checkpoint loading). But the first metric log reveals it: frameworks always pass an explicit `global_step`, and a first step at or below the previously seen last step means "resuming from a checkpoint". At that moment trailer deletes the old rows from that step onward, so the curve stays clean from the restart point — the same result as TensorBoard's overwrite-style logdir, with zero configuration. Steps before the checkpoint are kept; if the truncation call fails, trailer falls back to append semantics (warn, never block training). A resumed run that continues forward (no checkpoint rewind) deletes nothing.
- **Same-step upsert** — the storage layer treats a re-write of `(run, key, context, step)` as an update (last write wins, TensorBoard/W&B style).
- **Restart markers** — on continuation trailer writes a `meta/restart` metric (step = the exact restart step, wall_time = restart time). The UI also draws dashed vertical lines wherever a wall-time regression is visible on a chart (only relevant for legacy append-mode data, which keeps stale rows).

Keep every historical point instead (W&B `resume="allow"`-style append)? Use the explicit run id: `Tracker(resume_from=<run_id>)` never deletes — stale rows stay visible as dashed segments with boundary markers. For precise control of the cut point, `Tracker(resume="auto", from_step=<ckpt_step>)` truncates immediately at construction.

## TRL / transformers Trainer

All TRL trainers (SFT / DPO / GRPO / …) are transformers `Trainer` subclasses, so one callback covers everything. Version-safe (no `report_to` registry patching required):

```python
from trailer.integrations.huggingface import TrailerCallback
from trl import SFTTrainer

trainer = SFTTrainer(..., callbacks=[TrailerCallback()])
trainer.train(resume_from_checkpoint="checkpoint-500")  # auto-continues the same run
```

Run identity: project = `TRAILER_PROJECT` env (default `huggingface`), name = `args.run_name` or the `output_dir` basename. Config captured: `TrainingArguments.to_dict()` + the model config. Only the main process (rank 0) writes.

Optional — make `report_to="trailer"` work (best-effort across transformers versions; fall back to the callback list if it fails):

```python
from trailer.integrations.huggingface import register_report_to
register_report_to()
# TrainingArguments(..., report_to="trailer")
```

Environment: `TRAILER_HOST` / `TRAILER_TOKEN` for remote mode, otherwise data is written to the local `trailer.db`.

## verl

verl's `Tracking` class has no plugin system — register trailer from your training entry script (two lines), then select it in the hydra config:

```python
# in your entry script, before verl initializes Tracking
import trailer.integrations.verl as tv
tv.register()
```

```yaml
# ppo_trainer.yaml / launch args
trainer:
  project_name: verl_examples
  experiment_name: gsm8k
  logger: ["console", "trailer"]
```

verl loads checkpoints *before* creating `Tracking`, so the restored `global_steps` lines up with trailer's auto-resume — restarting with `trainer.resume_mode=auto` continues the same run. The adapter flattens nested config paths to `a/b/c` metrics and records verl's `finish(exit_code)` as a `meta/exit_code` metric.

## AReaL

AReaL's `StatsLogger` is a concrete class (wandb/swanlab/tensorboardX/trackio hard-coded). Enable trailer from your trainer entry script before the first `StatsLogger` is constructed:

```python
import trailer.integrations.areal as tta
tta.enable()
```

Trailer hooks `__init__` / `commit` / `close`: rank-0-only writes, `commit` steps follow AReaL's monotonic `_last_commit_step` (crash-safe), and the deterministic id `{experiment_name}_{trial_name}` mirrors AReaL's own wandb id convention — recovery restarts continue the same run. `__count` companion keys and non-scalar values (e.g. `wandb.Table`) are filtered out.

## Environment variables (all adapters)

| Variable | Meaning |
|---|---|
| `TRAILER_HOST` / `TRAILER_TOKEN` | Remote mode — point at a running trailer-server with an API token |
| `TRAILER_PROJECT` | Override the project name (defaults per adapter) |
| `TRAILER_DB_PATH` | Local SQLite path (default `trailer.db`) |
| `TRAILER_AUTO_COLLECT` | Set `0` to disable hardware sampling in the adapter process |
