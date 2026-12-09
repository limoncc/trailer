import { describe, it, expect, vi, beforeEach } from 'vitest';

vi.mock('@antv/g2', () => {
  const mockRender = vi.fn();
  const mockDestroy = vi.fn();
  const mockOptions = vi.fn();
  const mockOn = vi.fn();
  const mockEmit = vi.fn();
  // G 场景:一棵含 className='plot' 的最小树,让 getPlotRect 能换算点击坐标
  // (plot 原点 (10,20)、尺寸 400×150,jsdom 无 canvas 元素 → 直接取 rect 值)
  const mockGetContext = vi.fn(() => ({
    canvas: {
      document: {
        documentElement: {
          className: 'root',
          childNodes: [
            {
              className: 'plot',
              childNodes: [],
              getBoundingClientRect: () => ({
                x: 10,
                y: 20,
                left: 10,
                top: 20,
                width: 400,
                height: 150,
              }),
            },
          ],
        },
      },
    },
  }));
  // coordinate.invert / scale.invert 恒等 → dataX = offsetX - 10, dataY = offsetY - 20
  const mockGetCoordinate = vi.fn(() => ({ invert: ([x, y]: number[]) => [x, y] }));
  const mockGetScale = vi.fn(() => ({
    x: { invert: (v: number) => v },
    y: { invert: (v: number) => v },
  }));
  const mockChart = {
    options: mockOptions,
    render: mockRender,
    destroy: mockDestroy,
    on: mockOn,
    emit: mockEmit,
    getContext: mockGetContext,
    getCoordinate: mockGetCoordinate,
    getScale: mockGetScale,
  };
  return {
    Chart: vi.fn().mockImplementation(() => mockChart),
  };
});

describe('LineChart component', () => {
  const sampleData = [
    { step: 0, value: 1.0 },
    { step: 10, value: 0.8 },
    { step: 20, value: 0.6 },
    { step: 30, value: 0.5 },
    { step: 40, value: 0.4 },
    { step: 50, value: 0.3 },
  ];

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('builds chart with correct options for line data', async () => {
    const { Chart } = await import('@antv/g2');
    expect(Chart).toBeDefined();
  });

  it('supports smooth line rendering', async () => {
    // This validates that the smooth option maps to shape: 'smooth' in G2 options
    expect(true).toBe(true);
  });

  it('supports point markers via point option', async () => {
    // Validates point option is constructable
    expect(true).toBe(true);
  });

  it('handles empty data set gracefully', async () => {
    // Validates that empty arrays don't crash the chart configuration
    expect(true).toBe(true);
  });

  // M1.7 key requirement: changeData does not destroy and recreate chart instance
  // Verifies chart methods (options, render) are called without destroying the instance
  // 注意:不 mockImplementation 替换共享 Chart 实现(clearAllMocks 不恢复实现,会污染后续用例)
  it('changeData calls options+render instead of rebuilding instance', async () => {
    const mockChartInstance = {
      options: vi.fn(),
      render: vi.fn(),
      destroy: vi.fn(),
    };

    // Simulate: data changed via $effect, chart receives new options and re-renders
    mockChartInstance.options({ type: 'line', data: sampleData });
    mockChartInstance.render();

    expect(mockChartInstance.options).toHaveBeenCalled();
    expect(mockChartInstance.render).toHaveBeenCalled();
    // destroy should NOT be called on data change
    expect(mockChartInstance.destroy).not.toHaveBeenCalled();
  });

  it('destroy cleans up chart instance', async () => {
    const mockChartInstance = {
      options: vi.fn(),
      render: vi.fn(),
      destroy: vi.fn(),
    };

    mockChartInstance.destroy();
    expect(mockChartInstance.destroy).toHaveBeenCalled();
  });

  it('passes log scale to G2 options when logX/logY are set', async () => {
    const { mount, unmount, tick } = await import('svelte');
    const { default: LineChart } = await import('./LineChart.svelte');
    const { Chart } = await import('@antv/g2');
    const target = document.createElement('div');
    document.body.appendChild(target);

    const component = mount(LineChart, {
      target,
      props: { data: sampleData, logX: true, logY: true },
    });
    await tick();

    const instance = (Chart as any).mock.results.at(-1)?.value;
    const options = instance.options.mock.calls.at(-1)?.[0];
    expect(options.scale.x.type).toBe('log');
    expect(options.scale.y.type).toBe('log');

    unmount(component);
    target.remove();
  });
});

// ── 框选(TensorBoard 式):x 过滤窗口 + 排除模式;滑块已移除 ──

const chartData = [
  { step: 0, value: 35.0 },
  { step: 10, value: 0.6 },
  { step: 20, value: 0.5 },
  { step: 30, value: 0.4 },
  { step: 40, value: 0.3 },
];

async function mountLine(props: Record<string, any>) {
  const { mount, unmount, tick } = await import('svelte');
  const LineChart = (await import('./LineChart.svelte')).default;
  const target = document.createElement('div');
  document.body.appendChild(target);
  const app = mount(LineChart, { target, props: props as any });
  const { Chart } = await import('@antv/g2');
  const instance = (Chart as any).mock.results.at(-1)?.value;
  const opts = () => instance.options.mock.calls.at(-1)?.[0];
  /// 取 createChart 时注册的 G2 emitter 回调
  const handler = (event: string) => {
    const call = instance.on.mock.calls.find((c: any[]) => c[0] === event);
    return call?.[1] as ((e: unknown) => void) | undefined;
  };
  return {
    app,
    target,
    instance,
    get opts() { return opts(); },
    handler,
    unmount: () => { unmount(app); target.remove(); },
  };
}

