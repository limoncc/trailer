/**
 * 重启边界检测(断点续训标记)——与 G2 解耦的纯函数,便于单测。
 *
 * 指纹:同一次训练内按 step 顺序写入的行,wall_time 单调不减;断点续训后
 * upsert 覆盖的新点带新时钟,其后「未被重跑」的旧点(残留幻影行)仍是旧时钟
 * → 相邻两步 wall_time 倒退(wt[i] < wt[i-1])即重启边界的精确指纹。
 * 单写者顺序写入下无假阳性;干净重启(全部旧点被覆盖)不产生倒退,
 * 由 SDK 侧 resume 时写入的 meta/restart 指标另行精确标记。
 */

import type { Row } from './lineFilter';
import { toNum } from './lineFilter';

function finiteNum(v: unknown): number {
  const n = toNum(v);
  return Number.isFinite(n) ? n : NaN;
}

/**
 * 找出重启边界行:按 step 升序(同 series 内)比较相邻 wall_time,
 * 返回 wall_time 相对前一步倒退的原始行(保持输入引用)。
 *
 * @param points 数据行(需含 step 与 wall_time 字段,缺/非法的行跳过)
 * @param seriesField 多系列数据(如 Explore 多 run)按系列分组分别检测,
 *                    跨系列的时钟差异不构成倒退
 */
export function findRestarts<T extends Row>(points: T[], seriesField?: string): T[] {
  if (points.length === 0) return [];

  // 按 (series, step) 归组;step/wall_time 非法的行直接丢弃
  interface Entry {
    row: T;
    series: string;
    step: number;
    wt: number;
  }
  const entries: Entry[] = [];
  for (const row of points) {
    const step = finiteNum(row.step);
    const wt = finiteNum(row.wall_time);
    if (!Number.isFinite(step) || !Number.isFinite(wt)) continue;
    entries.push({ row, series: seriesField ? String(row[seriesField] ?? '') : '_single', step, wt });
  }
  if (entries.length < 2) return [];
  entries.sort((a, b) => (a.series === b.series ? a.step - b.step : a.series < b.series ? -1 : 1));

  const out: T[] = [];
  for (let i = 1; i < entries.length; i++) {
    const prev = entries[i - 1];
    const cur = entries[i];
    if (prev.series !== cur.series) continue; // 跨系列边界不比较
    if (cur.wt < prev.wt) out.push(cur.row);
  }
  return out;
}

// ─── 分段(重启可视化):残留旧点段 vs 当前数据段 ───

export interface RestartSegment<T> {
  /// 该段的连续数据行(step 升序,保持输入引用)
  rows: T[];
  /// 是否残留旧点段(从 wall_time 倒退点开始)——UI 用同 run 色 + 虚线 + 半透明渲染
  stale: boolean;
}

/**
 * 按 wall_time 倒退点把每个系列切成连续段:
 * - 从倒退行开始的段 = 残留旧数据段(stale)——崩溃前写入、重跑未覆盖;
 * - 其余段 = 当前真实数据。
 * 多次断点续训 → 多个 stale 段,样式统一(同 run 色 + 虚线半透明),
 * 不引入新颜色/新系列名,Explore 多 run 对比的色板语义不受影响。
 * 输入顺序不限;行对象保持输入引用。
 */
export function splitByRestarts<T extends Row>(points: T[], seriesField?: string): Array<RestartSegment<T>> {
  if (points.length === 0) return [];

  interface Entry {
    row: T;
    series: string;
    step: number;
    wt: number;
  }
  const entries: Entry[] = [];
  for (const row of points) {
    const step = finiteNum(row.step);
    const wt = finiteNum(row.wall_time);
    if (!Number.isFinite(step) || !Number.isFinite(wt)) continue;
    entries.push({ row, series: seriesField ? String(row[seriesField] ?? '') : '_single', step, wt });
  }
  if (entries.length === 0) return [];
  entries.sort((a, b) => (a.series === b.series ? a.step - b.step : a.series < b.series ? -1 : 1));

  const out: Array<RestartSegment<T>> = [];
  let cur: RestartSegment<T> | null = null;
  let curSeries: string | null = null;
  let prevWt = NaN;
  /// 残留段的"当前时钟天花板":倒退发生前的最后写入时间。
  /// 残留段内的行一旦超过它,说明时钟已爬回当前进度 → 段在此结束。
  let staleCeiling = NaN;
  for (const e of entries) {
    const seriesSwitch = e.series !== curSeries;
    const regression = !seriesSwitch && e.wt < prevWt;
    const staleEscape = cur?.stale === true && e.wt > staleCeiling;
    if (seriesSwitch || regression || staleEscape || !cur) {
      cur = { rows: [e.row], stale: regression };
      out.push(cur);
      curSeries = e.series;
    } else {
      cur.rows.push(e.row);
    }
    if (regression) staleCeiling = prevWt;
    prevWt = e.wt;
  }
  return out;
}

/**
 * 合并两类重启来源,按 step 去重、按 step 升序返回:
 * - rowsFlat:倒退指纹行(残留段起点,wall_time 倒退检测产出);
 * - resumeRows:meta/restart 续写点(SDK 权威重启记录,覆盖干净恢复场景)。
 */
export function unionRestartRows<T extends Row>(
  rowsFlat: T[],
  resumeRows: T[],
): T[] {
  const seen = new Set<number>();
  const out: T[] = [];
  for (const r of [...rowsFlat, ...resumeRows]) {
    const st = toNum(r.step);
    if (!Number.isFinite(st) || seen.has(st)) continue;
    seen.add(st);
    out.push(r);
  }
  return out.sort((a, b) => toNum(a.step) - toNum(b.step));
}
