"""transformers/TRL 集成 TrailerCallback TDD(fake transformers 注入,不依赖真实框架)。

覆盖:rewrite_logs 前缀改写、setup 建 Tracker(resume=auto)、on_log step 对齐
global_step、on_train_end finish、二次训练同 run 续写、非主进程不写、
register_report_to 注册表注入。
"""

import importlib
import sqlite3
import sys
import types

import pytest


class _FakeTrainerCallback:
    """transformers.TrainerCallback 桩(TrailerCallback 会继承它)。"""


@pytest.fixture
def fake_transformers(monkeypatch):
    """向 sys.modules 注入最小 transformers 桩模块。"""
    mod = types.ModuleType("transformers")
    mod.TrainerCallback = _FakeTrainerCallback
    mod.__version__ = "4.99.0-fake"
    integ = types.ModuleType("transformers.integrations")
    integ.INTEGRATION_TO_CALLBACK = {}

    def _get_callbacks(report_to):
        return [integ.INTEGRATION_TO_CALLBACK[i] for i in report_to]

    integ.get_reporting_integration_callbacks = _get_callbacks
    mod.integrations = integ
    monkeypatch.setitem(sys.modules, "transformers", mod)
    monkeypatch.setitem(sys.modules, "transformers.integrations", integ)
    yield mod


@pytest.fixture
def thf(fake_transformers):
    """注入桩之后导入被测模块。"""
    return importlib.import_module("trailer.integrations.huggingface")


def _rows(db, key=None, context=None):
    con = sqlite3.connect(db)
    try:
        sql = "SELECT step, key, context, value FROM metrics ORDER BY step"
        rows = con.execute(sql).fetchall()
    finally:
        con.close()
    if key is not None:
        rows = [r for r in rows if r[1] == key]
    if context is not None:
        rows = [r for r in rows if r[2] == context]
    return rows


def _run_state(db):
    con = sqlite3.connect(db)
    try:
        row = con.execute("SELECT run_id, state FROM runs").fetchone()
        return row
    finally:
        con.close()


class _State:
    def __init__(self, global_step=0, primary=True):
        self.global_step = global_step
        self.is_world_process_zero = primary


class _Args:
    def __init__(self, run_name="exp1", output_dir="/tmp/ck/exp1"):
        self.run_name = run_name
        self.output_dir = output_dir

    def to_dict(self):
        return {"run_name": self.run_name, "output_dir": self.output_dir}


class _Control:
    pass


class _Model:
    class config:  # noqa: N999 — 模拟 HF 模型的 config 属性
        @staticmethod
        def to_dict():
            return {"model_type": "tiny"}


class TestRewriteLogs:
    def test_train_prefix_and_eval_replacement(self, thf):
        out = thf.rewrite_logs({"loss": 0.5, "learning_rate": 1e-4, "epoch": 2.0,
                                "eval_accuracy": 0.9, "eval_loss": 0.4, "custom": 1})
        assert out["train/loss"] == 0.5
        assert out["train/learning_rate"] == 1e-4
        assert out["train/epoch"] == 2.0
        assert out["eval/accuracy"] == 0.9
        assert out["eval/loss"] == 0.4
        assert out["custom"] == 1
        assert "loss" not in out and "eval_accuracy" not in out

    def test_empty(self, thf):
        assert thf.rewrite_logs({}) == {}


