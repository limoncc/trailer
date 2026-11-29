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
