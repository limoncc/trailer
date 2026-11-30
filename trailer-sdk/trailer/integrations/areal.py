"""AReaL 集成:enable() monkeypatch StatsLogger,把 trailer 并入日志管线。

AReaL 的 `areal/utils/stats_logger.py::StatsLogger` 是具体类(无插件机制),
同时驱动 wandb/swanlab/tensorboardX/trackio;新增后端的官方先例是 trackio
(改源码)。本集成从 SDK 侧 monkeypatch,零改 AReaL 仓库:

    import trailer.integrations.areal as tta
    tta.enable()          # 训练入口脚本头部(StatsLogger 首次实例化之前)
    # 之后照常启动 AReaL,所有 commit 数据同步写入 trailer

对齐 AReaL 自身的 resume 语义:确定性 id = `{experiment_name}_{trial_name}`
(同 wandb id_suffix="train" 的惯例)+ `Tracker(resume="auto")`,recover 重启后
自动续写同一 run;commit 的 step 取原方法维护的 `_last_commit_step`(AReaL 用
`max(global_step, last+1)` 保证单调,trailer 天然无重复 step)。

环境变量:TRAILER_HOST/TRAILER_TOKEN(远程模式)、TRAILER_PROJECT(默认
experiment_name)、TRAILER_DB_PATH(默认 trailer.db)、TRAILER_AUTO_COLLECT。
"""

import os


def _is_primary_rank() -> bool:
    """对齐 StatsLogger 的 rank0 单写者门控(dist 未初始化或 torch 缺失 → 主进程)。"""
    try:
        import torch.distributed as dist
        if dist.is_initialized() and dist.get_rank() != 0:
            return False
    except ImportError:
        pass
    return True


def _flatten_commit(data):
    """commit 数据 = dict | list[dict];过滤 `__count` 计数伴生键与非标量
    (wandb.Table 等),只留数值标量。"""
    items = data if isinstance(data, list) else [data]
    out = {}
    for item in items:
        if not isinstance(item, dict):
            continue
        for k, v in item.items():
            if k.endswith("__count"):
                continue
            if isinstance(v, bool):
                out[k] = float(v)
            elif isinstance(v, (int, float)):
                out[k] = v
    return out


def _experiment_config_dict(config):
    """尽量取实验配置 dict:优先 asdict(dataclass),退化 getattr(exp_config)。"""
    exp_cfg = getattr(config, "exp_config", None)
    if exp_cfg is None:
        return {}
    if hasattr(exp_cfg, "__dataclass_fields__"):
        from dataclasses import asdict
        try:
            return asdict(exp_cfg)
        except Exception:
            return {}
    return exp_cfg if isinstance(exp_cfg, dict) else {"exp_config": str(exp_cfg)}


def enable() -> bool:
    """把 trailer 接入 areal StatsLogger(幂等)。areal 未安装返回 False。"""
    try:
        from areal.utils.stats_logger import StatsLogger
    except ImportError:
        return False

    if getattr(StatsLogger.__init__, "_trailer_enabled", False):
        return True
    orig_init = StatsLogger.__init__
    orig_commit = StatsLogger.commit
    orig_close = StatsLogger.close

    def patched_init(self, config, *args, **kwargs):
        orig_init(self, config, *args, **kwargs)
        self._trailer = None
        if not _is_primary_rank():
            return
        try:
            from trailer import Tracker
            experiment = getattr(config, "experiment_name", None) or "areal"
            trial = getattr(config, "trial_name", None) or "default"
            self._trailer = Tracker(
                project=os.environ.get("TRAILER_PROJECT", experiment),
                name=f"{experiment}_{trial}",
                resume="auto",
                config=_experiment_config_dict(config),
                db_path=os.environ.get("TRAILER_DB_PATH", "trailer.db"),
                auto_collect=os.environ.get("TRAILER_AUTO_COLLECT", "1") != "0",
            )
        except Exception as e:
            print(f"Trailer: areal integration init failed: {e}")

    def patched_commit(self, epoch, step, global_step, data):
        orig_commit(self, epoch, step, global_step, data)
        t = getattr(self, "_trailer", None)
        if t is None:
            return
        try:
            log_step = getattr(self, "_last_commit_step", global_step)
            metrics = _flatten_commit(data)
            if metrics:
                t.log(metrics, step=log_step)
        except Exception as e:
            print(f"Trailer: areal commit forward failed: {e}")

    def patched_close(self):
        orig_close(self)
        t = getattr(self, "_trailer", None)
        if t is not None:
            t.finish()

    patched_init._trailer_enabled = True
    StatsLogger.__init__ = patched_init
    StatsLogger.commit = patched_commit
    StatsLogger.close = patched_close
    return True