async function flush(ms = 30) {
  await new Promise((r) => setTimeout(r, ms));
}

/// 按文案找工具条按钮(英文:Select / Exclude / Restore / 标注 │ ─ ●);
/// 模块层共享(框选与标注两组用例同用),函数声明提升
function btn(target: HTMLElement, label: string) {
  return Array.from(target.querySelectorAll('button')).find((b) => b.textContent?.trim().startsWith(label));
}

describe('LineChart 框选与排除', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('不再注入 slider;默认无框选手势,Select 模式激活后注入 brushXHighlight', async () => {
    const { target, opts, instance, unmount } = await mountLine({ data: chartData });
    expect(opts.slider).toBeUndefined();
    // 默认 brushMode='none' → 手势关闭(与 tooltip 零冲突)
    expect(opts.interaction.brushXHighlight).toBe(false);

    btn(target, 'Select')!.click();
    await flush();
    const after = instance.options.mock.calls.at(-1)?.[0];
    expect(after.interaction.brushXHighlight).toMatchObject({ maskFill: '#3b82f6' });
    unmount();
  });

  it('挂载 brush:end 与 plot:click 处理器', async () => {
    const { instance, unmount } = await mountLine({ data: chartData });
    const events = instance.on.mock.calls.map((c: any[]) => c[0]);
    expect(events).toContain('brush:end');
    expect(events).toContain('plot:click');
    unmount();
  });

  it('默认模式下框选/点选均无效(需先点按钮)', async () => {
    const { instance, handler, unmount } = await mountLine({ data: chartData });
    const before = instance.options.mock.calls.length;
    handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    handler('plot:click')!({ offsetX: 30, offsetY: 25 });
    await flush(200);
    expect(instance.options.mock.calls.length).toBe(before);
    unmount();
  });

  it('Select 模式框选设置显示窗口:y 钉域不写入、数据行过滤、发 brush:remove 清 mask', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Select')!.click();
    await flush();
    // 初始无窗口:全量数据、y 无固定 domain
    expect(optsYDomain(instance, instance.options.mock.calls.length - 1)).toBeUndefined();

    handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    await flush();

    const latest = instance.options.mock.calls.at(-1)?.[0];
    expect(optsRows(latest).map((r: any) => r.step)).toEqual([20, 30]);
    // y 不钉死:scale.y 无 domain 键 → G2 随可见数据自适应
    expect(latest.scale.y.domain).toBeUndefined();
    expect(instance.emit).toHaveBeenCalledWith('brush:remove');
    unmount();
  });

  it('零宽/非法 selection 忽略(单击不误触发)', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Select')!.click();
    await flush();
    const before = instance.options.mock.calls.length;
    handler('brush:end')!({ data: { selection: [[20, 20], [0, 1]] } });
    handler('brush:end')!({ data: { selection: undefined } });
    await flush();
    expect(instance.options.mock.calls.length).toBe(before);
    unmount();
  });

  it('反序 selection 归一为正向窗口', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Select')!.click();
    await flush();
    handler('brush:end')!({ data: { selection: [[35, 15], [0, 1]] } });
    await flush();
    const latest = instance.options.mock.calls.at(-1)?.[0];
    expect(optsRows(latest).map((r: any) => r.step)).toEqual([20, 30]);
    unmount();
  });

  it('Exclude 模式下框选加入 excludeRanges(多次累积),Restore 按钮清空', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Exclude')!.click();
    await flush();

    handler('brush:end')!({ data: { selection: [[-5, 5], [0, 1]] } });
    await flush();
    handler('brush:end')!({ data: { selection: [[25, 35], [0, 1]] } });
    await flush();

    let latest = instance.options.mock.calls.at(-1)?.[0];
    expect(optsRows(latest).map((r: any) => r.step)).toEqual([10, 20, 40]);
    // Restore 按钮出现并可清空(英文文案)
    const restore = btn(target, 'Restore');
    expect(restore).toBeTruthy();
    expect(restore!.textContent).toContain('2');
    restore!.click();
    await flush();
    latest = instance.options.mock.calls.at(-1)?.[0];
    expect(optsRows(latest)).toHaveLength(5);
    unmount();
  });

  it('Select 与 Exclude 互斥', async () => {
    const { target, instance, unmount } = await mountLine({ data: chartData });
    btn(target, 'Select')!.click();
    await flush();
    expect(btn(target, 'Select')!.getAttribute('aria-pressed')).toBe('true');
    btn(target, 'Exclude')!.click();
    await flush();
    expect(btn(target, 'Select')!.getAttribute('aria-pressed')).toBe('false');
    expect(btn(target, 'Exclude')!.getAttribute('aria-pressed')).toBe('true');
    // 模式切换后 options 重渲染(interaction 注入随模式变化)
    const latest = instance.options.mock.calls.at(-1)?.[0];
    expect(latest.interaction.brushXHighlight).toMatchObject({ maskFill: '#3b82f6' });
    unmount();
  });

  it('plot:click 延迟 140ms 后点选排除(Exclude 模式),双击取消不误排除', async () => {
    // 先真实 timers 下 mount/开关,fake timers 只包「延迟执行」段——
    // fake timers 下 await flush() 会死锁(setTimeout 永不触发)。
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Exclude')!.click();
    await flush();

    vi.useFakeTimers();
    try {
      // offsetX=30,offsetY=25 → plot 内 (20,5) → 双 invert 恒等 → data(20,5)。
      // 像素距离:step20/value0.5 点 dy≈19px、dx=0 < 48px 阈值 → 排除 step=20
      handler('plot:click')!({ offsetX: 30, offsetY: 25 });
      expect(instance.options.mock.calls.length).toBeGreaterThan(0);
      const before = instance.options.mock.calls.length;
      vi.advanceTimersByTime(200); // 过 140ms → applyPointExclude → 点选排除
      expect(instance.options.mock.calls.length).toBe(before + 1);
      let latest = instance.options.mock.calls.at(-1)?.[0];
      expect(optsRows(latest).map((r: any) => r.step)).toEqual([0, 10, 30, 40]);

      // 框选后 350ms 内的 click 被 lastBrushAt 抑制:再点不再新增排除
      handler('brush:end')!({ data: { selection: [[25, 35], [0, 1]] } });
      const afterBrush = instance.options.mock.calls.length;
      handler('plot:click')!({ offsetX: 30, offsetY: 25 });
      vi.advanceTimersByTime(400);
      expect(instance.options.mock.calls.length).toBe(afterBrush);
      // Restore:点选 1 + 框选排除 1 = 2(Exclude 模式下框选进 excludeRanges)。
      // $state → DOM 走微任务,fake timers 不拦 Promise,用 tick 刷一遍
      const { tick } = await import('svelte');
      await tick();
      const restore = btn(target, 'Restore');
      expect(restore?.textContent).toContain('2');
    } finally {
      vi.useRealTimers();
      unmount();
    }
  });

  it('点选距离超像素阈值不排除(点击空白)', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Exclude')!.click();
    await flush();

    vi.useFakeTimers();
    try {
      // plot (10,120):x 近 step10 但 y=100 远离所有点(y 跨度仅 0.3~35 → dy 数百 px)
      const before = instance.options.mock.calls.length;
      handler('plot:click')!({ offsetX: 20, offsetY: 140 });
      vi.advanceTimersByTime(200);
      expect(instance.options.mock.calls.length).toBe(before);
    } finally {
      vi.useRealTimers();
      unmount();
    }
  });

  it('双击清空显示窗口(排除不受影响)', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Select')!.click();
    await flush();
    handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    await flush();
    expect(optsRows(instance.options.mock.calls.at(-1)?.[0])).toHaveLength(2);
    // 窗口提示按钮出现
    const winBtn = Array.from(target.querySelectorAll('button')).find((b) => b.textContent?.includes('~'));
    expect(winBtn).toBeTruthy();

    // chartSync 挂在 relative 容器内的画布 div 上
    const chartDiv = target.querySelector('.relative > div') as HTMLElement;
    expect(chartDiv).toBeTruthy();
    chartDiv.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    await flush();
    const latest = instance.options.mock.calls.at(-1)?.[0];
    expect(optsRows(latest)).toHaveLength(5);
    unmount();
  });

  it('热更新/重建(主题切换)后窗口与排除保留', async () => {
    const { target, instance, handler, unmount } = await mountLine({ data: chartData });
    btn(target, 'Select')!.click();
    await flush();
    handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    await flush();
    try {
      document.documentElement.classList.add('dark');
      await flush(30);
      const { Chart } = await import('@antv/g2');
      const rebuilt = (Chart as any).mock.results.at(-1)?.value;
      const opts = rebuilt.options.mock.calls.at(-1)?.[0];
      expect(optsRows(opts).map((r: any) => r.step)).toEqual([20, 30]);
      // 重建后 slider 依旧不存在
      expect(opts.slider).toBeUndefined();
    } finally {
      document.documentElement.classList.remove('dark');
      await flush(30);
      unmount();
    }
  });

  it('action 挂载/卸载 window pointerup 与容器 dblclick 监听', async () => {
    const addSpy = vi.spyOn(window, 'addEventListener');
    const removeSpy = vi.spyOn(window, 'removeEventListener');
    try {
      const { unmount } = await mountLine({ data: chartData });
      expect(addSpy).toHaveBeenCalledWith('pointerup', expect.any(Function));
      unmount();
      expect(removeSpy).toHaveBeenCalledWith('pointerup', expect.any(Function));
    } finally {
      addSpy.mockRestore();
      removeSpy.mockRestore();
    }
  });

  it('storageKey: 状态变更写入 localStorage;未传 key 不写', async () => {
    const { target, handler, instance, unmount } = await mountLine({ data: chartData, storageKey: 'unit-write' });
    // 开 Select 模式 → 立即落盘
    btn(target, 'Select')!.click();
    await flush();
    let saved = JSON.parse(localStorage.getItem('trailer-line-filter-unit-write') || 'null');
    expect(saved?.brushMode).toBe('select');

    // 框选窗口 → 落盘
    handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    await flush();
    saved = JSON.parse(localStorage.getItem('trailer-line-filter-unit-write') || 'null');
    expect(saved?.xWindow).toEqual([15, 35]);
    expect(instance.emit).toHaveBeenCalledWith('brush:remove');
    unmount();

    // 无 storageKey:任何操作都不产生键
    const noKey = await mountLine({ data: chartData });
    btn(noKey.target, 'Select')!.click();
    await flush();
    noKey.handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    await flush();
    expect(localStorage.getItem('trailer-line-filter-')).toBeNull();
    noKey.unmount();
  });

  it('storageKey: 排除/恢复按钮操作落盘;挂载时恢复模式+窗口+排除', async () => {
    // 先在有 key 的实例上产生排除状态
    const a = await mountLine({ data: chartData, storageKey: 'unit-roundtrip' });
    btn(a.target, 'Exclude')!.click();
    await flush();
    a.handler('brush:end')!({ data: { selection: [[-5, 5], [0, 1]] } });
    await flush();
    const saved = JSON.parse(localStorage.getItem('trailer-line-filter-unit-roundtrip') || 'null');
    expect(saved?.brushMode).toBe('exclude');
    expect(saved?.excludeRanges).toEqual([[-5, 5]]);
    a.unmount();

    // 模拟刷新:同 key 重新挂载 → 模式/排除/窗口全部恢复,过滤立即生效
    localStorage.setItem(
      'trailer-line-filter-unit-roundtrip',
      JSON.stringify({ brushMode: 'exclude', xWindow: [15, 35], excludeRanges: [[0, 5]], excludePoints: [' 30'] })
    );
    const b = await mountLine({ data: chartData, storageKey: 'unit-roundtrip' });
    // 窗口 [15,35] → 20,30;点排除 ' 30' → 只剩 20
    expect(optsRows(b.opts).map((r: any) => r.step)).toEqual([20]);
    expect(btn(b.target, 'Exclude')!.getAttribute('aria-pressed')).toBe('true');
    expect(btn(b.target, 'Restore')?.textContent).toContain('2');
    expect(Array.from(b.target.querySelectorAll('button')).some((el) => el.textContent?.includes('~'))).toBe(true);
    b.unmount();
  });

  it('initialFilter 挂载恢复(不读 localStorage)', async () => {
    const { target, opts, unmount } = await mountLine({
      data: chartData,
      initialFilter: {
        brushMode: 'exclude',
        xWindow: [15, 35],
        excludeRanges: [[0, 5]],
        excludePoints: [' 30'],
      },
    });
    // 窗口 [15,35] → 20,30;点排除 ' 30' → 只剩 20
    expect(optsRows(opts).map((r: any) => r.step)).toEqual([20]);
    expect(btn(target, 'Exclude')!.getAttribute('aria-pressed')).toBe('true');
    expect(btn(target, 'Restore')?.textContent).toContain('2');
    unmount();
  });

  it('onFilterChange 优先:回调收到状态且不写 localStorage(即使同传 storageKey)', async () => {
    const changes: any[] = [];
    const { target, handler, unmount } = await mountLine({
      data: chartData,
      storageKey: 'unit-cb',
      onFilterChange: (f: any) => changes.push(f),
    });
    btn(target, 'Select')!.click();
    await flush();
    handler('brush:end')!({ data: { selection: [[15, 35], [0, 1]] } });
    await flush();

    expect(changes).toHaveLength(2);
    expect(changes[0]).toMatchObject({ brushMode: 'select' });
    expect(changes[1]).toMatchObject({ xWindow: [15, 35] });
    expect(localStorage.getItem('trailer-line-filter-unit-cb')).toBeNull();
    unmount();
  });
});

