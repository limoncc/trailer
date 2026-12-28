"""Trailer CLI — `trailer up` starts the local tracking server, plus run management."""

import json
import os
import subprocess
import sys
import webbrowser
from pathlib import Path


HELP = """🔬 Trailer — experiment tracking

Usage:
  trailer <command> [options]

Commands:
  up                Start the tracking server + UI (http://127.0.0.1:5120)
  up -d             Start in the background (managed via pidfile)
  status            Show managed server status (pid/port/uptime/version)
  stop              Gracefully stop the managed server (SIGTERM → drain → SIGKILL)
  restart           Restart the background server (stop + up -d)
  logs [-f]         Tail server logs
  list              List runs from a running server
  delete <run_id>   Delete a run
  archive <run_id>  Archive a run
  copy <run_id>     Copy a run

`trailer up` options:
  --port PORT         Listen port (default 5120)
  --host HOST         Listen address (default 127.0.0.1)
  --db PATH           SQLite path or postgres:// URL (default trailer.db)
  --storage KIND      Storage backend: sqlite | file | pg (default auto)
  --data-dir DIR      File-storage data directory (default data)
  --no-open           Do not open browser
  -d, --detach        Run in the background (pidfile-managed; stop with `trailer stop`)
  --pid-file PATH     Pidfile path (default ~/.trailer-server/<port>.pid)

`trailer stop` options:
  --all               Stop every managed instance (scan pidfile dir)
  --timeout SECONDS   Grace period before SIGKILL (default 15)
  --pid-file PATH     Pidfile path (default ~/.trailer-server/<port>.pid)

Environment:
  TRAILER_HOST        Server address for list/delete/archive/copy (default http://127.0.0.1:5120)
  TRAILER_TOKEN       API token for auth (default: auto-login as admin/admin on the local server)
  TRAILER_STORAGE     Storage backend: sqlite | file | pg
  TRAILER_DATA_DIR    File-storage data directory (default data)
  TRAILER_FRONTEND_DIR  Frontend static asset directory (default: auto-detect CWD/trailer-ui/build → package frontend/build)

Examples:
  trailer up                                  # SQLite mode
  trailer up --storage file --data-dir data   # File mode (TensorBoard-style)
  trailer up --port 9090                      # Custom port
  trailer list --project demo                 # List runs in a project
  trailer delete run_xxx                      # Delete a run
"""


def main():
    if len(sys.argv) < 2 or sys.argv[1] in ('-h', '--help'):
        print(HELP)
        sys.exit(0)

    cmd = sys.argv[1]
    if cmd == "up":
        cmd_up(sys.argv[2:])
    elif cmd == "status":
        cmd_process("status", sys.argv[2:])
    elif cmd == "stop":
        cmd_process("stop", sys.argv[2:])
    elif cmd == "logs":
        cmd_process("logs", sys.argv[2:])
    elif cmd == "restart":
        cmd_restart(sys.argv[2:])
    elif cmd == "list":
        cmd_list(sys.argv[2:])
    elif cmd == "delete":
        cmd_delete(sys.argv[2:])
    elif cmd == "archive":
        cmd_archive(sys.argv[2:])
    elif cmd == "copy":
        cmd_copy(sys.argv[2:])
    else:
        print(f"Unknown command: {cmd}")
        sys.exit(1)


def _api():
    host = os.environ.get("TRAILER_HOST", "http://127.0.0.1:5120")
    return host.rstrip("/")


def _token():
    """认证 token:优先 TRAILER_TOKEN;本地模式自动 admin 登录。"""
    tok = os.environ.get("TRAILER_TOKEN")
    if tok:
        return tok
    try:
        import urllib.request
        req = urllib.request.Request(
            f"{_api()}/api/v1/auth/login",
            data=json.dumps({"username": "admin", "password": "admin"}).encode(),
            headers={"content-type": "application/json"}, method="POST",
        )
        resp = json.loads(urllib.request.urlopen(req).read())
        return resp.get("token", "")
    except Exception:
        return ""


