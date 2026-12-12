//! trailer-server 进程管理子命令:start / status / stop / logs。
//!
//! 受管实例以 pidfile 标识(缺省 `~/.trailer-server/<port>.pid`,JSON):
//! - `start` 生成 setsid 子进程(脱离终端进程组)→ 写 pidfile → 轮询健康通过后返回
//! - `status` 活性(libc kill 0)+ cmdline 双重校验(防 PID 复用误判)+ /api/v1/version 健康
//! - `stop`   SIGTERM → 轮询等待 → 超时 SIGKILL;退出前 drop 发送端由 serve 侧 drain 尾批
//! - `logs`   tail log_dir 下最新一份 `trailer-server.log*` 滚动文件
//!
//! 设计取舍:不引 HTTP 客户端依赖(裸 TCP 发 GET 即可);不引 daemon 库
//! (std `process_group(0)` unix 已足够);Windows 下 start 可用(DETACHED_PROCESS)
//! 但 stop 为强杀(无 SIGTERM 语义)。

use crate::config::ServeArgs;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PidInfo {
    pub pid: u32,
    pub port: u16,
    pub host: String,
    pub db: String,
    pub storage: Option<String>,
    pub log_dir: String,
    pub started_at: f64,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn home_dir() -> PathBuf {
    // unix HOME / windows USERPROFILE;都没有退化到当前目录
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// 缺省 pidfile 路径:`~/.trailer-server/<port>.pid`(--pid-file 显式覆盖)
pub fn pidfile_path(port: u16, explicit: Option<&str>) -> PathBuf {
    if let Some(p) = explicit {
        return PathBuf::from(p);
    }
    home_dir()
        .join(".trailer-server")
        .join(format!("{port}.pid"))
}

pub fn read_pidfile(path: &PathBuf) -> Option<PidInfo> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_pidfile(path: &PathBuf, info: &PidInfo) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(info) {
        let _ = std::fs::write(path, json);
    }
}

pub fn remove_pidfile(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
}

/// 进程存活探测(unix kill(pid,0);EPERM 视为存活,由 cmdline 校验兜底)
#[cfg(unix)]
pub fn process_alive(pid: u32) -> bool {
    // SAFETY: kill 是纯系统调用封装
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(not(unix))]
pub fn process_alive(pid: u32) -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
        Err(_) => false,
    }
}

/// cmdline 是否仍指向 trailer-server(PID 复用防御;探测不可用 → 宽松 true)
fn cmdline_matches(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/cmdline")) {
            return raw.replace('\0', " ").contains("trailer-server");
        }
        return false;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains("trailer-server"),
            Err(_) => true, // ps 不可用 → 宽松(活性已由 kill0 判定)
        }
    }
}