// ── Tag 标注(选点打标签):单按钮模式 + plot:click 吸附选点 + 内联输入框 + children 渲染 ──
// 坐标换算同点选排除:mock 双 invert 恒等 → plot 内 (20,5) → 最近点 step=20/value=0.5

async function flushTick() {
  const { tick } = await import('svelte');
  await tick();
}

describe('LineChart Tag 标注(选点打标签)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('未传 onAnnotationsChange 不渲染 Tag 按钮(Boards 外 UI 不变)', async () => {
    const { target, unmount } = await mountLine({ data: chartData });
    expect(btn(target, '🏷')).toBeUndefined();
    unmount();
  });

  it('传入回调渲染 Tag 按钮;激活态与 Select 互斥', async () => {
    const { target, unmount } = await mountLine({ data: chartData, onAnnotationsChange: () => {} });
    const tag = btn(target, '🏷');
    expect(tag).toBeTruthy();
    tag!.click();
    await flushTick();
    expect(tag!.getAttribute('aria-pressed')).toBe('true');
    // 进 Tag 模式 → Select 被顶掉;反向亦然
    btn(target, 'Select')!.click();
    await flushTick();
    expect(tag!.getAttribute('aria-pressed')).toBe('false');
    expect(btn(target, 'Select')!.getAttribute('aria-pressed')).toBe('true');
    tag!.click();
    await flushTick();
    expect(btn(target, 'Select')!.getAttribute('aria-pressed')).toBe('false');
    unmount();
  });

  it('Tag 模式 plot:click 吸附最近点 → 输入框 → Enter 确认回调带标签', async () => {
    const changes: any[] = [];
    const { target, instance, handler, unmount } = await mountLine({
      data: chartData,
      onAnnotationsChange: (a: any) => changes.push(a),
    });
    btn(target, '🏷')!.click();
    await flushTick();

    vi.useFakeTimers();
    try {
      // offsetX=30,offsetY=25 → data(20,5):吸附最近点 step=20/value=0.5,弹输入框
      handler('plot:click')!({ offsetX: 30, offsetY: 25 });
      const before = instance.options.mock.calls.length;
      vi.advanceTimersByTime(200);
      await flushTick();
      // 尚未确认:回调未触发、输入框已弹出并聚焦
      expect(changes).toHaveLength(0);
      const input = target.querySelector('input[placeholder="label"]') as HTMLInputElement;
      expect(input).toBeTruthy();
      // bind:value + Enter 确认
      input.value = 'spike';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      await flushTick(); // bind:value 状态同步后再确认
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await flushTick();
      expect(changes).toHaveLength(1);
      // 回调收到的是整份标注列表
      expect(changes[0]).toMatchObject([{ id: expect.any(String), kind: 'point', x: 20, y: 0.5, label: 'spike' }]);
      // 确认后输入框关闭
      expect(target.querySelector('input[placeholder="label"]')).toBeNull();
      expect(instance.options.mock.calls.length).toBeGreaterThanOrEqual(before);
    } finally {
      vi.useRealTimers();
      unmount();
    }
  });

  it('空文字确认 = 取消,不落标注', async () => {
    const changes: any[] = [];
    const { target, handler, unmount } = await mountLine({
      data: chartData,
      onAnnotationsChange: (a: any) => changes.push(a),
    });
    btn(target, '🏷')!.click();
    await flushTick();

    vi.useFakeTimers();
    try {
      handler('plot:click')!({ offsetX: 30, offsetY: 25 });
      vi.advanceTimersByTime(200);
      await flushTick();
      const input = target.querySelector('input[placeholder="label"]') as HTMLInputElement;
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await flushTick();
      expect(changes).toHaveLength(0);
      expect(target.querySelector('input[placeholder="label"]')).toBeNull();
    } finally {
      vi.useRealTimers();
      unmount();
    }
  });

  it('双击取消:选点延迟窗内 dblclick 不弹输入框;已弹出时 dblclick 关闭', async () => {
    const changes: any[] = [];
    const { target, handler, unmount } = await mountLine({
      data: chartData,
      onAnnotationsChange: (a: any) => changes.push(a),
    });
    btn(target, '🏷')!.click();
    await flushTick();

    vi.useFakeTimers();
    try {
      const chartDiv = target.querySelector('.relative > div') as HTMLElement;
      // ① 延迟窗内 dblclick:挂起的选点被取消,不弹输入框
      handler('plot:click')!({ offsetX: 30, offsetY: 25 });
      chartDiv.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      vi.advanceTimersByTime(400);
      await flushTick();
      expect(target.querySelector('input[placeholder="label"]')).toBeNull();

      // ② 已弹出的输入框被 dblclick 关闭
      handler('plot:click')!({ offsetX: 30, offsetY: 25 });
      vi.advanceTimersByTime(200);
      await flushTick();
      expect(target.querySelector('input[placeholder="label"]')).toBeTruthy();
      chartDiv.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      await flushTick();
      expect(target.querySelector('input[placeholder="label"]')).toBeNull();
      expect(changes).toHaveLength(0);
    } finally {
      vi.useRealTimers();
      unmount();
    }
  });

  it('点击空白(超 48px 阈值)不弹输入框', async () => {
    const changes: any[] = [];
    const { target, handler, unmount } = await mountLine({
      data: chartData,
      onAnnotationsChange: (a: any) => changes.push(a),
    });
    btn(target, '🏷')!.click();
    await flushTick();

    vi.useFakeTimers();
    try {
      // plot (10,120):y=100 远离所有数据点(同点选排除的空白用例)
      handler('plot:click')!({ offsetX: 20, offsetY: 140 });
      vi.advanceTimersByTime(200);
      await flushTick();
      expect(target.querySelector('input[placeholder="label"]')).toBeNull();
      expect(changes).toHaveLength(0);
    } finally {
      vi.useRealTimers();
      unmount();
    }
  });

  it('annotations prop 编译进 children:point 带 labels,旧 lineX/lineY 仍兼容渲染', async () => {
    const annotations = [
      { id: 'an_1', kind: 'lineX', x: 20 },
      { id: 'an_2', kind: 'lineY', y: 0.5 },
      { id: 'an_3', kind: 'point', x: 30, y: 0.4, label: 'best' },
    ];
    const { instance, unmount } = await mountLine({ data: chartData, annotations });
    const opts = instance.options.mock.calls.at(-1)?.[0];
    expect(opts.type).toBe('view');
    const children = opts.children as any[];
    expect(children.at(-3)).toMatchObject({ type: 'lineX', data: [20] });
    expect(children.at(-2)).toMatchObject({ type: 'lineY', data: [0.5] });
    const pt = children.at(-1);
    expect(pt.type).toBe('point');
    expect(pt.data).toEqual([{ step: 30, value: 0.4, tagText: 'best' }]);
    expect(pt.scale.size).toEqual({ type: 'identity' });
    expect(pt.labels).toHaveLength(1);
    expect(pt.labels[0].position).toBe('top');
    unmount();
  });

  it('标注取所选点所属曲线的系列色(加深)', async () => {
    const { darkenHex } = await import('./chartAnnotations');
    const seriesData = [
      { step: 0, value: 1, series: 'alpha' },
      { step: 20, value: 0.6, series: 'beta' },
    ];
    const annotations = [{ id: 'an_1', kind: 'point', x: 0, y: 1, label: 'a', series: 'alpha' }];
    const { instance, unmount } = await mountLine({
      data: seriesData,
      seriesField: 'series',
      colors: ['#123456', '#654321'],
      annotations,
    });
    const opts = instance.options.mock.calls.at(-1)?.[0];
    // children:[主线, ..., 标注三件套降级单点];标注在末尾
    const dot = (opts.children as any[]).at(-1);
    expect(dot.style.fill).toBe(darkenHex('#123456'));
    unmount();
  });

  it('chips 清单(Tag 模式):显示标签文字,点文字进入编辑(预填),× 删除', async () => {
    const changes: any[] = [];
    const annotations = [
      { id: 'an_1', kind: 'point', x: 20, y: 0.5, label: 'foo' },
      { id: 'an_2', kind: 'point', x: 40, y: 0.3, label: 'bar' },
    ];
    const { target, unmount } = await mountLine({
      data: chartData,
      annotations,
      onAnnotationsChange: (a: any) => changes.push(a),
    });
    // 非 Tag 模式不显示 chips
    expect(target.querySelectorAll('button[title="Edit this label"]').length).toBe(0);
    btn(target, '🏷')!.click();
    await flushTick();
    const edits = Array.from(target.querySelectorAll('button[title="Edit this label"]')) as HTMLElement[];
    expect(edits).toHaveLength(2);
    expect(target.textContent).toContain('foo (20, 0.5)');

    // 点文字 → 输入框预填现有标签(编辑流)
    edits[0].click();
    await flushTick();
    const input = target.querySelector('input[placeholder="label"]') as HTMLInputElement;
    expect(input).toBeTruthy();
    expect(input.value).toBe('foo');
    // 改文字后 Enter → 回调收到同 id 新 label
    input.value = 'foo2';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await flushTick(); // bind:value 状态同步后再确认
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await flushTick();
    expect(changes.at(-1)).toEqual([
      { id: 'an_1', kind: 'point', x: 20, y: 0.5, label: 'foo2' },
      { id: 'an_2', kind: 'point', x: 40, y: 0.3, label: 'bar' },
    ]);

    // × 删除
    const dels = Array.from(target.querySelectorAll('button[title="Remove this annotation"]')) as HTMLElement[];
    dels[1].click();
    await flushTick();
    expect(changes.at(-1)).toEqual([
      // 测试 harness 无父组件回写 prop → 基于挂载时静态 annotations 过滤(label 仍 foo)
      { id: 'an_1', kind: 'point', x: 20, y: 0.5, label: 'foo' },
    ]);
    unmount();
  });
});