def _req(method, path, data=None):
    import urllib.request
    hdrs = {"content-type": "application/json"}
    tok = _token()
    if tok:
        hdrs["authorization"] = f"Bearer {tok}"
    body = json.dumps(data).encode() if data else None
    req = urllib.request.Request(f"{_api()}{path}", data=body, headers=hdrs, method=method)
    raw = urllib.request.urlopen(req).read()
    if raw.strip():
        return json.loads(raw)
    return {}


def _resolve_frontend_dir(explicit: str | None = None) -> str | None:
    """自动定位前端静态资源目录（返回绝对路径），找不到返回 None。

    查找顺序：显式参数 > TRAILER_FRONTEND_DIR > CWD/trailer-ui/build > 包内 frontend/build。
    """
    cand = explicit or os.environ.get("TRAILER_FRONTEND_DIR")
    if cand and Path(cand).exists():
        return str(Path(cand).resolve())
    cwd = Path.cwd() / "trailer-ui" / "build"
    if cwd.exists():
        return str(cwd.resolve())
    pkg = Path(__file__).parent / "frontend" / "build"
    if pkg.exists():
        return str(pkg.resolve())
    return None


def cmd_up(args):
    import argparse
    parser = argparse.ArgumentParser(
        description="Start the Trailer tracking server + UI (default: SQLite at trailer.db). "
                    "Use --storage file for TensorBoard-style file mode.",
    )
    parser.add_argument("--port", type=int, default=5120, help="Listen port (default 5120)")
    parser.add_argument("--host", default="127.0.0.1", help="Listen address (default 127.0.0.1)")
    parser.add_argument("--db", default="trailer.db", help="Database: SQLite path or postgres:// URL (default trailer.db)")
    parser.add_argument("--storage", default=None, choices=["sqlite", "file", "pg"],
                        help="Storage backend: sqlite | file | pg (default: auto-detect by --db)")
    parser.add_argument("--data-dir", default="data", help="File-storage data directory (default data)")
    parser.add_argument("--frontend-dir", default=None,
                        help="Frontend static asset directory (default: auto-detect CWD/trailer-ui/build → package frontend/build)")
    parser.add_argument("--no-open", action="store_true", help="Do not open browser automatically")
    parser.add_argument("-d", "--detach", action="store_true",
                        help="Run in the background (pidfile-managed; stop with `trailer stop`)")
    parser.add_argument("--pid-file", default=None,
                        help="Pidfile path (default ~/.trailer-server/<port>.pid)")
    parsed, _ = parser.parse_known_args(args)

    # Use bundled Rust binary (compiled by build.py, shipped in the wheel)
    rust_bin = Path(__file__).parent / ("trailer-server.exe" if os.name == "nt" else "trailer-server")
    if rust_bin.exists():
        pidfile = _pidfile_path(parsed.pid_file, parsed.port)
        serve_flags = _serve_flags(parsed, frontend=False)
        if parsed.detach:
            # 委托 Rust `start` 子命令:setsid 脱离终端 + 写 pidfile + 健康等待;
            # frontend-dir 由 Python 侧定位后显式传入(Rust 不知道 wheel 布局)
            cmd = [str(rust_bin), "start", "--pid-file", str(pidfile), *serve_flags]
            rc = subprocess.run(cmd).returncode
            if rc == 0 and not parsed.no_open:
                webbrowser.open(f"http://{parsed.host}:{parsed.port}")
            return

        # frontend-dir 已由 _serve_flags 解析并追加(找不到时内部打印警告)——
        # 此处不得重复追加,serve 裸模式会报 cannot be used multiple times
        cmd = [str(rust_bin), *serve_flags]
        # 前台也写 pidfile:status/stop 对前台实例同样可用
        _write_pidfile(pidfile, None, port=parsed.port, host=parsed.host,
                       db=parsed.db, storage=parsed.storage, log_dir="logs")
        if not parsed.no_open:
            webbrowser.open(f"http://{parsed.host}:{parsed.port}")
        # Rust server 自行处理 SIGINT/SIGTERM 优雅关闭(main.rs shutdown_signal)。
        # Python 与子进程同在前台进程组,按 Ctrl+C 会收到同一 SIGINT;捕获
        # KeyboardInterrupt 避免打印 traceback,并等待子进程完成优雅关闭。
        # 子进程 pid 在 Popen 后回填 pidfile(与 Rust start 子命令同一 schema)。
        # ⚠️ 绝不给 serve 裸模式传 --pid-file:该 flag 只在 start/status/stop/logs
        # 子命令上,serve 模式 clap 直接报错退出(v0.1.27/28 前台回归的根因);
        # pidfile 归 Python 管(上面 _write_pidfile + _patch_pidfile_pid)。
        proc = subprocess.Popen(cmd)
        _patch_pidfile_pid(pidfile, proc.pid)
        rc = 0
        try:
            rc = proc.wait()
        except KeyboardInterrupt:
            try:
                rc = proc.wait()
            except KeyboardInterrupt:
                # 第二次 Ctrl+C:强制退出
                proc.kill()
                rc = proc.wait()
        try:
            pidfile.unlink()
        except OSError:
            pass
        # 透传子进程退出码:启动失败(如二进制版本不匹配)不能静默 exit 0
        if rc:
            sys.exit(rc)
        return

    # Fallback (rare): Python HTTP server(无进程管理能力)
    from trailer.server import run
    if parsed.detach:
        print("Error: --detach requires the bundled trailer-server binary; "
              "reinstall the wheel (`pip install --force-reinstall trailer-sdk`)")
        sys.exit(1)
    url = f"http://{parsed.host}:{parsed.port}"
    if not parsed.no_open:
        print(f"Opening {url} in your browser...")
        webbrowser.open(url)
    run(host=parsed.host, port=parsed.port, db_path=parsed.db)


