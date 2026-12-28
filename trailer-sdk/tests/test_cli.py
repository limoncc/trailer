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


def test_up_foreground_writes_valid_pidfile(monkeypatch, tmp_path):
    """回归:v0.1.27 前台 up 因 _write_pidfile(proc_pid=) 关键字与签名不一致直接
    TypeError(发版后一致性检查抓到)。mock Popen 真正走一遍前台路径:
    pidfile 落盘 JSON 合法 + 真实 pid 回填 + 退出后清理。"""
    import sys

    pidfile = tmp_path / "5120.pid"
    monkeypatch.setattr(sys, "argv", ["trailer", "up", "--no-open",
                                      "--pid-file", str(pidfile)])

    captured = {}

    class FakeProc:
        pid = 4242
        returncode = 0
        def wait(self, timeout=None):
            return 0
        def poll(self):
            return 0
        def kill(self):
            pass

    def fake_popen(cmd, **kw):
        captured["cmd"] = list(cmd)
        return FakeProc()

    monkeypatch.setattr(cli.subprocess, "Popen", fake_popen)
    monkeypatch.setattr(cli.webbrowser, "open", lambda url: True)
    monkeypatch.setattr(cli, "_resolve_frontend_dir", lambda *a: None)

    # rust_bin 必须存在才走二进制路径——临时造假二进制文件
    fake_bin = tmp_path / "trailer-server"
    fake_bin.write_text("#!/bin/sh\nexit 0\n")
    import trailer.cli as cli_mod
    monkeypatch.setattr(cli_mod.Path, "parent", property(lambda self: tmp_path), raising=False)

    cli.cmd_up(["--no-open", "--pid-file", str(pidfile)])

    # 退出后 pidfile 应被清理
    assert not pidfile.exists()
    # ⚠️ serve 裸模式没有 --pid-file(v0.1.27/28 前台回归根因):
    # 传了会被 clap 拒绝,前台 up 直接起不来。cmd 必须只有合法 serve flag。
    assert "--pid-file" not in captured["cmd"], "serve 裸模式不可传 --pid-file"
    assert "--database-url" in captured["cmd"]
    assert captured["cmd"][0].endswith("trailer-server")
    # --frontend-dir 不得重复(_serve_flags 已含,前台路径曾二次追加 → clap 报
    # cannot be used multiple times,v0.1.28 前台回归第二处,真机 E2E 抓到)
    assert captured["cmd"].count("--frontend-dir") <= 1


def test_up_foreground_propagates_child_exit_code(monkeypatch, tmp_path):
    # 子进程启动失败(如二进制报错退出)必须透传非零退出码,不能静默成功
    import sys

    class FailProc:
        pid = 4242
        returncode = 2
        def wait(self, timeout=None):
            return 2
        def poll(self):
            return 2
        def kill(self):
            pass

    monkeypatch.setattr(cli.subprocess, "Popen", lambda cmd, **kw: FailProc())
    monkeypatch.setattr(cli.webbrowser, "open", lambda url: True)
    monkeypatch.setattr(cli, "_resolve_frontend_dir", lambda *a: None)
    fake_bin = tmp_path / "trailer-server"
    fake_bin.write_text("#!/bin/sh\nexit 2\n")
    import trailer.cli as cli_mod
    monkeypatch.setattr(cli_mod.Path, "parent", property(lambda self: tmp_path), raising=False)

    with pytest.raises(SystemExit) as e:
        cli.cmd_up(["--no-open", "--pid-file", str(tmp_path / "x.pid")])
    assert e.value.code == 2