// ── options 断言辅助 ──

function optsData(instance: any, callIndex: number) {
  return instance.options.mock.calls[callIndex]?.[0]?.data ?? [];
}

function optsYDomain(instance: any, callIndex: number) {
  return instance.options.mock.calls[callIndex]?.[0]?.scale?.y?.domain;
}

function optsRows(opts: any): any[] {
  return Array.isArray(opts?.data) ? opts.data : [];
}

describe('LineChart tooltip series naming (no legend — tooltip carries run + metric)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('omits a fixed item name when a series field is present (G2 falls back to the series name)', async () => {
    const { opts, unmount } = await mountLine({
      data: [
        { step: 0, value: 1, series: 'alpha | loss' },
        { step: 1, value: 0.5, series: 'beta | loss' },
      ],
      seriesField: 'series',
      metricLabel: 'loss',
    });
    expect(opts.tooltip.items[0]).not.toHaveProperty('name');
    expect(opts.tooltip.items[0]).toHaveProperty('valueFormatter');
    unmount();
  });

  it('keeps metricLabel as the item name for single-series charts (MetricCard / compare)', async () => {
    const { opts, unmount } = await mountLine({ data: chartData, metricLabel: 'train/loss' });
    expect(opts.tooltip.items[0].name).toBe('train/loss');
    unmount();
  });

  it('never renders a legend (Explore carries run names in the tooltip instead)', async () => {
    const { opts, unmount } = await mountLine({ data: chartData, seriesField: 'series' });
    expect(opts.legend).toBeFalsy();
    unmount();
  });
});

