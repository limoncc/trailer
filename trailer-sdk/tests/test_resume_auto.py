"""resume="auto" 确定性 run id + 自动续写（TDD，训练框架集成前置）。

对齐 TB 的"确定性 logdir"语义：project+name 决定 run 身份，
断点续训/重跑时自动续写同一个 run，用户零配置。
语义 = 追加 + 覆盖（零删除）；干净续训仍走显式 from_step 截断。
"""

import io
import json
import sqlite3
import urllib.error

import pytest

from trailer import Tracker
from trailer.tracker import _derive_run_id


def _metrics(db, key="loss", context=""):
    con = sqlite3.connect(db)
    try:
        return con.execute(
            "SELECT step, value FROM metrics WHERE key=? AND context=? ORDER BY step",
            (key, context),
        ).fetchall()
    finally:
        con.close()


def _run_state(db, run_id):
    con = sqlite3.connect(db)
    try:
        row = con.execute(
            "SELECT state FROM runs WHERE run_id=?", (run_id,)
        ).fetchone()
        return row[0] if row else None
    finally:
        con.close()


def _run_state_safe(db, run_id):
    """活跃写入期间的读必须走 4.11 安全姿势:mode=ro URI + query_only。

    裸 sqlite3.connect 读活跃 bundled WAL 库会静默丢后续写入(实测复现),
    仅限 finish() 排空后使用。
    """
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    try:
        con.execute("PRAGMA query_only=1")
        row = con.execute(
            "SELECT state FROM runs WHERE run_id=?", (run_id,)
        ).fetchone()
        return row[0] if row else None
    finally:
        con.close()


class TestDeriveRunId:
    def test_stable_and_deterministic(self):
        a = _derive_run_id("proj", "exp1")
        b = _derive_run_id("proj", "exp1")
        assert a == b, "同 project+name 必须派生出同一 run id"
        assert a.startswith("run_")
        assert len(a) == len("run_") + 12

    def test_distinct_for_different_name_or_project(self):
        assert _derive_run_id("proj", "exp1") != _derive_run_id("proj", "exp2")
        assert _derive_run_id("projA", "exp") != _derive_run_id("projB", "exp")

    def test_requires_name(self):
        with pytest.raises(ValueError):
            _derive_run_id("proj", "")


