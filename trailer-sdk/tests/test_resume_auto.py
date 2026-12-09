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

    def test_remote_rewrite_from_zero_sends_from_step_minus_one(self, monkeypatch):
        """从 step 0 重跑(全清重写):动态截断必须发 from_step=-1 而非被
        服务端 `from_step >= 0` 校验拒绝(曾 400 静默回落追加语义,旧点残留)。"""
        import urllib.request

        truncates = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": 42}).encode())
            if "/resume" in url and body:
                parsed = json.loads(body)
                if "from_step" in parsed:
                    truncates.append(parsed["from_step"])
                return _FakeResp(b'{"status":"resumed"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp0",
                    resume="auto", auto_collect=False)
        t.log({"loss": 1.0}, step=0)

        assert truncates == [-1], f"step=0 重跑应发 from_step=-1, got {truncates}"
        assert t._step == 1, "截断全清后步进从 1 接续"

    def test_remote_attach_sends_pending_true(self, monkeypatch):
        """attach(动态截断 armed)的 POST /resume 带 pending=true:
        旧数据待首个新 log 判定截断还是续写 → 服务端置 resuming 过渡态。"""
        bodies = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": 7}).encode())
            if "/heartbeat" in url:
                return _FakeResp(b"{}")
            if "/resume" in url:
                bodies.append(json.loads(body) if body else {})
                return _FakeResp(b'{"status":"resumed"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        import urllib.request
        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                resume="auto", auto_collect=False)
        assert bodies == [{"pending": True}]

    def test_remote_legacy_resume_no_pending(self, monkeypatch):
        """legacy resume=<run_id>(追加+覆盖语义,无歧义)不置 pending。"""
        bodies = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": 7}).encode())
            if "/heartbeat" in url:
                return _FakeResp(b"{}")
            if "/resume" in url:
                bodies.append(json.loads(body) if body else {})
                return _FakeResp(b'{"status":"resumed"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        import urllib.request
        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                resume="7", auto_collect=False)
        assert bodies == [{}]

    def test_remote_first_log_append_clears_pending_to_running(self, monkeypatch):
        """首个 log step > probed(正常续写,checkpoint 续训):语义落定 →
        再发一次无 pending 的 resume,resuming 回 running。"""
        bodies = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": 7}).encode())
            if "/heartbeat" in url:
                return _FakeResp(b"{}")
            if "/resume" in url:
                bodies.append(json.loads(body) if body else {})
                return _FakeResp(b'{"status":"resumed"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        import urllib.request
        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                    resume="auto", auto_collect=False)
        t.log({"loss": 1.0}, step=20)  # 20 > probed=7 → 续写
        assert len(bodies) == 2
        assert bodies[0] == {"pending": True}
        assert bodies[1] == {}, "续写落定:无 pending 的 resume 清过渡态回 running"

    def test_remote_first_log_truncate_sends_from_step_no_extra_clear(self, monkeypatch):
        """首个 log step <= probed(从头重跑):发 from_step=step-1 截断——
        带 from_step 的 resume 服务端直接回 running,无需额外 pending 清除。"""
        bodies = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": 30}).encode())
            if "/heartbeat" in url:
                return _FakeResp(b"{}")
            if "/resume" in url:
                bodies.append(json.loads(body) if body else {})
                return _FakeResp(b'{"status":"resumed"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        import urllib.request
        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                    resume="auto", auto_collect=False)
        t.log({"loss": 1.0}, step=10)  # 10 <= 30 → 截断
        assert len(bodies) == 2
        assert bodies[0] == {"pending": True}
        assert bodies[1] == {"from_step": 9}

    def test_remote_probe_error_treated_as_fresh(self, monkeypatch):
        """探测失败（如 server 瞬断）：warn 后按全新 run 继续，不阻塞训练启动。"""
        behavior = {
            "/last_step": (500, b"boom"),
            "/api/v1/runs": (200, b'{"status":"ok"}'),
        }
        t, calls = self._tracker(monkeypatch, behavior)
        assert t._step == 0