/// 裸 TCP 发 GET,按状态行判 200(不引 HTTP 客户端依赖;探测 /api/v1/version)
fn health_ok(host: &str, port: u16) -> bool {
    // 监听 0.0.0.0 时探测本机回环
    let host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    let get = format!(
        "GET /api/v1/version HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    );
    std::net::TcpStream::connect((host, port))
        .and_then(|mut s| {
            s.write_all(get.as_bytes())?;
            s.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            Ok(String::from_utf8_lossy(&buf).to_string())
        })
        .map(|resp| resp.starts_with("HTTP/") && resp.contains(" 200 "))
        .unwrap_or(false)
}

fn fmt_uptime(secs: u64) -> String {
    let (m, s) = (secs / 60, secs % 60);
    if secs < 60 {
        return format!("{secs}s");
    }
    let (h, m) = (m / 60, m % 60);
    if h == 0 {
        return format!("{m}m{s}s");
    }
    let (d, h) = (h / 24, h % 24);
    if d == 0 {
        return format!("{h}h{m}m");
    }
    format!("{d}d{h}h")
}

fn fetch_version(host: &str, port: u16) -> Option<String> {
    let host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    let get = format!(
        "GET /api/v1/version HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    );
    std::net::TcpStream::connect((host, port))
        .and_then(|mut s| {
            s.write_all(get.as_bytes())?;
            s.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            Ok(String::from_utf8_lossy(&buf).to_string())
        })
        .ok()
        .and_then(|resp| {
            // 拆 body:空行之后;version JSON {"name":..,"version":"x.y.z"}
            let body = resp.split("\r\n\r\n").nth(1)?;
            let v = body.split("\"version\":\"").nth(1)?;
            Some(v.split('"').next()?.to_string())
        })
}

/// ServeArgs → 子进程命令行参数(全量显式;None 跳过)
fn serve_flags(sa: &ServeArgs) -> Vec<String> {
    let mut v = vec![
        "--port".into(), sa.port.to_string(),
        "--host".into(), sa.host.clone(),
        "--database-url".into(), sa.database_url.clone(),
        "--data-dir".into(), sa.data_dir.clone(),
        "--artifacts-dir".into(), sa.artifacts_dir.clone(),
        "--frontend-dir".into(), sa.frontend_dir.clone(),
        "--log-dir".into(), sa.log_dir.clone(),
    ];
    if let Some(s) = &sa.storage {
        v.push("--storage".into());
        v.push(s.clone());
    }
    if let Some(k) = &sa.api_key {
        v.push("--api-key".into());
        v.push(k.clone());
    }
    if let Some(f) = &sa.config_file {
        v.push("--config-file".into());
        v.push(f.clone());
    }
    v
}

/// `start`:后台启动 + pidfile + 健康等待(最多 10s);失败回滚(杀子进程/清 pidfile)
pub fn start(pid_file: Option<&str>, serve: &ServeArgs) {
    let path = pidfile_path(serve.port, pid_file);

    // 端口已有健康响应 → 已在跑,拒绝重复启动
    if health_ok(&serve.host, serve.port) {
        let pid = read_pidfile(&path).map(|i| i.pid);
        println!(
            "already serving on port {} (pid {}). stop it first: trailer-server stop --port {}",
            serve.port,
            pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
            serve.port
        );
        std::process::exit(0);
    }
    // 残留 pidfile(进程死了或端口未响应)→ 清掉继续
    if let Some(info) = read_pidfile(&path) {
        if process_alive(info.pid) {
            println!(
                "⚠️ pidfile 进程(pid {})仍存活但端口 {} 未响应,清理残留 pidfile 后继续",
                info.pid, serve.port
            );
        }
        remove_pidfile(&path);
    }

    std::fs::create_dir_all(&serve.log_dir).expect("failed to create log dir");
    let exe = std::env::current_exe().expect("current_exe unavailable");
    let out_path = PathBuf::from(&serve.log_dir).join("trailer-server.out");
    let out_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&out_path)
        .expect("failed to open stdout log");

    let mut cmd = Command::new(&exe);
    for a in serve_flags(serve) {
        cmd.arg(a);
    }
    cmd.stdout(Stdio::from(out_file.try_clone().expect("clone stdout log")))
        .stderr(Stdio::from(out_file));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // setsid 语义:脱离终端进程组,Ctrl+C 不波及
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS(0x8) | CREATE_NEW_PROCESS_GROUP(0x200)
        cmd.creation_flags(0x0000_0208);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("❌ failed to spawn server: {e}");
            std::process::exit(1);
        }
    };
    write_pidfile(
        &path,
        &PidInfo {
            pid: child.id(),
            port: serve.port,
            host: serve.host.clone(),
            db: serve.database_url.clone(),
            storage: serve.storage.clone(),
            log_dir: serve.log_dir.clone(),
            started_at: now_secs(),
        },
    );

    // 健康等待:端口有响应才认为启动成功(失败 → 杀子进程 + 清 pidfile + 日志尾部)
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if health_ok(&serve.host, serve.port) {
            println!(
                "✅ started (pid {}) → http://{}:{}  (log dir: {}; pidfile: {})",
                child.id(),
                serve.host,
                serve.port,
                serve.log_dir,
                path.display()
            );
            return;
        }
        if child.try_wait().map(|s| s.is_some()).unwrap_or(true) {
            break; // 子进程已退出,不用等超时
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let _ = child.kill();
    let _ = child.wait();
    remove_pidfile(&path);
    eprintln!("❌ server failed to become healthy within 10s — log tail:");
    if let Ok(tail) = std::fs::read_to_string(&out_path) {
        let lines: Vec<&str> = tail.lines().collect();
        for l in lines.iter().rev().take(20).rev() {
            eprintln!("  {l}");
        }
    }
    std::process::exit(1);
}

