import { describe, it, expect, vi, beforeEach } from 'vitest';

vi.mock('@antv/g2', () => {
  const mockChart = { options: vi.fn(), render: vi.fn(), destroy: vi.fn(), on: vi.fn(), emit: vi.fn() };
  return { Chart: vi.fn().mockImplementation(() => mockChart) };
});

import { mount, unmount, tick } from 'svelte';
import type { Chart } from '@antv/g2';
import MetricCard from './MetricCard.svelte';

interface MetricCardProps {
  key: string;
  context: string;
  data: Array<{ step: number; value: number; idx: number; wall_time?: number; series?: string }>;
}

async function optionsOf(props: MetricCardProps) {
  const target = document.createElement('div');
  document.body.appendChild(target);
  const app = mount(MetricCard, { target, props });
  await tick();
  await tick();
  const g2 = await import('@antv/g2');
  const chart = (g2.Chart as unknown as { mock: { results: Array<{ value: Chart }> } }).mock.results.at(-1)?.value;
  const opts = (chart as unknown as { options: { mock: { calls: Array<[Record<string, unknown>]> } } }).options.mock.calls.at(-1)?.[0];
  unmount(app);
  target.remove();
  return opts;
}

/** 断点续训形态:attempt1 旧时钟 0..2 → 续跑重写 3(新时钟) → step4 残留旧点 */
const crashResume = [
  { step: 0, value: 2, idx: 0, wall_time: 1000 },
  { step: 1, value: 1.5, idx: 1, wall_time: 1001 },
  { step: 2, value: 1.2, idx: 2, wall_time: 1002 },
  { step: 3, value: 1.4, idx: 3, wall_time: 2002 },
  { step: 4, value: 1.0, idx: 4, wall_time: 1003 },
];

describe('MetricCard — restart markers', () => {
  beforeEach(() => vi.clearAllMocks());

  it('keeps wall_time in chart data and injects lineX at the regression', async () => {
    const opts = await optionsOf({ key: 'loss', context: '', data: crashResume });
    // ① 数据行必须携带 wall_time(LineChart 检测的输入;此前映射时被丢弃)
    const rows = opts!.data as Array<Record<string, unknown>>;
    expect(rows.some((r) => 'wall_time' in r)).toBe(true);
    // ② view+children 形态 + lineX 标在倒退点的 step 位置
    expect(opts!.type).toBe('view');
    const lineX = (opts!.children as Array<Record<string, unknown>>).find(
      (c) => c.type === 'lineX'
    );
    expect(lineX).toBeDefined();
    expect(lineX!.data).toEqual([4]);
  });

  it('no lineX for monotonic wall_time', async () => {
    const opts = await optionsOf({
      key: 'loss',
      context: '',
      data: [
        { step: 0, value: 2, idx: 0, wall_time: 1000 },
        { step: 1, value: 1.5, idx: 1, wall_time: 2000 },
      ],
    });
    expect(opts!.type).toBe('line');
  });

  it('no lineX when data has no wall_time at all', async () => {
    const opts = await optionsOf({
      key: 'loss',
      context: '',
      data: [
        { step: 0, value: 2, idx: 0 },
        { step: 1, value: 1.5, idx: 1 },
      ],
    });
    expect(opts!.type).toBe('line');
  });
});