class TestResumeAutoLocal:
    def test_fresh_run_gets_deterministic_id(self, tmp_path):
        db = str(tmp_path / "t.db")
        t = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        assert t.run_id == _derive_run_id("p", "exp1")
        t.log({"loss": 1.0}, step=0)
        t.finish()

    def test_resume_true_alias_of_auto(self, tmp_path):
        db = str(tmp_path / "t.db")
        t = Tracker(project="p", name="exp1", resume=True, db_path=db, auto_collect=False)
        assert t.run_id == _derive_run_id("p", "exp1")
        t.finish()

    def test_auto_requires_name(self, tmp_path):
        db = str(tmp_path / "t.db")
        with pytest.raises(ValueError):
            Tracker(project="p", resume="auto", db_path=db, auto_collect=False)

    def test_second_instance_continues_same_run(self, tmp_path):
        """同 project+name 二次实例化：同 run_id、step 接续、旧数据保留、状态回 running。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(5):
            t1.log({"loss": 1.0 - s * 0.1}, step=s)
        t1.finish()
        assert _run_state(db, t1.run_id) == "finished"

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        assert t2.run_id == t1.run_id, "必须续写同一个 run（确定性 id）"
        assert t2._step == 5, "自动步进从 last_step+1 继续"
        # 活跃期读走 ro+query_only 安全姿势:create_run upsert 已把状态置回 running
        assert _run_state_safe(db, t1.run_id) == "running", "resume 后状态应回 running"

        t2.log({"loss": 0.4}, step=5)  # 框架总是显式传 global_step
        t2.finish()

        steps = [s for s, _ in _metrics(db)]
        assert steps == [0, 1, 2, 3, 4, 5], f"旧数据保留 + 新数据追加, got {steps}"
        assert _run_state(db, t1.run_id) == "finished", "finish 后状态 finished"

    def test_explicit_run_id_string_behaves_like_resume_from(self, tmp_path):
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", db_path=db, auto_collect=False)
        t1.log({"loss": 1.0}, step=0)
        t1.finish()

        t2 = Tracker(project="p", db_path=db, auto_collect=False, resume=t1.run_id)
        assert t2.run_id == t1.run_id
        assert t2._step == 1
        t2.finish()

    def test_must_raises_when_missing(self, tmp_path):
        db = str(tmp_path / "t.db")
        with pytest.raises(ValueError, match="must"):
            Tracker(project="p", name="ghost", resume="must", db_path=db, auto_collect=False)

    def test_must_ok_when_exists(self, tmp_path):
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t1.log({"loss": 1.0}, step=0)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="must", db_path=db, auto_collect=False)
        assert t2.run_id == t1.run_id
        assert t2._step == 1
        t2.finish()

    def test_auto_with_from_step_truncates(self, tmp_path):
        """auto + from_step 组合：确定性 id + 截断续训（语义与 resume_from+from_step 一致）。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(10):
            t1.log({"loss": 1.0}, step=s)
        t1.finish()

        t2 = Tracker(
            project="p", name="exp1", resume="auto", from_step=3,
            db_path=db, auto_collect=False,
        )
        assert t2.run_id == t1.run_id
        assert t2._step == 4
        t2.log({"loss": 0.7}, step=4)
        t2.finish()

        steps = [s for s, _ in _metrics(db)]
        assert steps == [0, 1, 2, 3, 4], f"step>3 应被截断, got {steps}"

    def test_resume_from_takes_precedence_over_resume(self, tmp_path):
        """resume_from 与 resume 同时给出：resume_from（显式旧 id）优先。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", db_path=db, auto_collect=False)
        t1.log({"loss": 1.0}, step=0)
        t1.finish()
        t2 = Tracker(project="p", name="exp1", db_path=db, auto_collect=False)
        t2.log({"loss": 1.0}, step=0)
        t2.finish()

        t3 = Tracker(
            project="p", name="exp1", resume="auto", resume_from=t1.run_id,
            db_path=db, auto_collect=False,
        )
        assert t3.run_id == t1.run_id
        t3.finish()

    def test_resume_writes_meta_restart_marker(self, tmp_path):
        """续写时自动写一条 meta/restart(key=restart, context=meta)精确标记重启。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(3):
            t1.log({"loss": 1.0}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        assert t2._step == 3
        t2.log({"loss": 0.8}, step=3)
        t2.finish()

        con = sqlite3.connect(db)
        try:
            rows = con.execute(
                "SELECT step, value FROM metrics WHERE key='restart' AND context='meta'"
            ).fetchall()
        finally:
            con.close()
        assert rows == [(3, 1.0)], f"meta/restart 应落在续写起点 step 3, got {rows}"

    def test_fresh_run_has_no_restart_marker(self, tmp_path):
        db = str(tmp_path / "t.db")
        t = Tracker(project="p", name="fresh", resume="auto", db_path=db, auto_collect=False)
        t.log({"loss": 1.0}, step=0)
        t.finish()
        con = sqlite3.connect(db)
        try:
            rows = con.execute(
                "SELECT * FROM metrics WHERE key='restart'"
            ).fetchall()
        finally:
            con.close()
        assert rows == [], "全新 run 不应有重启标记"


class _FakeResp(io.BytesIO):
    """urllib 响应桩：tracker 只调 .read()。"""


def _patch_urlopen(monkeypatch, behavior):
    """按 URL 片段分发 (status, payload)；behavior 按插入顺序先匹配优先。

    值可以是 callable（无参调用，返回 (status, payload)）——用于模拟
    POST /resume 截断后 last_step 变化的有状态服务端。
    """
    calls = []

    def fake_urlopen(req, timeout=None):
        url = getattr(req, "full_url", str(req))
        calls.append((req.get_method(), url))
        for fragment, val in behavior.items():
            if fragment in url:
                status, payload = val() if callable(val) else val
                if status >= 400:
                    raise urllib.error.HTTPError(url, status, "err", {}, io.BytesIO(payload))
                return _FakeResp(payload)
        raise AssertionError(f"unexpected url: {url}")

    import urllib.request
    monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
    return calls


class TestResumeAutoRemote:
    """remote 模式：探测 GET last_step（200/null = 不存在），存在才 POST /resume。"""

    HOST = "http://fake:5120"

    def _tracker(self, monkeypatch, behavior, **kw):
        calls = _patch_urlopen(monkeypatch, behavior)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                    resume="auto", auto_collect=False, **kw)
        return t, calls

    def test_remote_fresh_run(self, monkeypatch):
        behavior = {
            "/last_step": (200, json.dumps({"last_step": None}).encode()),
            "/api/v1/runs": (200, b'{"status":"ok"}'),
        }
        t, calls = self._tracker(monkeypatch, behavior)
        assert t.run_id == _derive_run_id("p", "exp1")
        assert t._step == 0, "last_step=null → 全新 run，从 step 0 开始"
        resume_posts = [u for m, u in calls if m == "POST" and "/resume" in u]
        assert resume_posts == [], "全新 run 不应调用 POST /resume"

    def test_remote_existing_run_continues(self, monkeypatch):
        behavior = {
            "/last_step": (200, json.dumps({"last_step": 7}).encode()),
            "/resume": (200, b'{"status":"resumed"}'),
            "/api/v1/runs": (200, b'{"status":"ok"}'),
        }
        t, calls = self._tracker(monkeypatch, behavior)
        assert t._step == 8, "last_step=7 → 自动步进从 8 继续"
        resume_posts = [u for m, u in calls if m == "POST" and "/resume" in u]
        assert len(resume_posts) == 1, "续写必须 POST /resume（状态回 running）"

    def test_remote_existing_run_with_from_step_truncates(self, monkeypatch):
        """有状态桩:POST /resume(from_step=5) 截断后,服务端 last_step 从 9 变 5。"""
        state = {"truncated": False}

        def last_step():
            v = 5 if state["truncated"] else 9
            return (200, json.dumps({"last_step": v}).encode())

        def do_resume():
            state["truncated"] = True
            return (200, b'{"status":"resumed"}')

        behavior = {
            "/last_step": last_step,
            "/resume": do_resume,
            "/api/v1/runs": (200, b'{"status":"ok"}'),
        }
        t, calls = self._tracker(monkeypatch, behavior, from_step=5)
        assert t._step == 6, "截断后自动步进从 5+1 继续"
        resume_posts = [u for m, u in calls if m == "POST" and "/resume" in u]
        assert len(resume_posts) == 1

    def test_remote_probe_error_treated_as_fresh(self, monkeypatch):
        """探测失败（如 server 瞬断）：warn 后按全新 run 继续，不阻塞训练启动。"""
        behavior = {
            "/last_step": (500, b"boom"),
            "/api/v1/runs": (200, b'{"status":"ok"}'),
        }
        t, calls = self._tracker(monkeypatch, behavior)
        assert t._step == 0