/// `status`:pidfile → 活性 + cmdline → 健康;`--json` 机器可读
pub fn status(pid_file: Option<&str>, json: bool, port_default: Option<u16>) {
    let port = port_default.unwrap_or(5120);
    let path = pidfile_path(port, pid_file);
    let info = read_pidfile(&path);

    match info {
        None => {
            if health_ok("127.0.0.1", port) {
                emit(
                    json,
                    "running",
                    None,
                    port,
                    "unmanaged (no pidfile — started outside trailer-server start)",
                );
            } else {
                emit(json, "stopped", None, port, "no pidfile");
            }
        }
        Some(info) if process_alive(info.pid) && cmdline_matches(info.pid) => {
            let uptime = (now_secs() - info.started_at).max(0.0) as u64;
            let version = fetch_version(&info.host, info.port);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "state": "running", "managed": true,
                        "pid": info.pid, "port": info.port,
                        "uptime_secs": uptime,
                        "version": version,
                        "db": info.db, "storage": info.storage,
                    })
                );
            } else {
                println!(
                    "🟢 running (pid {}, up {}) — managed",
                    info.pid,
                    fmt_uptime(uptime)
                );
                println!("   url     http://{}:{}", info.host, info.port);
                println!("   db      {} ({})", info.db, info.storage.as_deref().unwrap_or("auto"));
                if let Some(v) = version {
                    println!("   version {v}");
                }
                println!("   stop    trailer-server stop --port {}", info.port);
            }
        }
        Some(info) if process_alive(info.pid) => {
            // 活着但不是 trailer-server → PID 复用,清残留
            remove_pidfile(&path);
            emit(
                json,
                "stopped",
                Some(info.pid),
                port,
                "stale pidfile (pid reused by another process) — cleaned",
            );
        }
        Some(info) => {
            remove_pidfile(&path);
            let _ = info;
            emit(
                json,
                "stopped",
                None,
                port,
                "stale pidfile (process dead) — cleaned",
            );
        }
    }
}

fn emit(json: bool, state: &str, pid: Option<u32>, port: u16, note: &str) {
    if json {
        println!(
            "{}",
            serde_json::json!({ "state": state, "pid": pid, "port": port, "note": note })
        );
    } else {
        let pid_s = pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
        println!("{state} (pid {pid_s}, port {port}) — {note}");
    }
}

/// 扫描缺省 pidfile 目录的全部受管实例(路径升序)
fn managed_paths() -> Vec<PathBuf> {
    let dir = home_dir().join(".trailer-server");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "pid").unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
}

/// 仍在运行的受管实例摘要("端口 (pid pid)"),排除 exclude;无则 None
fn still_running_list(exclude: Option<&PathBuf>) -> Option<String> {
    let items: Vec<String> = managed_paths()
        .into_iter()
        .filter(|p| exclude.map(|x| p != x).unwrap_or(true))
        .filter_map(|p| {
            let info = read_pidfile(&p)?;
            (process_alive(info.pid) && cmdline_matches(info.pid))
                .then(|| format!("{} (pid {})", info.port, info.pid))
        })
        .collect();
    (!items.is_empty()).then(|| items.join(", "))
}

/// `stop` 单实例/全量分发(--all)。
/// 无 pidfile 时不静默退出——列出仍在运行的实例并提示 --all(回答"哪些还活着")。
/// 停止后同样反馈其余仍在运行的实例。
pub fn stop(pid_file: Option<&str>, timeout_secs: u64, port_default: Option<u16>, all: bool) {
    if all {
        stop_all(timeout_secs);
        return;
    }
    let port = port_default.unwrap_or(5120);
    let path = pidfile_path(port, pid_file);
    if !path.exists() {
        println!(
            "no managed instance on port {port} (pidfile {} not found)",
            path.display()
        );
        if let Some(running) = still_running_list(None) {
            println!("still running: {running}");
            println!("tip: `stop --all` stops every instance; `--port N` targets one");
        }
        std::process::exit(1);
    }
    stop_one(&path, timeout_secs);
    // 反馈"哪些还在运行":其余受管实例仍活着的逐个点名
    if let Some(running) = still_running_list(Some(&path)) {
        println!("still running: {running}");
    }
}