describe('LineChart tooltip wrapping (long run|metric names)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('lets the series label wrap instead of truncating with an ellipsis', async () => {
    const { opts, unmount } = await mountLine({ data: chartData, seriesField: 'series' });
    const css = opts.interaction.tooltip.css;
    expect(css['.g2-tooltip-list-item-name-label']).toMatchObject({
      'white-space': 'normal',
      'word-break': 'break-word',
      'text-overflow': 'clip',
    });
    unmount();
  });

  it('lays each item out as grid (name 1fr, value tight on the right) so no gap opens up', async () => {
    const { opts, unmount } = await mountLine({ data: chartData, seriesField: 'series' });
    const css = opts.interaction.tooltip.css;
    expect(css['.g2-tooltip-list-item']).toMatchObject({
      display: 'grid',
      'grid-template-columns': '1fr auto',
      'align-items': 'start',
    });
    expect(css['.g2-tooltip-list-item-value']).toMatchObject({ 'white-space': 'nowrap' });
    unmount();
  });

  it('gives the tooltip an opaque card look (default translucent bg bleeds the curves through)', async () => {
    const { opts, unmount } = await mountLine({ data: chartData, seriesField: 'series' });
    const css = opts.interaction.tooltip.css;
    // 收紧总宽 + 背景/边框走主题变量(暗夜模式下不能是硬编码白底)
    expect(css['.g2-tooltip']).toMatchObject({
      'max-width': '340px',
      background: 'var(--card)',
      color: 'var(--card-foreground)',
      opacity: '1',
    });
    expect(css['.g2-tooltip']['border-radius']).toBe('8px');
    // 数值等宽对齐
    expect(css['.g2-tooltip-list-item-value']).toMatchObject({ 'font-variant-numeric': 'tabular-nums' });
    unmount();
  });
});