def _pidfile_path(explicit, port):
    # 缺省 pidfile:`~/.trailer-server/<port>.pid`(与 Rust daemon.rs 同约定)
    if explicit:
        return Path(explicit)
    home = os.environ.get("HOME") or os.environ.get("USERPROFILE") or "."
    return Path(home) / ".trailer-server" / f"{port}.pid"


def _serve_flags(parsed, frontend):
    # up 解析结果 → trailer-server serve 命令行片段(前台/后台共用)
    flags = [
        "--port", str(parsed.port),
        "--host", parsed.host,
        "--database-url", parsed.db,
    ]
    if parsed.storage:
        flags += ["--storage", parsed.storage]
    if parsed.storage == "file":
        flags += ["--data-dir", parsed.data_dir]
    frontend_dir = _resolve_frontend_dir(parsed.frontend_dir)
    if frontend_dir:
        flags += ["--frontend-dir", frontend_dir]
    elif frontend:
        print("⚠️ 未找到前端静态资源(trailer-ui/build)，UI 将空白。"
              "请在 trailer 仓库根目录运行，或设置 TRAILER_FRONTEND_DIR 指定目录。")
    return flags


def _write_pidfile(path, pid, port, host, db, storage, log_dir):
    # 与 Rust daemon.rs PidInfo 同 schema 的 pidfile 载荷(pid 可为 None 占位)
    import time
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps({
        "pid": pid,
        "port": port,
        "host": host,
        "db": db,
        "storage": storage,
        "log_dir": log_dir,
        "started_at": time.time(),
    }))


def _patch_pidfile_pid(path, pid):
    # 前台启动:Popen 后把真实 pid 回填 pidfile(先占位后回填,避免无 pid 窗口)
    try:
        data = json.loads(path.read_text())
        data["pid"] = pid
        path.write_text(json.dumps(data))
    except Exception:
        pass