/// `stop --all`:逐个优雅停止 + 汇总(停了几家/跳过几家/还剩哪些在跑)
pub fn stop_all(timeout_secs: u64) {
    let paths = managed_paths();
    if paths.is_empty() {
        println!(
            "no managed instances (no pidfiles under {})",
            home_dir().join(".trailer-server").display()
        );
        return;
    }
    println!("stopping {} managed instance(s)...", paths.len());
    let mut stopped = 0usize;
    let mut skipped = 0usize;
    for p in &paths {
        let existed = p.exists();
        stop_one(p, timeout_secs);
        // stop_one 成功会删除 pidfile;失败/跳过路径保留
        match (existed, p.exists()) {
            (true, false) => stopped += 1,
            _ => skipped += 1,
        }
    }
    println!("summary: {stopped} stopped, {skipped} skipped");
    if let Some(r) = still_running_list(None) {
        println!("still running: {r}");
    }
}

/// 对单个 pidfile 执行优雅停止
fn stop_one(path: &PathBuf, timeout_secs: u64) {
    let info = match read_pidfile(path) {
        Some(i) => i,
        None => return,
    };
    if !process_alive(info.pid) {
        remove_pidfile(path);
        println!("⚪ {} stopped (process already dead — stale pidfile cleaned)", info.port);
        return;
    }
    if !cmdline_matches(info.pid) {
        remove_pidfile(path);
        println!(
            "⚠️ stale pidfile (port {}): pid {} 不再是 trailer-server,已清理(未杀进程)",
            info.port, info.pid
        );
        return;
    }

    #[cfg(unix)]
    let sigterm = || unsafe { libc::kill(info.pid as i32, libc::SIGTERM) };
    #[cfg(not(unix))]
    let sigterm = || {
        Command::new("taskkill")
            .args(["/PID", &info.pid.to_string()])
            .output()
            .map(|_| 0)
            .unwrap_or(-1)
    };
    if sigterm() != 0 {
        println!("failed to signal pid {}", info.pid);
        return;
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
    while std::time::Instant::now() < deadline {
        if !process_alive(info.pid) {
            remove_pidfile(path);
            println!("🟢 {} stopped (pid {}, graceful)", info.port, info.pid);
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // 超时强杀(drain 兜底 10s 已过,数据尽力而为)
    #[cfg(unix)]
    unsafe {
        libc::kill(info.pid as i32, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &info.pid.to_string(), "/F"])
            .output();
    }
    std::thread::sleep(Duration::from_millis(500));
    remove_pidfile(path);
    println!("🟡 killed after {timeout_secs}s grace (pid {})", info.pid);
}


/// `logs`:log_dir 下最新一份 `trailer-server.log*`;`-f` 偏移量跟踪轮转
pub fn logs(follow: bool, lines: usize, pid_file: Option<&str>, port_default: Option<u16>) {
    let port = port_default.unwrap_or(5120);
    let path = pidfile_path(port, pid_file);
    let log_dir = read_pidfile(&path)
        .map(|i| PathBuf::from(i.log_dir))
        .unwrap_or_else(|| PathBuf::from("logs"));

    let newest = |dir: &PathBuf| -> Option<PathBuf> {
        let mut best: Option<(SystemTime, PathBuf)> = None;
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("trailer-server.log") {
                if let Ok(meta) = e.metadata() {
                    if let Ok(mtime) = meta.modified() {
                        if best.as_ref().map(|(t, _)| mtime > *t).unwrap_or(true) {
                            best = Some((mtime, e.path()));
                        }
                    }
                }
            }
        }
        best.map(|(_, p)| p)
    };

    let mut file = match newest(&log_dir) {
        Some(f) => f,
        None => {
            println!("no log files under {} (log_dir from pidfile or default)", log_dir.display());
            return;
        }
    };
    print_tail(&file, lines);

    if !follow {
        return;
    }
    println!("── following {} (Ctrl+C to exit) ──", file.display());
    let mut offset = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    loop {
        std::thread::sleep(Duration::from_millis(500));
        match std::fs::metadata(&file) {
            Ok(meta) if meta.len() > offset => {
                if let Ok(mut f) = std::fs::File::open(&file) {
                    use std::io::Seek;
                    let _ = f.seek(std::io::SeekFrom::Start(offset));
                    let mut buf = Vec::new();
                    let _ = f.read_to_end(&mut buf);
                    print!("{}", String::from_utf8_lossy(&buf));
                    offset = meta.len();
                }
            }
            Ok(meta) if meta.len() < offset => {
                // 轮转:换到新文件重读
                offset = 0;
                if let Some(nf) = newest(&log_dir) {
                    file = nf;
                }
            }
            _ => {}
        }
    }
}

fn print_tail(path: &PathBuf, lines: usize) {
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let total = text.lines().count();
            let skip = total.saturating_sub(lines);
            for l in text.lines().skip(skip) {
                println!("{l}");
            }
            if skip > 0 {
                println!("── ({skip} earlier lines omitted, total {total}) ──");
            }
        }
        Err(e) => println!("failed to read {}: {e}", path.display()),
    }
}