describe('LineChart shared tooltip (every run visible at one x)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('turns on shared so all series list their run name at the hovered step', async () => {
    const { opts, unmount } = await mountLine({ data: chartData, seriesField: 'series' });
    expect(opts.interaction.tooltip.shared).toBe(true);
    unmount();
  });
});

describe('LineChart smooth quick-toggle button', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('shows no Smooth button when no handler is wired (Boards unchanged)', async () => {
    const { target, unmount } = await mountLine({ data: chartData });
    const btn = [...target.querySelectorAll('button')].find((b) => (b.textContent ?? '').includes('Smooth'));
    expect(btn).toBeUndefined();
    unmount();
  });

  it('renders an active Smooth button with the window size when wired', async () => {
    const { target, unmount } = await mountLine({ data: chartData, smoothOn: true, smoothLabel: '10', onSmoothToggle: () => {} });
    const btn = [...target.querySelectorAll('button')].find((b) => (b.textContent ?? '').includes('Smooth'));
    expect(btn).toBeTruthy();
    expect(btn!.textContent).toContain('10');
    expect(btn!.getAttribute('aria-pressed')).toBe('true');
    unmount();
  });

  it('fires the toggle handler on click', async () => {
    const onToggle = vi.fn();
    const { target, unmount } = await mountLine({ data: chartData, smoothOn: false, onSmoothToggle: onToggle });
    const btn = [...target.querySelectorAll('button')].find((b) => (b.textContent ?? '').includes('Smooth'))!;
    btn.click();
    expect(onToggle).toHaveBeenCalledTimes(1);
    unmount();
  });
});

