"""CLI 壳测试:HELP/参数解析/pidfile 约定(不真正起服务,进程管理 E2E 由手动验证覆盖)。"""

import json

import pytest

from trailer import cli


def test_help_lists_process_commands(monkeypatch, capsys):
    import sys
    monkeypatch.setattr(sys, "argv", ["trailer"])  # 无参数 → HELP
    with pytest.raises(SystemExit) as e:
        cli.main()
    assert e.value.code == 0
    out = capsys.readouterr().out
    for cmd in ("up -d", "status", "stop", "restart", "logs"):
        assert cmd in out, f"HELP 缺 {cmd}"


def test_pidfile_path_convention():
    # 缺省 = ~/.trailer-server/<port>.pid(与 Rust daemon.rs 同约定)
    p = cli._pidfile_path(None, 5120)
    assert p.parent.name == ".trailer-server"
    assert p.name == "5120.pid"
    assert cli._pidfile_path("/tmp/x.pid", 5120) == cli.Path("/tmp/x.pid")


def test_write_and_patch_pidfile(tmp_path):
    path = tmp_path / "5120.pid"
    cli._write_pidfile(path, None, 5120, "127.0.0.1", "t.db", None, "logs")
    data = json.loads(path.read_text())
    assert data["pid"] is None and data["port"] == 5120
    cli._patch_pidfile_pid(path, 12345)
    assert json.loads(path.read_text())["pid"] == 12345


def test_serve_flags_forward_all_fields():
    """up 解析结果 → serve 片段:端口/db/storage 全量透传(前台与 -d 共用)。"""

    class P:
        port = 9090
        host = "127.0.0.1"
        db = "x.db"
        storage = "file"
        data_dir = "dd"
        frontend_dir = None

    flags = cli._serve_flags(P(), frontend=False)
    assert flags[:2] == ["--port", "9090"]
    assert "--database-url" in flags and "x.db" in flags
    assert "--storage" in flags and "file" in flags
    assert "--frontend-dir" in flags
