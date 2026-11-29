"""verl 集成 TDD(fake verl.utils.tracking 注入,不依赖真实框架)。

覆盖:TrailerAdapter 建模(resume=auto)、log 展平 + step 透传、finish 记
meta/exit_code、register() 注册后端到 Tracking、两次实例化续写同一 run、
注册幂等、不请求 trailer 时零注入。
"""

import importlib
import sqlite3
import sys
import types

import pytest


@pytest.fixture
def fake_verl(monkeypatch):
    """verl.utils.tracking.Tracking 桩:鸭子类型分发(supported_backend + logger dict)。
    类在每个测试内新建,避免 register() 的类级 patch 泄漏。"""
    class FakeTracking:
        supported_backend = ["console", "wandb"]

        def __init__(self, project_name, experiment_name,
                     default_backend="console", config=None):
            self.project_name = project_name
            self.experiment_name = experiment_name
            self.default_backend = default_backend
            self.config = config
            self.logger = {}
            self.finished = False

        def log(self, data, step, backend=None):
            for logger in self.logger.values():
                logger.log(data, step)

        def finish(self, exit_code=0):
            self.finished = True
            self.exit_code = exit_code
            for logger in self.logger.values():
                if hasattr(logger, "finish"):
                    logger.finish()

    mod = types.ModuleType("verl")
    utils = types.ModuleType("verl.utils")
    tracking = types.ModuleType("verl.utils.tracking")
    tracking.Tracking = FakeTracking
    mod.utils = utils
    utils.tracking = tracking
    monkeypatch.setitem(sys.modules, "verl", mod)
    monkeypatch.setitem(sys.modules, "verl.utils", utils)
    monkeypatch.setitem(sys.modules, "verl.utils.tracking", tracking)
    yield FakeTracking


@pytest.fixture
def tv(fake_verl):
    return importlib.import_module("trailer.integrations.verl")


def _rows(db):
    con = sqlite3.connect(db)
    try:
        return con.execute(
            "SELECT step, key, context, value FROM metrics ORDER BY step"
        ).fetchall()
    finally:
        con.close()


class TestTrailerAdapter:
    def test_init_creates_tracker_with_deterministic_id(self, tv, tmp_path):
        adapter = tv.TrailerAdapter(
            "verl_examples", "gsm8k",
            config={"trainer": {"lr": 1e-5}},
            db_path=str(tmp_path / "t.db"), auto_collect=False,
        )
        from trailer.tracker import _derive_run_id
        assert adapter.tracker.run_id == _derive_run_id("verl_examples", "gsm8k")
        adapter.finish()

    def test_log_flattens_scalars_with_explicit_step(self, tv, tmp_path):
        db = str(tmp_path / "t.db")
        adapter = tv.TrailerAdapter("p", "e", db_path=db, auto_collect=False)
        adapter.log({"actor/loss": 0.5, "timing/perf": 1.2, "nested": {"a": 1}}, step=7)
        adapter.finish()
        by_key = {(r[1], r[2]): r for r in _rows(db)}
        assert by_key[("loss", "actor")][0] == 7, "step 必须显式透传"
        assert by_key[("loss", "actor")][3] == 0.5
        assert by_key[("perf", "timing")][3] == 1.2

    def test_finish_records_exit_code_metric(self, tv, tmp_path):
        db = str(tmp_path / "t.db")
        adapter = tv.TrailerAdapter("p", "e", db_path=db, auto_collect=False)
        adapter.log({"train/loss": 0.5}, step=0)
        adapter.finish(exit_code=1)
        rows = [r for r in _rows(db) if r[1] == "exit_code"]
        assert rows and rows[0][3] == 1, "非零 exit_code 必须记为 meta/exit_code 指标"

    def test_finish_idempotent_and_default_zero(self, tv, tmp_path):
        db = str(tmp_path / "t.db")
        adapter = tv.TrailerAdapter("p", "e", db_path=db, auto_collect=False)
        adapter.log({"train/loss": 0.5}, step=0)
        adapter.finish()
        adapter.finish()  # 幂等
        rows = [r for r in _rows(db) if r[1] == "exit_code"]
        assert rows and rows[0][3] == 0

    def test_two_instances_resume_same_run(self, tv, tmp_path):
        db = str(tmp_path / "t.db")
        a1 = tv.TrailerAdapter("p", "e", db_path=db, auto_collect=False)
        a1.log({"train/loss": 0.9}, step=10)
        a1.finish()
        a2 = tv.TrailerAdapter("p", "e", db_path=db, auto_collect=False)
        assert a2.tracker.run_id == a1.tracker.run_id, "同 project/experiment 必须续写同一 run"
        a2.log({"train/loss": 0.8}, step=11)
        a2.finish()
        assert [r[0] for r in _rows(db) if r[1] == "loss"] == [10, 11]

    def test_env_db_path_and_auto_collect(self, tv, tmp_path, monkeypatch):
        db = str(tmp_path / "env.db")
        monkeypatch.setenv("TRAILER_DB_PATH", db)
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        adapter = tv.TrailerAdapter("p", "env-e")
        adapter.log({"train/loss": 0.3}, step=1)
        adapter.finish()
        assert [r[0] for r in _rows(db) if r[1] == "loss"] == [1]


class TestRegister:
    def test_register_adds_backend(self, tv, fake_verl):
        assert tv.register() is True
        assert "trailer" in fake_verl.supported_backend
        t = fake_verl("proj", "exp", default_backend=["console", "trailer"])
        assert "trailer" in t.logger, "register 后 Tracking 必须实例化 trailer 后端"

    def test_registered_backend_receives_log_and_finish(
        self, tv, fake_verl, tmp_path, monkeypatch
    ):
        tv.register()
        db = str(tmp_path / "t.db")
        monkeypatch.setenv("TRAILER_DB_PATH", db)
        monkeypatch.setenv("TRAILER_AUTO_COLLECT", "0")
        t = fake_verl("proj", "exp", default_backend="trailer")
        t.log({"actor/loss": 0.5}, step=3)
        t.finish(exit_code=0)
        rows = [r for r in _rows(db) if r[1] == "loss"]
        assert rows and rows[0][0] == 3

    def test_other_backends_unaffected(self, tv, fake_verl):
        tv.register()
        t = fake_verl("proj", "exp", default_backend="console")
        assert t.logger == {}, "不请求 trailer 时不注入"
        t.log({}, step=0)  # 空 logger 遍历不报错

    def test_register_idempotent(self, tv, fake_verl):
        assert tv.register() is True
        wrapped = fake_verl.__init__
        assert tv.register() is True
        assert fake_verl.__init__ is wrapped, "二次注册不得重复包装"