def cmd_process(sub, args):
    # status/stop/logs:透传到 trailer-server 同名子命令(管理逻辑权威在 Rust)
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=5120)
    parser.add_argument("--pid-file", default=None)
    if sub == "status":
        parser.add_argument("--json", action="store_true")
    if sub == "stop":
        parser.add_argument("--all", action="store_true",
                            help="Stop every managed instance (scan pidfile dir)")
        parser.add_argument("--timeout", type=int, default=15)
    if sub == "logs":
        parser.add_argument("-f", "--follow", action="store_true")
        parser.add_argument("-n", "--lines", type=int, default=100)
    parsed = parser.parse_args(args)

    rust_bin = Path(__file__).parent / ("trailer-server.exe" if os.name == "nt" else "trailer-server")
    if not rust_bin.exists():
        print("Error: bundled trailer-server binary not found "
              "(process management requires the wheel-installed binary).")
        sys.exit(1)

    pidfile = _pidfile_path(parsed.pid_file, parsed.port)
    cmd = [str(rust_bin), sub, "--pid-file", str(pidfile), "--port", str(parsed.port)]
    if sub == "status" and getattr(parsed, "json", False):
        cmd.append("--json")
    if sub == "stop":
        if parsed.all:
            cmd.append("--all")
        cmd += ["--timeout", str(parsed.timeout)]
    if sub == "logs":
        if parsed.follow:
            cmd.append("--follow")
        cmd += ["--lines", str(parsed.lines)]
    if sub == "stop":
        # 进程退出码透传(脚本可用)
        sys.exit(subprocess.run(cmd).returncode)
    subprocess.run(cmd)


def cmd_restart(args):
    # restart = stop(若在跑) + up -d;up 参数原样透传
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=5120)
    parser.add_argument("--pid-file", default=None)
    parsed, rest = parser.parse_known_args(args)
    pidfile = _pidfile_path(parsed.pid_file, parsed.port)
    if pidfile.exists():
        print("Stopping existing instance...")
        cmd_process("stop", ["--port", str(parsed.port), "--pid-file", str(pidfile),
                             "--timeout", "15"])
    print("Starting in the background...")
    # --port/--pid-file 被 restart 解析消费,必须显式透传给 up(否则实例起在默认端口)
    cmd_up(["--detach", "--port", str(parsed.port), "--pid-file", str(pidfile), *rest])



def cmd_list(args):
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--project", default=None)
    parser.add_argument("--limit", type=int, default=20)
    parsed = parser.parse_args(args)

    params = f"?limit={parsed.limit}"
    if parsed.project:
        params += f"&project={parsed.project}"
    try:
        data = _req("GET", f"/api/v1/runs{params}")
    except Exception as e:
        print(f"Error: {e}. Is the server running?")
        sys.exit(1)

    if not data:
        print("No runs found.")
        return
    print(f"{'RUN ID':<20} {'NAME':<20} {'STATE':<12} {'PROJECT':<12} {'CREATED'}")
    print("-" * 80)
    for r in data:
        rid = r["run_id"][:18]
        name = (r.get("name") or rid)[:18]
        from datetime import datetime
        ts = datetime.fromtimestamp(r["created_at"]).strftime("%m/%d %H:%M") if r.get("created_at") else ""
        print(f"{rid:<20} {name:<20} {r['state']:<12} {r['project']:<12} {ts}")


def cmd_delete(args):
    if not args:
        print("Usage: trailer delete <run_id>")
        sys.exit(1)
    rid = args[0]
    try:
        _req("POST", f"/api/v1/runs/{rid}/delete")
        print(f"✅ Run {rid[:18]}... deleted")
    except Exception as e:
        print(f"Error: {e}")


def cmd_archive(args):
    if not args:
        print("Usage: trailer archive <run_id>")
        sys.exit(1)
    rid = args[0]
    try:
        _req("POST", f"/api/v1/runs/{rid}/archive")
        print(f"✅ Run {rid[:18]}... archived")
    except Exception as e:
        print(f"Error: {e}")


def cmd_copy(args):
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("run_id")
    parser.add_argument("--name", default=None)
    parsed, _ = parser.parse_known_args(args)

    body = {}
    if parsed.name:
        body["name"] = parsed.name
    try:
        data = _req("POST", f"/api/v1/runs/{parsed.run_id}/copy", body)
        print(f"✅ Copied to {data['run_id']}")
    except Exception as e:
        print(f"Error: {e}")


if __name__ == "__main__":
    main()
