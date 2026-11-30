"""verl 集成:TrailerAdapter(Tracking 鸭子类型后端)+ register() 注册。

verl 的 `verl/utils/tracking.py::Tracking` 用 if-分支实例化各后端(存入
self.logger dict,统一走 `.log(data, step)` / `.finish()`),没有插件机制,
因此从 SDK 侧 monkeypatch 注册:

    import trailer.integrations.verl as tv
    tv.register()
    # 然后正常启动 verl,hydra 配置 trainer.logger=["console","trailer"]

断点续训:verl 的 Tracking 在 `_load_checkpoint()` 之后创建(恢复的
global_steps 已就绪),TrailerAdapter 用 (project_name, experiment_name)
派生确定性 run id + `Tracker(resume="auto")`,自动续写同一 run——对齐
TensorBoard 确定性 logdir 的行为(verl checkpoint 里本就没有 logger 字段)。

环境变量:TRAILER_HOST/TRAILER_TOKEN(远程模式)、TRAILER_PROJECT(覆盖
project_name)、TRAILER_DB_PATH(本地库路径,默认 trailer.db)、
TRAILER_AUTO_COLLECT(=0 关硬件采样)。
"""

import os


def _flatten(data, prefix=""):
    """展平嵌套 dict 为 `a/b/c` 标量(非数值跳过,交给 TB 同款逐 key 记录)。"""
    out = {}
    for k, v in (data or {}).items():
        path = f"{prefix}{k}"
        if isinstance(v, dict):
            out.update(_flatten(v, prefix=path + "/"))
        elif isinstance(v, bool):
            out[path] = float(v)
        elif isinstance(v, (int, float)):
            out[path] = v
        # 其余(Table/字符串等)跳过:trailer 只记标量时序
    return out


class TrailerAdapter:
    """verl Tracking 后端协议:__init__ / log(data, step) / finish(*args, **kwargs)。"""

    def __init__(self, project_name, experiment_name, config=None,
                 db_path=None, auto_collect=None):
        from trailer import Tracker
        self._tracker = Tracker(
            project=os.environ.get("TRAILER_PROJECT", project_name),
            name=experiment_name,
            resume="auto",
            config=config,
            db_path=db_path if db_path is not None
            else os.environ.get("TRAILER_DB_PATH", "trailer.db"),
            auto_collect=auto_collect if auto_collect is not None
            else os.environ.get("TRAILER_AUTO_COLLECT", "1") != "0",
        )

    @property
    def tracker(self):
        return self._tracker

    def log(self, data, step, backend=None):
        metrics = _flatten(data)
        if metrics:
            self._tracker.log(metrics, step=step)

    def finish(self, *args, **kwargs):
        """verl 的 Tracking.finish(exit_code=...) 区分成败;trailer 侧把
        exit_code 记为 `meta/exit_code` 指标(run 状态仍为 finished,曲线可见)。"""
        if getattr(self, "_finished", False):
            return
        self._finished = True
        exit_code = kwargs.get("exit_code")
        if exit_code is None and args and isinstance(args[0], int):
            exit_code = args[0]
        try:
            self._tracker.log({"meta/exit_code": float(exit_code or 0)},
                              step=(self._tracker._latest_step or 0) + 1)
        except Exception:
            pass
        self._tracker.finish()


def register() -> bool:
    """把 trailer 注册进 verl Tracking(幂等)。verl 未安装返回 False。"""
    try:
        from verl.utils.tracking import Tracking
    except ImportError:
        return False

    if getattr(Tracking.__init__, "_trailer_registered", False):
        return True
    orig_init = Tracking.__init__

    def patched_init(self, project_name, experiment_name,
                     default_backend="console", config=None):
        orig_init(self, project_name, experiment_name, default_backend, config)
        backends = [default_backend] if isinstance(default_backend, str) \
            else list(default_backend)
        if "trailer" in backends and "trailer" not in self.logger:
            self.logger["trailer"] = TrailerAdapter(project_name, experiment_name, config)

    patched_init._trailer_registered = True
    Tracking.__init__ = patched_init
    if "trailer" not in Tracking.supported_backend:
        Tracking.supported_backend = [*Tracking.supported_backend, "trailer"]
    return True
