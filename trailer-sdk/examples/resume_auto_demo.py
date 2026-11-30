"""resume="auto" 两段式断点续训演示(不依赖任何训练框架)。

模拟断点续训:第一段训练到 step 49 崩溃(不 finish,模拟崩溃),
第二段从 checkpoint(step 30)恢复,用 resume="auto" 自动续写同一个 run:
- 确定性 run id 由 (project, name) 派生,无需手工保存 run_id;
- **动态截断**:框架构造期拿不到 checkpoint 步,首个 log 的显式
  global_step 暴露真实重启步(30 ≤ 旧末步 49)——trailer 此刻删除
  step >= 30 的旧数据再落盘,曲线从重启点保持干净(TB 覆盖式效果);
- meta/restart 标记自动落在精确重启步 30。

运行:
    uv run python trailer-sdk/examples/resume_auto_demo.py
    trailer up   # 打开 http://127.0.0.1:5120 查看 run "resume-demo"
"""

import os
import tempfile
import time

from trailer import Tracker

DB = os.path.join(tempfile.mkdtemp(prefix="trailer-resume-demo-"), "demo.db")
PROJECT, NAME = "resume-demo", "attempt-1"

# ── 第一段:训练到 step 49 崩溃(故意不调 finish) ──
t1 = Tracker(project=PROJECT, name=NAME, resume="auto", db_path=DB, auto_collect=False)
print(f"[attempt 1] run_id = {t1.run_id}")
for step in range(50):
    t1.log({"loss": 1.0 / (step + 1), "accuracy": step * 0.01}, step=step)
print("[attempt 1] crashed at step 49 (no finish)")
# 不调 t1.finish() —— 模拟进程崩溃;真实场景中定期 flush 已把数据落库,
# 这里 sleep 等待 flush 线程把崩溃前的数据写入(真实崩溃无需等待)
time.sleep(2.5)

# ── 第二段:从 checkpoint(step 30)恢复,resume="auto" 续写同一 run ──
t2 = Tracker(project=PROJECT, name=NAME, resume="auto", db_path=DB, auto_collect=False)
print(f"[attempt 2] run_id = {t2.run_id} (same: {t1.run_id == t2.run_id})")
print(f"[attempt 2] auto step continues from {t2._step}")
for step in range(30, 80):
    t2.log({"loss": 1.0 / (step + 1), "accuracy": step * 0.01}, step=step)
t2.finish()
print("[attempt 2] finished cleanly at step 79")

# ── 验证:动态截断删掉了 30..49 的崩溃尝试旧数据,曲线干净 ──
import sqlite3

con = sqlite3.connect(DB)
steps = [r[0] for r in con.execute(
    "SELECT step FROM metrics WHERE key='loss' ORDER BY step")]
restart = con.execute(
    "SELECT step FROM metrics WHERE key='restart' AND context='meta'").fetchall()
con.close()
assert steps == list(range(80)), f"30..49 旧数据应被动态截断, got {steps[28:33]}..."
assert restart == [(30,)], f"marker 应落精确重启步 30, got {restart}"
print(f"loss steps: {steps[0]}..{steps[-1]} ({len(steps)} points) — 30..49 崩溃尝试已截断")
print(f"meta/restart marker at step: {restart}")
print("done — run `trailer up` and open project 'resume-demo'")