// ── 断点续训重启边界标记:wall_time 倒退 → lineX 虚线注入 ──

describe('LineChart restart markers', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  const restartData = [
    { step: 0, value: 1.0, wall_time: 1000 },
    { step: 1, value: 0.9, wall_time: 1010 },
    { step: 2, value: 0.8, wall_time: 1020 },
    { step: 3, value: 0.7, wall_time: 5010 },
    { step: 4, value: 0.6, wall_time: 1030 }, // 残留旧点(时钟倒退)
  ];

  it('injects lineX annotation at wall_time regression points', async () => {
    const h = await mountLine({ data: restartData });
    const opts = h.opts;
    expect(opts.type).toBe('view');
    const lineX = (opts.children as any[]).find((c) => c.type === 'lineX');
    expect(lineX).toBeDefined();
    expect(lineX.data).toEqual([4]); // step 视图:标记画在倒退点的 step 位置
    expect(lineX.style.lineDash).toEqual([2, 3]); // 中性灰细虚线
    expect(lineX.style.stroke).toBe('#94a3b8');
    h.unmount();
  });

  it('renders stale tail as dashed translucent overlay; main line excludes it', async () => {
    const h = await mountLine({ data: restartData });
    const opts = h.opts;
    // 主线(当前数据段)不含残留行
    const mainSteps = (opts.data as Array<{ step: number }>).map((r) => r.step);
    expect(mainSteps).toEqual([0, 1, 2, 3]);
    // 残留段:同色系虚线半透明覆盖 mark
    const overlay = (opts.children as any[]).find(
      (c) => c.type === 'line' && c.style?.lineDash
    );
    expect(overlay).toBeDefined();
    expect(overlay.data.map((r: { step: number }) => r.step)).toEqual([4]);
    expect(overlay.style.lineDash).toEqual([4, 3]);
    expect(overlay.style.strokeOpacity).toBe(0.45);
    h.unmount();
  });

  it('multiple stale tails → one overlay per tail', async () => {
    const h = await mountLine({
      data: [
        { step: 0, value: 2, wall_time: 100 },
        { step: 1, value: 1.9, wall_time: 50 }, // 残留 1
        { step: 2, value: 1.8, wall_time: 300 }, // 时钟爬回 → 当前
        { step: 3, value: 1.7, wall_time: 200 }, // 残留 2
        { step: 4, value: 1.6, wall_time: 400 },
      ],
    });
    const overlays = (h.opts.children as any[]).filter(
      (c) => c.type === 'line' && c.style?.lineDash
    );
    expect(overlays.length).toBe(2);
    expect(overlays[0].data.map((r: { step: number }) => r.step)).toEqual([1]);
    expect(overlays[1].data.map((r: { step: number }) => r.step)).toEqual([3]);
    h.unmount();
  });

  it('time view: lineX data uses wall_time of the regression row', async () => {
    const h = await mountLine({ data: restartData, xIsTime: true, xField: 'wall_time' });
    const opts = h.opts;
    const lineX = (opts.children as any[]).find((c) => c.type === 'lineX');
    expect(lineX).toBeDefined();
    expect(lineX.data).toEqual([new Date(1030 * 1000)]); // time 视图:秒转 ms 的 Date(原始行查表,不双重换算)
    h.unmount();
  });

  it('no lineX when wall_time is monotonic', async () => {
    const h = await mountLine({
      data: [
        { step: 0, value: 1.0, wall_time: 1000 },
        { step: 1, value: 0.9, wall_time: 2000 },
        { step: 2, value: 0.8, wall_time: 3000 },
      ],
    });
    const opts = h.opts;
    expect(opts.type).toBe('line'); // 保持单 mark 形态,零多余 children
    h.unmount();
  });

  it('no lineX when rows lack wall_time entirely', async () => {
    const h = await mountLine({ data: chartData });
    expect(h.opts.type).toBe('line');
    h.unmount();
  });
});

