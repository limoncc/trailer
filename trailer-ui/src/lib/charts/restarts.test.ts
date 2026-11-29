import { describe, it, expect } from 'vitest';
import { findRestarts } from './restarts';

/** 断点续训后的典型序列:重启点(upsert 新值)带新时钟,其后未重跑的旧点仍是旧时钟
 *  → 按 step 排序后 wall_time 出现倒退 = 重启边界的精确指纹。 */
const crashResume = [
  { step: 0, value: 1.0, wall_time: 1000 },
  { step: 1, value: 0.9, wall_time: 1010 },
  { step: 2, value: 0.8, wall_time: 1020 }, // 崩溃前最后写入
  // 进程崩溃,recover 后从 checkpoint 重跑 step 2(upsert 覆盖,新时钟)
  { step: 2, value: 0.82, wall_time: 5000 }, // 注意:M2 upsert 后同 step 只有一行,
  { step: 3, value: 0.7, wall_time: 5010 },
  // 但若新尝试提前再崩,step 4 保留旧时钟 → 出现倒退
  { step: 4, value: 0.6, wall_time: 1030 },
];

describe('findRestarts', () => {
  it('returns empty for continuous series', () => {
    const pts = [
      { step: 0, wall_time: 100 },
      { step: 1, wall_time: 200 },
      { step: 2, wall_time: 300 },
    ];
    expect(findRestarts(pts)).toEqual([]);
  });

  it('returns empty for empty input', () => {
    expect(findRestarts([])).toEqual([]);
  });

  it('flags row after wall_time regression', () => {
    const pts = [
      { step: 0, wall_time: 1000 },
      { step: 1, wall_time: 1010 },
      { step: 2, wall_time: 5000 }, // 新 attempt 起点(时钟前跳不标志重启)
      { step: 3, wall_time: 1030 }, // 倒退 → 这是残留旧点,重启边界在其前一步
      { step: 4, wall_time: 5010 }, // 又前跳(第二次 attempt 的正常推进? 视为重启)
    ];
    const out = findRestarts(pts);
    // 只把「比前一步时钟早」的行判为边界:step3(1030 < 5000)与 step4(5010 > 1030 不算)
    expect(out.map((r) => r.step)).toEqual([3]);
  });

  it('crash-resume: marker lands on the stale row after the overwritten restart point', () => {
    const out = findRestarts(crashResume);
    expect(out.map((r) => r.step)).toEqual([4]);
  });

  it('detects multiple restarts', () => {
    const pts = [
      { step: 0, wall_time: 100 },
      { step: 1, wall_time: 50 }, // 倒退 1
      { step: 2, wall_time: 60 },
      { step: 3, wall_time: 20 }, // 倒退 2
    ];
    expect(findRestarts(pts).map((r) => r.step)).toEqual([1, 3]);
  });

  it('groups by series when seriesField given', () => {
    const pts = [
      { step: 0, wall_time: 100, run: 'a' },
      { step: 1, wall_time: 200, run: 'b' }, // 跨系列不比较
      { step: 2, wall_time: 300, run: 'a' },
      { step: 3, wall_time: 50, run: 'b' }, // b 内倒退
    ];
    expect(findRestarts(pts, 'run').map((r) => r.step)).toEqual([3]);
  });

  it('tolerates missing/invalid step or wall_time rows', () => {
    const pts = [
      { step: 0, wall_time: 100 },
      { step: 1 }, // 缺 wall_time → 跳过
      { step: NaN, wall_time: 200 }, // 非法 step → 跳过
      { step: 2, wall_time: 'bad' }, // 非法时间 → 跳过
      { step: 3, wall_time: 300 },
      { step: 4, wall_time: 50 }, // 倒退
    ];
    expect(findRestarts(pts).map((r) => r.step)).toEqual([4]);
  });

  it('does not mutate input order', () => {
    const pts = [
      { step: 5, wall_time: 300 },
      { step: 1, wall_time: 100 },
      { step: 9, wall_time: 20 },
    ];
    findRestarts(pts);
    expect(pts.map((p) => p.step)).toEqual([5, 1, 9]);
  });

  it('returns the original row objects', () => {
    const row = { step: 1, wall_time: 50 };
    const out = findRestarts([
      { step: 0, wall_time: 100 },
      row,
    ]);
    expect(out).toEqual([row]);
  });
});

import { splitByRestarts } from './restarts';

describe('splitByRestarts', () => {
  const crashRows = [
    { step: 0, value: 2, wall_time: 1000, run: 'a' },
    { step: 1, value: 1.5, wall_time: 1001, run: 'a' },
    { step: 2, value: 1.2, wall_time: 2002, run: 'a' }, // 续跑重写(新时钟)
    { step: 3, value: 1.0, wall_time: 1003, run: 'a' }, // 残留旧点 → 倒退
    { step: 4, value: 0.9, wall_time: 1004, run: 'a' },
  ];

  it('splits stale tail into its own segment', () => {
    const segs = splitByRestarts(crashRows);
    expect(segs.map((s) => s.stale)).toEqual([false, true]);
    expect(segs[0].rows.map((r) => r.step)).toEqual([0, 1, 2]);
    expect(segs[1].rows.map((r) => r.step)).toEqual([3, 4]);
  });

  it('no restarts → single current segment', () => {
    const segs = splitByRestarts([
      { step: 0, wall_time: 100 },
      { step: 1, wall_time: 200 },
    ]);
    expect(segs.length).toBe(1);
    expect(segs[0].stale).toBe(false);
  });

  it('multiple restarts → multiple stale segments', () => {
    const rows = [
      { step: 0, wall_time: 100 },
      { step: 1, wall_time: 50 }, // 倒退 1
      { step: 2, wall_time: 300 },
      { step: 3, wall_time: 200 }, // 倒退 2
      { step: 4, wall_time: 400 },
    ];
    const segs = splitByRestarts(rows);
    expect(segs.map((s) => s.stale)).toEqual([false, true, false, true, false]);
    expect(segs[1].rows.map((r) => r.step)).toEqual([1]);
    expect(segs[3].rows.map((r) => r.step)).toEqual([3]);
  });

  it('groups by series', () => {
    const rows = [
      { step: 0, wall_time: 100, run: 'a' },
      { step: 0, wall_time: 500, run: 'b' },
      { step: 1, wall_time: 20, run: 'b' }, // b 系列内部倒退
      { step: 1, wall_time: 200, run: 'a' },
    ];
    const segs = splitByRestarts(rows, 'run');
    const bSegs = segs.filter((s) => s.stale);
    expect(bSegs.length).toBe(1);
    expect(bSegs[0].rows[0].run).toBe('b');
  });

  it('stale segment ends when clock climbs back above pre-restart level', () => {
    const rows = [
      { step: 0, wall_time: 100 },
      { step: 1, wall_time: 101 },
      { step: 2, wall_time: 40 }, // 倒退 → 残留段开始(ceiling=101)
      { step: 3, wall_time: 60 }, // 仍 < 101 → 同段
      { step: 4, wall_time: 150 }, // > 101 → 段结束,回到当前数据
    ];
    const segs = splitByRestarts(rows);
    expect(segs.map((s) => s.stale)).toEqual([false, true, false]);
    expect(segs[1].rows.map((r) => r.step)).toEqual([2, 3]);
    expect(segs[2].rows.map((r) => r.step)).toEqual([4]);
  });

  it('empty input', () => {
    expect(splitByRestarts([])).toEqual([]);
  });
});