class TestTrailerCallback:
    def _cb(self, thf, tmp_path, **kw):
        cb = thf.TrailerCallback(
            db_path=str(tmp_path / "t.db"), auto_collect=False, **kw
        )
        return cb

    def test_setup_creates_tracker_with_deterministic_id(self, thf, tmp_path):
        cb = self._cb(thf, tmp_path)
        cb.setup(_Args(), _State(global_step=0), _Model())
        from trailer.tracker import _derive_run_id
        assert cb.tracker is not None
        assert cb.tracker.run_id == _derive_run_id("huggingface", "exp1")
        cb.tracker.finish()

    def test_run_name_fallback_to_output_dir_basename(self, thf, tmp_path):
        cb = self._cb(thf, tmp_path)
        cb.setup(_Args(run_name=None, output_dir="/tmp/ck/my-run/"), _State(), _Model())
        from trailer.tracker import _derive_run_id
        assert cb.tracker.run_id == _derive_run_id("huggingface", "my-run")
        cb.tracker.finish()

    def test_on_log_writes_global_step_and_rewritten_keys(self, thf, tmp_path):
        db = str(tmp_path / "t.db")
        cb = thf.TrailerCallback(db_path=db, auto_collect=False)
        cb.setup(_Args(), _State(global_step=3), _Model())
        cb.on_log(_Args(), _State(global_step=3), _Control(),
                  logs={"loss": 0.5, "eval_accuracy": 0.9})
        cb.on_train_end(_Args(), _State(global_step=3), _Control())

        train_rows = _rows(db, key="loss", context="train")
        assert [(r[0], r[3]) for r in train_rows] == [(3, 0.5)], "step 必须对齐 global_step"
        eval_rows = _rows(db, key="accuracy", context="eval")
        assert [(r[0], r[3]) for r in eval_rows] == [(3, 0.9)]
        assert _run_state(db)[1] == "finished", "on_train_end 必须 finish"

    def test_second_trainer_run_continues_same_run(self, thf, tmp_path):
        db = str(tmp_path / "t.db")
        cb1 = thf.TrailerCallback(db_path=db, auto_collect=False)
        cb1.setup(_Args(), _State(global_step=4), _Model())
        cb1.on_log(_Args(), _State(global_step=4), _Control(), logs={"loss": 0.9})
        cb1.on_train_end(_Args(), _State(), _Control())

        # resume_from_checkpoint 后的第二次训练:同 project+name → 同 run、step 接续
        cb2 = thf.TrailerCallback(db_path=db, auto_collect=False)
        cb2.setup(_Args(), _State(global_step=5), _Model())
        assert cb2.tracker.run_id == cb1.tracker.run_id, "resume 后必须续写同一 run"
        assert cb2.tracker._step == 5, "自动步进从 last_step+1 继续"
        cb2.on_log(_Args(), _State(global_step=5), _Control(), logs={"loss": 0.8})
        cb2.on_train_end(_Args(), _State(), _Control())
        assert [r[0] for r in _rows(db, key="loss", context="train")] == [4, 5]

    def test_non_primary_process_does_nothing(self, thf, tmp_path):
        db = str(tmp_path / "t.db")
        cb = thf.TrailerCallback(db_path=db, auto_collect=False)
        cb.setup(_Args(), _State(primary=False), _Model())
        cb.on_log(_Args(), _State(primary=False), _Control(), logs={"loss": 0.5})
        cb.on_train_end(_Args(), _State(primary=False), _Control())
        assert cb.tracker is None, "非主进程不得建 Tracker/写数据"

    def test_missing_transformers_raises_clear_error(self, monkeypatch):
        # 移除缓存的可导入模块,再让 transformers 导入失败(None in sys.modules)
        monkeypatch.delitem(sys.modules, "trailer.integrations.huggingface", raising=False)
        monkeypatch.setitem(sys.modules, "transformers", None)
        with pytest.raises(ImportError, match="transformers"):
            importlib.import_module("trailer.integrations.huggingface")


class TestRegisterReportTo:
    def test_registers_trailer_backend(self, thf, fake_transformers):
        assert thf.register_report_to() is True
        registry = fake_transformers.integrations.INTEGRATION_TO_CALLBACK
        assert registry["trailer"] is thf.TrailerCallback

    def test_returns_false_when_registry_missing(self, monkeypatch):
        mod = types.ModuleType("transformers")
        mod.TrainerCallback = _FakeTrainerCallback
        integ = types.ModuleType("transformers.integrations")  # 无注册表 dict
        mod.integrations = integ
        monkeypatch.setitem(sys.modules, "transformers", mod)
        monkeypatch.setitem(sys.modules, "transformers.integrations", integ)
        thf2 = importlib.import_module("trailer.integrations.huggingface")
        assert thf2.register_report_to() is False
