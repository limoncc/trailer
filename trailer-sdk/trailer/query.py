"""Trailer Query SDK — programmatic DataFrame-based API for notebooks.

Usage:
    from trailer.query import Query
    q = Query()
    df = q.runs(project="demo")
    df = q.metrics(run_id="run_xxx")
"""

import json
import os
import urllib.parse
from typing import Any, Optional


class Query:
    """Notebook-friendly query interface. Returns pandas DataFrames when available."""

    def __init__(self, host: Optional[str] = None):
        self._host = (host or os.environ.get("TRAILER_HOST", "http://127.0.0.1:5120")).rstrip("/")

    def _get(self, path: str) -> list[dict[str, Any]]:
        import urllib.request
        resp = urllib.request.urlopen(f"{self._host}{path}", timeout=30)
        return json.loads(resp.read())

    def _auth_headers(self) -> dict:
        """写请求的认证头(远程写需要 API token;未设置则交给服务端 401)。"""
        token = os.environ.get("TRAILER_TOKEN")
        return {"Authorization": f"Bearer {token}"} if token else {}

    def _maybe_df(self, data: list[dict[str, Any]]) -> Any:
        try:
            import pandas as pd
            return pd.DataFrame(data)
        except ImportError:
            return data

    def runs(
        self,
        project: Optional[str] = None,
        expr: Optional[str] = None,
        tags: Optional[list[str]] = None,
        limit: int = 100,
        offset: int = 0,
    ) -> Any:
        params = f"limit={limit}&offset={offset}"
        if project:
            params += f"&project={urllib.parse.quote(project)}"
        if expr:
            params += f"&expr={urllib.parse.quote(expr)}"
        if tags:
            # 服务端 AND 语义:run 须包含全部列出标签
            params += f"&tags={urllib.parse.quote(','.join(tags))}"
        return self._maybe_df(self._get(f"/api/v1/runs?{params}"))

    def metrics(
        self,
        run_id: str,
        key: Optional[str] = None,
        context: Optional[str] = None,
        max_points: int = 1000,
    ) -> Any:
        params = f"run_id={urllib.parse.quote(run_id)}&max_points={max_points}"
        if key:
            params += f"&key={urllib.parse.quote(key)}"
        if context:
            params += f"&context={urllib.parse.quote(context)}"

        data = self._get(f"/api/v1/metrics?{params}")
        rows = []
        for group in data:
            for pt in group.get("points", []):
                rows.append({
                    "step": pt.get("step"),
                    "value": pt.get("value"),
                    "key": group.get("key"),
                    "context": group.get("context"),
                })
        return self._maybe_df(rows)

    def texts(self, run_id: str, name: str = "default", limit: int = 100) -> Any:
        return self._maybe_df(self._get(
            f"/api/v1/runs/{urllib.parse.quote(run_id)}/texts?name={urllib.parse.quote(name)}&limit={limit}"
        ))

    def tables(self, run_id: str, name: Optional[str] = None) -> Any:
        path = f"/api/v1/runs/{urllib.parse.quote(run_id)}/tables"
        if name:
            path += f"?name={urllib.parse.quote(name)}"
        return self._maybe_df(self._get(path))

    def set_tags(self, run_id: str, tags: list[str]) -> dict:
        """设置 run 的标签(**全量替换**,空列表 = 清除),返回服务端归一化结果。

        批量脚本场景:遍历 runs 后逐个调用(如给 lr=0.5 的所有 run 打同一标签)。
        需 TRAILER_TOKEN(远程写鉴权);约束由服务端校验(≤20 个/单个 ≤64 字符)。
        """
        import urllib.request
        body = json.dumps({"tags": tags}).encode()
        req = urllib.request.Request(
            f"{self._host}/api/v1/runs/{urllib.parse.quote(run_id)}/tags",
            data=body,
            method="POST",
            headers={"Content-Type": "application/json", **self._auth_headers()},
        )
        resp = urllib.request.urlopen(req, timeout=30)
        return json.loads(resp.read())
