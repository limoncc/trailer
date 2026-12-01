"""Run 标签(tags) SDK 层 TDD(方案见 docs/Run标签功能方案.md)。

覆盖:Tracker(tags=...) 本地/远程建跑落库、Tracker.set_tags 双路径、
Query.set_tags / Query.runs(tags=)、归一化规则(与服务端 normalize_tags 同规则)。
"""

import io
import json
import sqlite3
import urllib.error

import pytest

from trailer import Tracker
from trailer.query import Query
from trailer.tracker import _normalize_tags


def _run_tags(db, run_id):
    """finish() 排空后读 runs.tags(4.11 安全姿势:mode=ro URI + query_only)。"""
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    try:
        con.execute("PRAGMA query_only=1")
        row = con.execute(
            "SELECT tags FROM runs WHERE run_id=?", (run_id,)
        ).fetchone()
        return json.loads(row[0]) if row and row[0] else None
    finally:
        con.close()


class TestNormalizeTags:
    """SDK 侧归一化必须与服务端 normalize_tags 同规则(本地模式不经服务端)。"""

    def test_trim_dedupe_drop_empty(self):
        assert _normalize_tags(["  a ", "", "b", "a"]) == ["a", "b"]

    def test_keeps_case(self):
        assert _normalize_tags(["BERT", "bert"]) == ["BERT", "bert"]

    def test_too_long_raises(self):
        with pytest.raises(ValueError, match="too long"):
            _normalize_tags(["x" * 65])

    def test_too_many_raises(self):
        with pytest.raises(ValueError, match="too many"):
            _normalize_tags([f"t{i}" for i in range(21)])

    def test_empty_or_none(self):
        assert _normalize_tags([]) == []
        assert _normalize_tags(None) == []


class TestTrackerTagsLocal:
    """本地模式:PyO3 直写 SQLite,不走服务端。"""

    def test_create_run_with_tags(self, tmp_path):
        db = str(tmp_path / "t.db")
        t = Tracker(project="tg", name="tagged", db_path=db, auto_collect=False,
                    tags=[" baseline ", "baseline", "paper"])
        t.finish()
        assert _run_tags(db, t.run_id) == ["baseline", "paper"]

    def test_create_run_without_tags(self, tmp_path):
        db = str(tmp_path / "t.db")
        t = Tracker(project="tg", name="untagged", db_path=db, auto_collect=False)
        t.finish()
        assert _run_tags(db, t.run_id) in (None, []), "未打标不應产生标签数组"

    def test_set_tags_overwrites_and_clears(self, tmp_path):
        db = str(tmp_path / "t.db")
        t = Tracker(project="tg", name="mutable", db_path=db, auto_collect=False,
                    tags=["old"])
        t.set_tags(["new1", "new2"])
        assert _run_tags(db, t.run_id) == ["new1", "new2"]
        assert t.set_tags([]) == [], "set_tags 返回归一化结果"
        assert _run_tags(db, t.run_id) in (None, []), "空列表 = 清除"
        t.finish()


class _FakeResp(io.BytesIO):
    """urllib 响应桩:tracker 只调 .read()。"""


def _patch_urlopen(monkeypatch, behavior):
    """按 URL 片段分发 (status, payload);记录 (method, url, body) 三元组。"""
    calls = []

    def fake_urlopen(req, timeout=None):
        url = getattr(req, "full_url", str(req))
        calls.append((req.get_method(), url, getattr(req, "data", None)))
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


class TestTrackerTagsRemote:
    """remote 模式:断言 POST body/端点形状(兼容旧 server:空 tags 不带字段)。"""

    HOST = "http://fake:5120"

    def test_create_run_body_carries_tags(self, monkeypatch):
        behavior = {
            "/last_step": (200, json.dumps({"last_step": None}).encode()),
            "/api/v1/runs": (200, b'{"run_id":"x"}'),
        }
        calls = _patch_urlopen(monkeypatch, behavior)
        Tracker(host=self.HOST, token="tk", project="p", name="exp1",
                resume="auto", auto_collect=False, tags=["a", "b"])
        create_posts = [(u, b) for m, u, b in calls if m == "POST" and u.endswith("/api/v1/runs")]
        assert len(create_posts) == 1
        body = json.loads(create_posts[0][1])
        assert body["tags"] == ["a", "b"], "建跑 POST body 应带归一化后的 tags"

    def test_create_run_empty_tags_omitted(self, monkeypatch):
        behavior = {
            "/last_step": (200, json.dumps({"last_step": None}).encode()),
            "/api/v1/runs": (200, b"{}"),
        }
        calls = _patch_urlopen(monkeypatch, behavior)
        Tracker(host=self.HOST, token="tk", project="p", name="exp2",
                resume="auto", auto_collect=False)
        body = json.loads([b for m, u, b in calls if u.endswith("/api/v1/runs")][0])
        assert "tags" not in body, "空 tags 不应带字段(兼容旧 server)"

    def test_set_tags_posts_endpoint(self, monkeypatch):
        behavior = {
            "/last_step": (200, json.dumps({"last_step": None}).encode()),
            "/api/v1/runs": (200, b"{}"),
            "/tags": (200, json.dumps({"tags": ["n1"]}).encode()),
        }
        calls = _patch_urlopen(monkeypatch, behavior)
        t = Tracker(host=self.HOST, token="tk", project="p", name="exp3",
                    resume="auto", auto_collect=False)
        out = t.set_tags([" n1 "])
        assert out == ["n1"]
        assert t.tags == ["n1"]
        tag_posts = [(u, b) for m, u, b in calls if m == "POST" and u.endswith("/tags")]
        assert len(tag_posts) == 1, "set_tags 应 POST /api/v1/runs/{id}/tags"
        assert tag_posts[0][0].endswith(f"/api/v1/runs/{t.run_id}/tags")
        assert json.loads(tag_posts[0][1]) == {"tags": ["n1"]}


class TestQueryTags:
    """Query 批量脚本场景:set_tags 请求形状 + runs(tags=) 过滤参数。"""

    def test_set_tags_request_shape(self, monkeypatch):
        calls = []

        class R(io.BytesIO):
            pass

        def fake_urlopen(req, timeout=None):
            calls.append((req.get_method(), req.full_url, req.data,
                          {k.lower(): v for k, v in req.header_items()}))
            return R(json.dumps({"tags": ["a"]}).encode())

        import urllib.request
        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        monkeypatch.setenv("TRAILER_TOKEN", "tk123")
        q = Query(host="http://fake:5120")
        out = q.set_tags("run_x", ["a"])
        assert out == {"tags": ["a"]}
        method, url, body, headers = calls[0]
        assert method == "POST"
        assert url.endswith("/api/v1/runs/run_x/tags")
        assert json.loads(body) == {"tags": ["a"]}
        assert headers.get("authorization") == "Bearer tk123", "写请求须带 TRAILER_TOKEN"

    def test_runs_adds_tags_param(self, monkeypatch):
        urls = []

        class R(io.BytesIO):
            pass

        def fake_urlopen(url, timeout=None):
            urls.append(url)
            return R(b"[]")

        import urllib.request
        monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
        q = Query(host="http://fake:5120")
        q.runs(project="p", tags=["a", "b"])
        assert "tags=a%2Cb" in urls[0], "多 tag 应以逗号拼接(服务端 AND 语义)"
        q.runs(project="p")
        assert "tags=" not in urls[1], "未给 tags 不应带参数"
