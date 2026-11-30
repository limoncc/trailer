"""AReaL 集成 enable() TDD(fake areal.utils.stats_logger 注入,不依赖真实框架)。

覆盖:init 建 Tracker(确定性 id = exp_trial)、commit 单调步进转发(读
_last_commit_step)、__count 键与表格过滤、close finish、rank!=0 不写、
两次实例续写同一 run、enable 幂等。
"""

import importlib
import sqlite3
import sys
import types

import pytest


class _FakeStatsLogger:
    """模拟真实 StatsLogger 接口(config, ft_spec)+ commit 单调步进语义。"""

    def __init__(self, config, ft_spec=None):
        self.config = config
        self.commits = []
        self.closed = False
        self._last_commit_step = 0
        self.init()

    def init(self):
        self.inited = True

    def commit(self, epoch, step, global_step, data):
        log_step = max(global_step, self._last_commit_step + 1)
        self.commits.append((log_step, data))
        self._last_commit_step = log_step

    def close(self):
        self.closed = True


class _FakeConfig:
    experiment_name = "exp"
    trial_name = "trial1"
    exp_config = {"lr": 1e-5}


@pytest.fixture
def fake_areal(monkeypatch):
    class StatsLogger(_FakeStatsLogger):
        pass

    mod = types.ModuleType("areal")
    utils = types.ModuleType("areal.utils")
    sl = types.ModuleType("areal.utils.stats_logger")
    sl.StatsLogger = StatsLogger
    mod.utils = utils
    utils.stats_logger = sl
    monkeypatch.setitem(sys.modules, "areal", mod)
    monkeypatch.setitem(sys.modules, "areal.utils", utils)
    monkeypatch.setitem(sys.modules, "areal.utils.stats_logger", sl)
    yield StatsLogger


@pytest.fixture
def ta(fake_areal):
    return importlib.import_module("trailer.integrations.areal")


def _rows(db):
    con = sqlite3.connect(db)
    try:
        return con.execute(
            "SELECT step, key, value FROM metrics ORDER BY step"
        ).fetchall()
    finally:
        con.close()


class TestEnable:
    def test_init_creates_tracker_with_deterministic_id(self, ta, fake_areal, tmp_path, monkeypatch):
        monkeypatch.setenv("TRAILER_DB_PATH", str(tmp_path / "t.db"))
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        assert ta.enable() is True
        logger = fake_areal(_FakeConfig())
        from trailer.tracker import _derive_run_id
        assert logger._trailer is not None
        assert logger._trailer.run_id == _derive_run_id("exp", "exp_trial1")
        logger.close()

    def test_commit_forwards_monotonic_steps(self, ta, fake_areal, tmp_path, monkeypatch):
        db = str(tmp_path / "t.db")
        monkeypatch.setenv("TRAILER_DB_PATH", db)
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        ta.enable()
        logger = fake_areal(_FakeConfig())
        logger.commit(0, 0, 10, {"reward": 1.0, "timeperf/rollout__count": 8})
        logger.commit(0, 1, 11, {"reward": 0.8, "moe_balance/expert_loads": types.SimpleNamespace()})
        logger.close()
        rows = _rows(db)
        by_step_key = {(r[0], r[1]): r[2] for r in rows}
        # __count 键被过滤;非标量(wandb.Table 桩)被过滤;合法标量逐 commit 记录,
        # step 取 _last_commit_step(单调)
        assert by_step_key == {(10, "reward"): 1.0, (11, "reward"): 0.8}, (
            f"__count/非标量过滤 + step 单调, got {by_step_key}"
        )
        assert not any("count" in r[1] or "expert_loads" in r[1] for r in rows)

    def test_close_finishes_run(self, ta, fake_areal, tmp_path, monkeypatch):
        db = str(tmp_path / "t.db")
        monkeypatch.setenv("TRAILER_DB_PATH", db)
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        ta.enable()
        logger = fake_areal(_FakeConfig())
        logger.commit(0, 0, 1, {"reward": 1.0})
        logger.close()
        con = sqlite3.connect(db)
        try:
            state = con.execute("SELECT state FROM runs").fetchone()[0]
        finally:
            con.close()
        assert state == "finished", "close 必须级联 finish"

    def test_two_instances_resume_same_run(self, ta, fake_areal, tmp_path, monkeypatch):
        db = str(tmp_path / "t.db")
        monkeypatch.setenv("TRAILER_DB_PATH", db)
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        ta.enable()
        l1 = fake_areal(_FakeConfig())
        l1.commit(0, 0, 5, {"reward": 1.0})
        l1.close()
        l2 = fake_areal(_FakeConfig())
        assert l2._trailer.run_id == l1._trailer.run_id, "同 exp/trial 必须续写同一 run"
        l2.commit(0, 1, 6, {"reward": 0.9})
        l2.close()
        # 只看 reward 序列(l2 续写时还会自动写一条 meta/restart 标记,见 M6)
        assert [r[0] for r in _rows(db) if r[1] == "reward"] == [5, 6]

    def test_non_zero_rank_skips(self, ta, fake_areal, tmp_path, monkeypatch):
        db = str(tmp_path / "t.db")
        monkeypatch.setenv("TRAILER_DB_PATH", db)
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        # 注入 torch.distributed 桩:rank=1
        torch_mod = types.ModuleType("torch")
        dist_mod = types.ModuleType("torch.distributed")
        dist_mod.is_initialized = lambda: True
        dist_mod.get_rank = lambda: 1
        torch_mod.distributed = dist_mod
        monkeypatch.setitem(sys.modules, "torch", torch_mod)
        monkeypatch.setitem(sys.modules, "torch.distributed", dist_mod)
        ta.enable()
        logger = fake_areal(_FakeConfig())
        assert logger._trailer is None, "rank!=0 不得建 Tracker(单写者)"

    def test_enable_idempotent(self, ta, fake_areal):
        assert ta.enable() is True
        wrapped = fake_areal.__init__
        assert ta.enable() is True
        assert fake_areal.__init__ is wrapped, "二次 enable 不得重复包装"

    def test_missing_areal_returns_false(self, monkeypatch):
        monkeypatch.setitem(sys.modules, "areal", None)  # None → ImportError
        ta2 = importlib.import_module("trailer.integrations.areal")
        assert ta2.enable() is False
