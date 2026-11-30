"""transformers / TRL 集成:TrailerCallback + report_to 注册。

TRL 的所有 Trainer 都是 transformers Trainer 子类,日志走 TrainerCallback 链
(WandbCallback 同款接口),因此一个 Callback 同时覆盖 TRL(SFT/DPO/GRPO/…)与
原生 transformers Trainer。

用法一——callbacks 列表(版本安全,推荐):

    from trailer.integrations.huggingface import TrailerCallback
    trainer = Trainer(..., callbacks=[TrailerCallback()])
    # 或 TRL: SFTTrainer(..., callbacks=[TrailerCallback()])

用法二——report_to(需先注册):

    from trailer.integrations.huggingface import register_report_to
    register_report_to()
    args = TrainingArguments(..., report_to="trailer")

断点续训:Trainer(resume_from_checkpoint=...) 恢复 global_step 后本回调以
`Tracker(resume="auto")` 按 (project, name) 派生确定性 run id,自动续写同一
run(零删除,同 step 由存储层 upsert 覆盖)——无需把 run_id 存进 checkpoint。

环境变量:TRAILER_PROJECT(项目名,默认 "huggingface")、TRAILER_HOST/TRAILER_TOKEN
(远程模式,不设则写本地 trailer.db)。
"""

import os

from trailer.config_capture import _safe_serialize

try:
    from transformers import TrainerCallback
except ImportError as _e:  # pragma: no cover - 分支由桩测试覆盖
    raise ImportError(
        "trailer.integrations.huggingface requires transformers: pip install transformers"
    ) from _e

_TRAIN_KEYS = ("loss", "learning_rate", "epoch", "grad_norm", "train_loss")
_TRAIN_PREFIX = "train_"
_EVAL_PREFIX = "eval_"


def rewrite_logs(logs: dict) -> dict:
    """指标 key 改写,对齐 transformers WandbCallback.rewrite_logs:
    loss/learning_rate/epoch 等 → train/*;eval_x → eval/x;train_x → train/x。"""
    out = {}
    for k, v in (logs or {}).items():
        if k.startswith(_EVAL_PREFIX):
            out["eval/" + k[len(_EVAL_PREFIX):]] = v
        elif k.startswith("eval"):
            out[k] = v
        elif k in _TRAIN_KEYS:
            out["train/" + k] = v
        elif k.startswith(_TRAIN_PREFIX):
            out["train/" + k[len(_TRAIN_PREFIX):]] = v
        else:
            out[k] = v
    return out


class TrailerCallback(TrainerCallback):
    """transformers TrainerCallback → trailer Tracker。

    仅 `state.is_world_process_zero` 的进程建 Tracker/写数据(多进程训练单写者,
    与 WandbCallback 一致);硬件采样跟随该进程的 step。
    """

    def __init__(self, project=None, name=None, db_path="trailer.db",
                 auto_collect=True, host=None, token=None):
        self._project = project
        self._name = name
        self._db_path = db_path
        self._auto_collect = auto_collect
        self._host = host
        self._token = token
        self.tracker = None

    # ── 内部 ──

    def _run_name(self, args):
        name = self._name or getattr(args, "run_name", None)
        if not name:
            output_dir = getattr(args, "output_dir", "") or ""
            name = os.path.basename(output_dir.rstrip("/")) or "run"
        return name

    def _project_name(self):
        return self._project or os.environ.get("TRAILER_PROJECT", "huggingface")

    def _setup(self, args, state, model):
        config = {}
        to_dict = getattr(args, "to_dict", None)
        if callable(to_dict):
            try:
                config.update(to_dict() or {})
            except Exception:
                pass
        model_config = getattr(model, "config", None)
        if model_config is not None and hasattr(model_config, "to_dict"):
            try:
                config["model"] = model_config.to_dict()
            except Exception:
                pass
        from trailer import Tracker
        self.tracker = Tracker(
            project=self._project_name(),
            name=self._run_name(args),
            resume="auto",
            config=_safe_serialize(config),
            db_path=self._db_path,
            auto_collect=self._auto_collect,
            host=self._host,
            token=self._token,
        )

    # ── TrainerCallback 接口 ──

    def setup(self, args, state, model=None, **kwargs):
        if self.tracker is None and getattr(state, "is_world_process_zero", True):
            self._setup(args, state, model)

    def on_train_begin(self, args, state, control, model=None, **kwargs):
        self.setup(args, state, model)

    def on_log(self, args, state, control, model=None, logs=None, **kwargs):
        if not getattr(state, "is_world_process_zero", True):
            return
        if self.tracker is None:
            self._setup(args, state, model)
        step = getattr(state, "global_step", 0)
        self.tracker.log(rewrite_logs(logs), step=step)

    def on_train_end(self, args, state, control, **kwargs):
        if self.tracker is not None:
            self.tracker.finish()


def register_report_to() -> bool:
    """把 TrailerCallback 注入 transformers 的 report_to 注册表,使
    `report_to="trailer"` 生效。尽力而为(注册表名随版本变化),成功返回 True;
    失败返回 False——此时请改用 `callbacks=[TrailerCallback()]`(版本安全)。
    """
    try:
        import transformers.integrations as tgi
    except ImportError:
        return False
    for attr in ("INTEGRATION_TO_CALLBACK", "REPORT_TO_CALLBACK"):
        registry = getattr(tgi, attr, None)
        if isinstance(registry, dict):
            registry["trailer"] = TrailerCallback
            return True
    return False
