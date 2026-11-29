"""resume="auto" 两段式续训演示(不依赖任何训练框架)。

模拟断点续训:第一段训练到一半退出(不 finish,模拟崩溃),
第二段用 resume="auto" 自动续写同一个 run——确定性 run id 由
(project, name) 派生,无需手工保存 run_id。同 step 重写按 last-write-wins
覆盖;续写时自动写一条 meta/restart 重启标记。

运行:
    uv run python trailer-sdk/examples/resume_auto_demo.py
    trailer up   # 打开 http://127.0.0.1:5120 查看 run "resume-demo"
"""

import os
import tempfile

from trailer import Tracker

DB = os.path.join(tempfile.mkdtemp(prefix="trailer-resume-demo-"), "demo.db")
PROJECT, NAME = "resume-demo", "attempt-1"

# ── 第一段:训练到 step 50 崩溃(故意不调 finish) ──
t1 = Tracker(project=PROJECT, name=NAME, resume="auto", db_path=DB, auto_collect=False)
print(f"[attempt 1] run_id = {t1.run_id}")
for step in range(50):
    t1.log({"loss": 1.0 / (step + 1), "accuracy": step * 0.01}, step=step)
print("[attempt 1] crashed at step 49 (no finish)")
# 不调 t1.finish() —— 模拟进程崩溃;真实场景中定期 flush 已把数据落库,
# 这里 sleep 等待 flush 线程把崩溃前的数据写入(真实崩溃无需等待)
import time
time.sleep(2.5)

# ── 第二段:从 checkpoint(step 30)恢复,resume="auto" 续写同一 run ──
t2 = Tracker(project=PROJECT, name=NAME, resume="auto", db_path=DB, auto_collect=False)
print(f"[attempt 2] run_id = {t2.run_id} (same: {t1.run_id == t2.run_id})")
print(f"[attempt 2] auto step continues from {t2._step}")
for step in range(50, 80):
    t2.log({"loss": 1.0 / (step + 1), "accuracy": step * 0.01}, step=step)
t2.finish()
print("[attempt 2] finished cleanly at step 79")

# ── 验证:两条 attempt 的数据在同一个 run 里,曲线连续 ──
import sqlite3

con = sqlite3.connect(DB)
steps = [r[0] for r in con.execute(
    "SELECT step FROM metrics WHERE key='loss' ORDER BY step")]
restart = con.execute(
    "SELECT step FROM metrics WHERE key='restart' AND context='meta'").fetchall()
con.close()
print(f"loss steps: {steps[0]}..{steps[-1]} ({len(steps)} points)")
print(f"meta/restart marker at step: {restart}")
print("done — run `trailer up` and open project 'resume-demo'")