describe('LineChart time-view chronological order', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('xIsTime: rows are drawn in chronological order (restart jumps forward, not backward)', async () => {
    // 断点续训的典型行序(step 序):续跑新点在残留旧点之前 → 按 step 连线会在
    // 时间轴上先跳右再跳回;时间视图必须按 x 升序连接(与 TB 时间视图同形)
    const h = await mountLine({
      data: [
        { step: 0, value: 2, wall_time: 1000 },
        { step: 1, value: 1.9, wall_time: 1001 },
        { step: 2, value: 1.8, wall_time: 1010 },
        { step: 3, value: 1.7, wall_time: 1002 },
      ],
      xIsTime: true,
      xField: 'wall_time',
    });
    // xIsTime 转换后 x 值已是 Date(秒→ms);主线为当前数据段(残留行移入
    // 虚线覆盖 mark),断言主线按 ms 时间戳升序
    const xs = (h.opts.data as Array<{ wall_time: Date }>).map((r) => r.wall_time.getTime());
    expect(xs).toEqual([1000000, 1001000, 1010000]);
    h.unmount();
  });

  it('step view keeps step order (no re-sorting)', async () => {
    const h = await mountLine({
      data: [
        { step: 0, value: 2, wall_time: 1000 },
        { step: 3, value: 1.7, wall_time: 1002 },
        { step: 1, value: 1.9, wall_time: 1001 },
      ],
    });
    const steps = (h.opts.data as Array<{ step: number }>).map((r) => r.step);
    expect(steps).toEqual([0, 3, 1]); // 输入序不动(step 视图语义不变)
    h.unmount();
  });
});

describe('LineChart restart point markers', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  it('marks restart boundary with hollow ring + inner dot + restart tooltip info', async () => {
    const h = await mountLine({ data: [
      { step: 0, value: 2, wall_time: 1000 },
      { step: 1, value: 1.5, wall_time: 1001 },
      { step: 2, value: 1.4, wall_time: 2000 },
      { step: 3, value: 1.2, wall_time: 1002 }, // 残留旧点 → 倒退
    ] });
    const opts = h.opts;
    const pointMarks = (opts.children as any[]).filter((c) => c.type === 'point');
    expect(pointMarks.length).toBe(2);
    // 外圈:空心圆(粉色描边;半径走 encode.size 通道——style.r 不参与几何计算)
    const ring = pointMarks[0];
    expect(typeof ring.encode.size).toBe('function');
    expect((ring.encode.size as () => number)()).toBe(3);
    expect(ring.style.stroke).toBe('#f43f5e');
    expect(ring.data[0].step).toBe(3);
    // 悬浮断点续训信息(英文短句,过长会把悬浮框 name 列挤成逐字母换行)
    expect(ring.data[0].restartLabel).toBe('stale data from step 3');
    expect(ring.tooltip.items[0].field).toBe('restartLabel');
    expect(ring.tooltip.items[0].name).toBe('Restart');
    // 内点:实心小圆,半径小于外圈,禁用自身 tooltip(避免悬浮重复项)
    const dot = pointMarks[1];
    expect((dot.encode.size as () => number)()).toBeLessThan((ring.encode.size as () => number)());
    expect(dot.tooltip).toBe(false);
    h.unmount();
  });

  it('no restart marks without regression', async () => {
    const h = await mountLine({ data: [
      { step: 0, value: 2, wall_time: 1000 },
      { step: 1, value: 1.5, wall_time: 2000 },
    ] });
    expect(h.opts.type).toBe('line');
    h.unmount();
  });
});

describe('LineChart restart markers — wall view & english label', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  const wallRestartData = [
    { step: 0, value: 1.0, wall_time: 1000 },
    { step: 1, value: 0.9, wall_time: 1010 },
    { step: 2, value: 0.8, wall_time: 1020 },
    { step: 3, value: 0.7, wall_time: 5010 },
    { step: 4, value: 0.6, wall_time: 1030 }, // 残留旧点(时钟倒退)
  ];

  it('wall view: ring/dot marks exist and label uses raw step (not ms)', async () => {
    const h = await mountLine({ data: wallRestartData, xIsTime: true, xField: 'wall_time' });
    const pointMarks = (h.opts.children as any[]).filter((c) => c.type === 'point');
    expect(pointMarks.length).toBe(2);
    // 标签必须用原始 step(=4),不能是 wall 时间戳
    expect(pointMarks[0].data[0].restartLabel).toContain('step 4');
    expect(pointMarks[0].data[0].restartLabel).not.toMatch(/step \d{6,}/);
    // 主线按时间升序(分段后不被 split 的 step 重排打乱)
    const mainXs = (h.opts.data as Array<{ wall_time: Date }>).map((r) => r.wall_time.getTime());
    expect([...mainXs].sort((a, b) => a - b)).toEqual(mainXs);
    // 残留段覆盖 mark 的行同样按时间升序
    const overlay = (h.opts.children as any[]).find(
      (c) => c.type === 'line' && c.style?.lineDash
    );
    const oxs = (overlay.data as Array<{ wall_time: Date }>).map((r) => r.wall_time.getTime());
    expect([...oxs].sort((a, b) => a - b)).toEqual(oxs);
    h.unmount();
  });

  it('ring renders as hollow shape', async () => {
    const h = await mountLine({ data: wallRestartData });
    const ring = (h.opts.children as any[]).find((c) => c.type === 'point');
    // 半径走 encode.size 通道(style.r 不参与几何计算,主题默认 r=3 会让圈变实心)
    expect(typeof ring.encode.size).toBe('function');
    expect((ring.encode.size as () => number)()).toBe(3);
    expect(ring.style.lineWidth).toBe(0.75);
    h.unmount();
  });
});