// ─── Tests ───
#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _; // try_parse_from 是 trait 方法

    #[test]
    fn pidfile_roundtrip() {
        let dir = std::env::temp_dir().join(format!("trailer-dmn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("5120.pid");
        let info = PidInfo {
            pid: 42,
            port: 5120,
            host: "127.0.0.1".into(),
            db: "trailer.db".into(),
            storage: None,
            log_dir: "logs".into(),
            started_at: now_secs(),
        };
        write_pidfile(&path, &info);
        let back = read_pidfile(&path).unwrap();
        assert_eq!(back.pid, 42);
        assert_eq!(back.port, 5120);
        remove_pidfile(&path);
        assert!(read_pidfile(&path).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn liveness_detects_dead_child() {
        let mut child = Command::new("sleep")
            .arg("0.3")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        assert!(process_alive(pid), "运行中的子进程应判存活");
        std::thread::sleep(Duration::from_millis(600));
        let _ = child.wait();
        assert!(!process_alive(pid), "退出后的子进程应判死亡");
    }

    #[test]
    fn cli_bare_flags_compat_and_start_subcommand() {
        // 旧用法(裸 flag,无子命令)→ cmd=None + serve 参数生效(CI/脚本零破坏)
        let cli = crate::config::Cli::parse_from(["trailer-server", "--port", "5000"]);
        assert!(cli.cmd.is_none());
        assert_eq!(cli.serve.port, 5000);
        // start 子命令:后台语义 + serve 参数透传
        // ⚠️ parse_from 遇非法参数会直接 exit(2) 杀掉测试进程——参数必须合法
        // (服务端 flag 是 --database-url,不是 trailer up 的 --db)
        let cli = crate::config::Cli::parse_from([
            "trailer-server", "start", "--port", "5001", "--database-url", "x.db",
        ]);
        match cli.cmd {
            Some(crate::config::Cmds::Start { pid_file, serve }) => {
                assert!(pid_file.is_none());
                assert_eq!(serve.port, 5001);
                assert_eq!(serve.database_url, "x.db");
            }
            other => panic!("expected Start, got {other:?}"),
        }
        // 非法参数用 try_parse_from 断言(不杀进程)
        assert!(crate::config::Cli::try_parse_from([
            "trailer-server", "start", "--db", "x.db"
        ])
        .is_err());
    }

    #[test]
    fn serve_flags_cover_all_fields() {
        let sa = ServeArgs::parse_from([
            "trailer-server", "--port", "6000", "--host", "0.0.0.0",
            "--database-url", "x.db", "--storage", "file",
            "--data-dir", "dd", "--artifacts-dir", "aa",
            "--frontend-dir", "ff", "--log-dir", "ll", "--api-key", "kk",
        ]);
        let flags = serve_flags(&sa).join(" ");
        for expected in ["--port", "--host", "--database-url", "--storage", "--api-key", "--log-dir"] {
            assert!(flags.contains(expected), "flags 缺 {expected}: {flags}");
        }
        assert!(flags.contains("6000") && flags.contains("x.db"));
    }
}