class TestDynamicTruncateOnFirstLog:
    """auto-resume 动态截断：首个重跑 log（step <= 旧末步）到达时删除旧数据。

    构造期只探得到旧数据末步 probed；真实重启步由框架首个显式 step log 暴露
    （verl/AReaL/TRL 的 global_step 都显式传入）。此刻才知道"从 checkpoint
    重跑"，同步截断 step >= 重跑步 的旧数据，曲线从重启点保持干净；
    meta/restart 也因此能标到精确重启步（而非近似的 last+1）。
    硬件采样不经 log()，不会误触发；正常续写/间隙续写零删除。
    """

    def _marker(self, db):
        con = sqlite3.connect(db)
        try:
            return con.execute(
                "SELECT step FROM metrics WHERE key='restart' AND context='meta' ORDER BY step"
            ).fetchall()
        finally:
            con.close()

    def test_rerun_truncates_old_data_and_marks_exact_step(self, tmp_path):
        """attempt1 记 0..9，attempt2 auto 从 5 重跑到 7：
        - step >= 5 的旧数据被删（9 消失，无残留段）
        - 5..7 为新值，0..4 保留旧值
        - meta/restart 落在真实重启步 5（而非近似的 last+1=10）"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(10):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        assert t2._step == 10, "探测旧末步 9 → 步进从 10 继续"
        for s in range(5, 8):
            t2.log({"loss": 100.0 + s}, step=s)
        t2.finish()

        rows = _metrics(db)
        steps = [s for s, _ in rows]
        assert steps == [0, 1, 2, 3, 4, 5, 6, 7], f"step>=5 旧数据应被截断, got {steps}"
        vals = dict(rows)
        assert vals[4] == 4.0, "保留区间为旧值"
        assert vals[5] == 105.0 and vals[7] == 107.0, "重写区间为新值"
        assert self._marker(db) == [(5,)], f"marker 应落真实重启步 5, got {self._marker(db)}"

    def test_forward_continuation_no_truncate(self, tmp_path):
        """首个 log step = last+1（正常接续，无 checkpoint 回退）：零删除。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(5):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t2.log({"loss": 99.0}, step=5)
        t2.finish()

        assert [s for s, _ in _metrics(db)] == [0, 1, 2, 3, 4, 5], "正常接续不删数据"
        assert self._marker(db) == [(5,)], "marker 落续写点 last+1"

    def test_gap_continuation_no_truncate(self, tmp_path):
        """首个 log step > last+1（间隙续写）：零删除，marker 落 last+1。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(5):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t2.log({"loss": 1.0}, step=10)
        t2.finish()

        assert [s for s, _ in _metrics(db)] == [0, 1, 2, 3, 4, 10], "间隙续写不删数据"
        assert self._marker(db) == [(5,)], "marker 落 last+1（续写协商点）"

    def test_rewrite_exactly_last_step(self, tmp_path):
        """重写恰好最后一步（step == probed）：删 step>=last，新值覆盖。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(5):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t2.log({"loss": 500.0}, step=4)
        t2.finish()

        rows = _metrics(db)
        assert [s for s, _ in rows] == [0, 1, 2, 3, 4], "仅 step>=4 被截断重写"
        assert dict(rows)[4] == 500.0, "末步为新值"

    def test_resume_from_legacy_stays_append(self, tmp_path):
        """resume_from（显式旧 id，非 auto 家族）保持追加语义：重跑不删。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(5):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", db_path=db, auto_collect=False, resume=t1.run_id)
        t2.log({"loss": 42.0}, step=2)
        t2.finish()

        rows = _metrics(db)
        assert [s for s, _ in rows] == [0, 1, 2, 3, 4], "legacy resume_from 零删除"
        assert dict(rows)[4] == 4.0, "未被重跑的旧值保留（残留语义）"
        assert dict(rows)[2] == 42.0, "重跑步 upsert 覆盖"

    def test_finish_without_log_writes_marker(self, tmp_path):
        """resume 后一条 log 都没有即 finish：兜底写 marker（last+1）。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t1.log({"loss": 1.0}, step=0)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t2.finish()
        assert self._marker(db) == [(1,)], "无 log 兜底 marker 落 last+1"

    def test_explicit_from_step_not_double_truncate(self, tmp_path):
        """auto + 显式 from_step：构造期已截断，首 log 不再重复截断/marker 归位。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(10):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", from_step=5,
                     db_path=db, auto_collect=False)
        assert t2._step == 6
        t2.log({"loss": 60.0}, step=6)
        t2.finish()

        assert [s for s, _ in _metrics(db)] == [0, 1, 2, 3, 4, 5, 6]
        assert self._marker(db) == [(6,)], "from_step 截断后续写 marker 落 6"

    def test_rerun_from_zero_replaces_all(self, tmp_path):
        """从 step 0 重训（step=0 <= probed）：全部旧数据删除，等价 from_step=-1+1。"""
        db = str(tmp_path / "t.db")
        t1 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        for s in range(5):
            t1.log({"loss": float(s)}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", resume="auto", db_path=db, auto_collect=False)
        t2.log({"loss": 7.0}, step=0)
        t2.finish()

        rows = _metrics(db)
        assert [s for s, _ in rows] == [0], "从 0 重跑清空全部旧数据"
        assert dict(rows)[0] == 7.0


class TestRemoteDynamicTruncate:
    """remote 模式动态截断：重跑检测触发 POST /resume 带 from_step=step-1。"""

    HOST = "http://fake:5120"

    def test_dynamic_truncate_posts_from_step(self, monkeypatch):
        """构造期 POST /resume 无 from_step（零删除协商）；首个重跑 log(5)
        触发第二次 POST /resume 带 from_step=4；有状态桩 last 9→4。"""
        import urllib.request

        state = {"last": 9}
        truncates = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": state["last"]}).encode())
            if "/resume" in url:
                parsed = json.loads(body) if body else {}
                if "from_step" in parsed:
                    truncates.append(parsed["from_step"])
                    state["last"] = parsed["from_step"]
                return _FakeResp(b'{"status":"resumed"}')
            if "/ingest" in url:
                return _FakeResp(b'{"status":"ok"}')
            if "/finish" in url:
                return _FakeResp(b'{"status":"finished"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                    resume="auto", auto_collect=False)
        assert t._step == 10, "探测 last=9 → 步进从 10 继续"
        t.log({"loss": 1.0}, step=5)
        t.finish()

        assert truncates == [4], f"首个重跑 log 应动态 POST from_step=4, got {truncates}"

    def test_forward_continuation_no_second_post(self, monkeypatch):
        """正常接续（step=last+1）：只有构造期一次 POST /resume，无第二次。"""
        import urllib.request

        truncates = []

        def fake_urlopen(req, timeout=None):
            url = req.full_url
            body = getattr(req, "data", b"") or b""
            if "/last_step" in url:
                return _FakeResp(json.dumps({"last_step": 7}).encode())
            if "/resume" in url:
                parsed = json.loads(body) if body else {}
                if "from_step" in parsed:
                    truncates.append(parsed["from_step"])
                return _FakeResp(b'{"status":"resumed"}')
            if "/ingest" in url:
                return _FakeResp(b'{"status":"ok"}')
            if "/finish" in url:
                return _FakeResp(b'{"status":"finished"}')
            if "/api/v1/runs" in url:
                return _FakeResp(b'{"status":"ok"}')
            raise AssertionError(f"unexpected url: {url}")

        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                    resume="auto", auto_collect=False)
        t.log({"loss": 1.0}, step=8)
        t.finish()

        assert truncates == [], "正常接续不应触发动态截断 POST"


class TestResumeAutoFileMode:
    """本地 file 模式(storage="file")的 resume 全链路——此前只有 sqlite 被测过,
    file 后端的探测(get_max_step)/动态截断(truncate_after_step)/marker 落库
    在 SDK 层零覆盖。文件布局: data/<project>/<run_id>/metrics/<key>@<context>.json
    """

    def _steps(self, data_dir, project, run_id, key="loss", context=""):
        import json as _json
        from pathlib import Path

        p = Path(data_dir) / project / run_id / "metrics" / f"{key}@{context}.json"
        if not p.exists():
            return []
        return sorted(r["step"] for r in _json.loads(p.read_text()))

    def _marker(self, data_dir, project, run_id):
        import json as _json
        from pathlib import Path

        p = Path(data_dir) / project / run_id / "metrics" / "restart@meta.json"
        if not p.exists():
            return []
        return sorted(r["step"] for r in _json.loads(p.read_text()))

    def test_file_mode_dynamic_truncate_and_marker(self, tmp_path):
        """file 模式:checkpoint 重跑 → 截断 30..49 + marker 落精确重启步 30。"""
        data_dir = str(tmp_path / "data")
        t1 = Tracker(project="p", name="exp1", storage="file", data_dir=data_dir,
                     resume="auto", auto_collect=False)
        for s in range(50):
            t1.log({"loss": 1.0}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="exp1", storage="file", data_dir=data_dir,
                     resume="auto", auto_collect=False)
        assert t2.run_id == t1.run_id, "file 模式确定性 id 应复用同一 run"
        assert t2._step == 50, f"应探测 file 后端 last=49 并续写自 50, got {t2._step}"
        for s in range(30, 70):
            t2.log({"loss": 2.0}, step=s)
        t2.finish()

        steps = self._steps(data_dir, "p", t1.run_id)
        assert steps == list(range(70)), (
            f"动态截断应清掉 30..49 旧点再重写: {steps[:5]}...{steps[-5:]}"
        )
        assert self._marker(data_dir, "p", t1.run_id) == [30], "marker 应落精确重启步 30"

    def test_file_mode_gap_continue_keeps_old_data(self, tmp_path):
        """file 模式:间隙续写(60 > last 49)零删除,marker 落 last+1=50。"""
        data_dir = str(tmp_path / "data")
        t1 = Tracker(project="p", name="gap1", storage="file", data_dir=data_dir,
                     resume="auto", auto_collect=False)
        for s in range(50):
            t1.log({"loss": 1.0}, step=s)
        t1.finish()

        t2 = Tracker(project="p", name="gap1", storage="file", data_dir=data_dir,
                     resume="auto", auto_collect=False)
        for s in range(60, 80):
            t2.log({"loss": 1.0}, step=s)
        t2.finish()

        steps = self._steps(data_dir, "p", t1.run_id)
        assert steps == list(range(50)) + list(range(60, 80)), "间隙续写不应删任何旧数据"
        assert self._marker(data_dir, "p", t1.run_id) == [50], "marker 应落 last+1=50"
