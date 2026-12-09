<script lang="ts">
  import { onMount, onDestroy, untrack } from 'svelte';
  import { Chart } from '@antv/g2';
  import { g2Theme, onChartThemeChange, adaptiveTicks, chartPalette } from './chartTheme.svelte';
  import { filterLineData, findNearestDatum, pointKey, toNum, loadFilterState, saveFilterState } from './lineFilter';
  import type { ExcludeRange, XWindow, FilterPersistState } from './lineFilter';
  import { annotationsToChildren, newAnnotationId, type ChartAnnotation } from './chartAnnotations';
  import { splitByRestarts, unionRestartRows } from './restarts';

  interface DataPoint {
    step: number;
    value: number;
    [key: string]: unknown;
  }

  interface Props {
    data: DataPoint[];
    xField?: string;
    yField?: string;
    xIsTime?: boolean;
    seriesField?: string;
    colors?: string[];
    height?: number;
    smooth?: boolean;
    color?: string;
    lineWidth?: number;
    point?: boolean;
    title?: string;
    /// Log scale on x axis (ignored when xIsTime)
    logX?: boolean;
    /// Log scale on y axis
    logY?: boolean;
    /// 平滑快捷开关的激活态与窗口标签(图上按钮显示 "Smooth 10")
    smoothOn?: boolean;
    smoothLabel?: string;
    /// 有该回调才渲染图上 Smooth 按钮(Boards 不传 → 按钮不出现,UI 不变)
    onSmoothToggle?: () => void;
    /// Metric name shown in tooltip (e.g. "train/loss")
    metricLabel?: string;
    /// Y 值格式化(轴刻度与 tooltip),如系统指标的 GB/百分比
    yFormat?: (v: number) => string;
    /// Moving-average window (SMA) applied per series (>1 enables)
    smoothWindow?: number;
    /// Points to highlight on the chart (e.g. latest data point marker)
    markers?: Array<{ step: number; value: number; color?: string }>;
    /// 断点续训重启点(meta/restart 指标的 step 列表)——渲染 ◎ 同心圆标记
    restartSteps?: number[];
    /// 持久化标识：传入后 Select/Exclude 状态写入 localStorage 并在挂载时恢复
    /// （键 trailer-line-filter-<key>，按图表实例区分；缺省不持久化）
    storageKey?: string;
    /// 受控恢复：传入后优先生于 storageKey 的 localStorage 恢复（看板卡入库路径）
    initialFilter?: FilterPersistState | null;
    /// 过滤状态变更回调（看板卡写回 widget.filter → 入库）；存在时回调优先、不再写 localStorage
    onFilterChange?: (filter: FilterPersistState) => void;
    /// 用户自定义标注（数据域坐标）。传入 onAnnotationsChange 才渲染标注按钮
    /// （同 onSmoothToggle 先例：无持久化通道的场景 UI 不暴露）
    annotations?: ChartAnnotation[];
    /// 标注变更回调（看板卡写回 widget.annotations → 入库）
    onAnnotationsChange?: (annotations: ChartAnnotation[]) => void;
  }

  let {
    data = [],
    xField = 'step',
    yField = 'value',
    xIsTime = false,
    seriesField,
    colors,
    height = 350,
    smooth = false,
    color,
    lineWidth = 1.5,
    point = false,
    title = '',
    logX = false,
    logY = false,
    smoothOn = false,
    smoothLabel = '',
    onSmoothToggle,
    metricLabel = '',
    yFormat,
    smoothWindow = 0,
    markers = [],
    restartSteps = [],
    storageKey,
    initialFilter = null,
    onFilterChange,
    annotations = [],
    onAnnotationsChange,
  }: Props = $props();

  let container: HTMLDivElement;
  let chart: Chart | null = null;

  // ─── 框选窗口/排除(会话内经回放/热更新/主题重建保留;看板卡经 onFilterChange
  //     入库,其余调用方传 storageKey 走 localStorage,刷新/重开后恢复) ───
  // 恢复只在挂载时做一次(设计如此,不跟随 prop 后续变化):untrack 闭包表达
  // 「故意只取初始值」,同时消除 state_referenced_locally 编译警告
  const restored = untrack(() => initialFilter ?? (storageKey ? loadFilterState(storageKey) : null));
  /// 交互模式:none=默认无手势(与 tooltip 零冲突);select=框选过滤 x 窗口;exclude=框选排除区段+点选排除单点。
  /// 需先点按钮进入模式再操作(用户反馈:先加按钮,然后选择)。select/exclude 互斥。
  type BrushMode = 'none' | 'select' | 'exclude';
  let brushMode = $state<BrushMode>(restored?.brushMode ?? 'none');
  /// 框选的 x 显示窗口(数据域,time 轴为 ms)。双击图内还原
  let xWindow = $state<XWindow | null>(restored?.xWindow ?? null);
  /// 排除的 x 区段与单点((series,x) key)
  let excludeRanges = $state<ExcludeRange[]>(restored?.excludeRanges ?? []);
  let excludePoints = $state<Set<string>>(new Set(restored?.excludePoints ?? []));
  const excludeCount = $derived(excludeRanges.length + excludePoints.size);
  /// buildOptions 最近一次过滤后的可见行:点选排除时按其找最近点
  let lastPlotData: Array<Record<string, unknown>> = [];
  /// brush 结束时间戳:其后短窗内的 click 视为拖拽副产物,防止误触发点选排除
  let lastBrushAt = 0;
  let clickExcludeTimer: ReturnType<typeof setTimeout> | null = null;
  /// Tag 模式(选点打标签):与 Select/Exclude 互斥。点击图内数据点(吸附最近点)
  /// → 弹内联输入框 → 确认后文字标签随 point 标注落点;经 onAnnotationsChange
  /// 入库(widget.annotations),模式本身是瞬态不持久化
  let tagMode = $state(false);
  /// 标签点选延迟(同点选排除:双击序列先发 click,dblclick 短窗内取消)
  let tagTimer: ReturnType<typeof setTimeout> | null = null;
  /// 待落标签:吸附到的数据域坐标 + 所选点系列(标注取该曲线同色加深) +
  /// 输入框锚点像素坐标;editId 非空 = 改已有标签
  let pendingPick = $state<{ ax: number; ay: number; px: number; py: number; series?: string; editId?: string } | null>(null);
  let tagText = $state('');
  let tagInput = $state<HTMLInputElement | null>(null);

  /// 结构性选项(log 轴/平滑等)变化需销毁重建,确保 G2 scale 干净切换;纯数据变化走热更新
  function structKey(): string {
    return JSON.stringify([seriesField ?? null, xIsTime, logX, logY, smooth, smoothWindow]);
  }
  let prevStructKey = '';

  /// Custom tick method: integer tick values honoring the requested count.
  /// G2 把 scale.tickCount 作为 tickMethod 的 count 传入;旧实现忽略 count 逐整数
  /// 返回(0..80 → 81 个),窄卡片网格密集。现在按 count 取 1/2/5×10^k 整数步长。
  function integerTick(min: number, max: number, count: number): number[] {
    if (!(max > min)) return [min];
    const rawStep = (max - min) / Math.max(2, count || 5);
    const mag = Math.pow(10, Math.floor(Math.log10(rawStep)));
    const norm = rawStep / mag;
    const step = Math.max(1, (norm >= 5 ? 5 : norm >= 2 ? 2 : 1) * mag);
    const start = Math.ceil(min / step) * step;
    const ticks: number[] = [];
    for (let v = start; v <= max + step * 1e-9; v += step) ticks.push(Math.round(v));
    return ticks.length > 1 ? ticks : [Math.floor(min), Math.ceil(max)];
  }

  /// Simple moving average per series (window > 1 enables)
  function applySMA(rows: Array<Record<string, unknown>>, window: number): Array<Record<string, unknown>> {
    if (window <= 1 || rows.length === 0) return rows;
    const groups = new Map<string, Array<Record<string, unknown>>>();
    for (const r of rows) {
      const key = seriesField ? String(r[seriesField] ?? '') : '_single';
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key)!.push(r);
    }
    const out: Array<Record<string, unknown>> = [];
    for (const group of groups.values()) {
      group.forEach((r, i) => {
        const start = Math.max(0, i - window + 1);
        const slice = group.slice(start, i + 1);
        const avg = slice.reduce((s, x) => s + Number(x[yField] ?? 0), 0) / slice.length;
        out.push({ ...r, [yField]: avg });
      });
    }
    return out;
  }

  function buildOptions(): Record<string, unknown> {
    // 重启检测必须在 xIsTime Date 换算之前做(xField=wall_time 时顶部转换会把
    // wall_time 变 Date,再参与秒→ms 启发式会双重换算)。重启检测改在最终
    // plotData 上做(见下方 segments),这里只做行级过滤的预过滤供兼容。
    filterLineData(data as unknown as Array<Record<string, unknown>>, { xField, seriesField, xWindow, excludeRanges, excludePoints });

    // G2 v5 time scale requires Date objects (not numeric timestamps).
    // Convert second/ms timestamps to Date objects so G2 auto-detects time scale.
    let plotData: Array<Record<string, unknown>> = data as unknown as Array<Record<string, unknown>>;
    if (xIsTime && data.length > 0) {
      plotData = data.map(d => {
        const raw = Number(d[xField]);
        const ms = !isNaN(raw) && raw > 0 && raw < 1e11 ? raw * 1000 : raw;
        return { ...d, [xField]: new Date(ms) };
      });
      // 时间视图按 x 升序连接(数据行序是 step 序):断点续训的残留旧行会让折线
      // 在时间轴上来回跳;排序后与 TB 时间视图同形——重启表现为时间轴向前跳一个空档
      plotData = [...plotData].sort((a, b) => toNum(a[xField]) - toNum(b[xField]));
    }
    // 框选窗口 + 排除(行级过滤 → scale.y 不钉 domain,y 随可见数据自适应)。
    // 放在 SMA 前:被排除的异常点不污染平滑窗口。
    plotData = filterLineData(plotData, { xField, seriesField, xWindow, excludeRanges, excludePoints });
    // 移动平均平滑(按 series 分组)
    if (smoothWindow > 1) {
      plotData = applySMA(plotData, smoothWindow);
    }
    lastPlotData = plotData;

    // 网格/刻度随容器尺寸自适应:卡片缩小(Boards 拖拽缩放/列数切换)时自动变稀,
    // 避免 tick 数固定导致网格密集。ResizeObserver 会在尺寸变化时重建触发重算。
    const xTicks = adaptiveTicks(container?.clientWidth ?? 600, 70, 12);
    const yTicks = adaptiveTicks(height, 55, 8);

    const scaleX: Record<string, unknown> = xIsTime
      ? { nice: false, tickCount: xTicks }
      : { nice: false, tickMethod: integerTick, tickCount: xTicks };
    const scaleY: Record<string, unknown> = { nice: true, tickCount: yTicks };
    if (logX && !xIsTime) scaleX.type = 'log';
    if (logY) scaleY.type = 'log';

    const options: Record<string, unknown> = {
      type: 'line',
      data: plotData,
      encode: {
        x: xField,
        y: yField,
      },
      scale: {
        x: scaleX,
        y: scaleY,
      },
      axis: {
        x: xIsTime ? { title: false, labelFormatter: (d: any) => { const dt = d instanceof Date ? d : new Date(d); return dt.toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false }); }, labelAutoHide: true, labelAutoRotate: false } : { title: false, labelAutoHide: true, labelAutoRotate: false },
        y: yFormat ? { title: false, labelAutoHide: true, labelAutoRotate: false, labelFormatter: yFormat } : { title: false, labelAutoHide: true, labelAutoRotate: false },
      },
      // 不用图例(多系列卡片里图例会挤成一团):run 名 + 指标改由 tooltip 呈现
      legend: false,
      tooltip: {
        // x 轴信息显示在 title(多 series 时只显示一次)；items 只列 y(各 series 值)
        title: (d: any) => {
          if (xIsTime) {
            const dt = d[xField] instanceof Date ? d[xField] : new Date(Number(d[xField]));
            return dt.toLocaleString();
          }
          return `${xField}: ${d[xField]}`;
        },
        // 多系列时不给固定 name → G2 回退用系列名("<run> | <指标>"),tooltip 才分得清是哪条线;
        // 单系列(MetricCard/compare/Boards)维持指标名
        items: [
          {
            channel: 'y',
            ...(seriesField ? {} : { name: metricLabel || yField }),
            valueFormatter: yFormat ?? ((v: number) => { const s = String(v); const i = s.indexOf('.'); return i < 0 || s.length - i - 1 <= 6 ? s : v.toFixed(6); }),
          },
        ],
      },
      // crosshair 需配在 interaction.tooltip 而非 tooltip：crosshairsY(竖线)默认开，crosshairsX(水平线)需显式开启
      interaction: {
        tooltip: {
          // shared:一次列出该 step 上全部系列的 <run>/<context>/<key> 与数值 ——
          // 否则 hover 只显示最近的一条,多 run 对比时根本认不出是哪个 run
          shared: true,
          crosshairsX: true,
          crosshairsY: true,
          crosshairsXStroke: '#94a3b8',
          crosshairsYStroke: '#94a3b8',
          // 系列名 "<run> | <指标>" 很长:默认 nowrap+ellipsis 会截成 "run | l…",
          // 且 name 被推到两端中间留大空。改法:总宽收紧到 340px,item 用 grid
          // (name 占 1fr 换行完整显示,数值紧贴其右上角对齐)。
          css: {
            // 紧凑不透底的卡片(G2 默认背景半透明,曲线会透出来显脏);
            // 背景/边框/文字全部走主题变量 —— 暗夜模式下不能是硬编码白底黑字
            '.g2-tooltip': {
              'max-width': '340px',
              // 走主题变量:暗夜/cyber 等主题下不能是硬编码白底
              background: 'var(--card)',
              color: 'var(--card-foreground)',
              opacity: '1',
              border: '1px solid var(--border)',
              'border-radius': '8px',
              'box-shadow': '0 8px 20px rgba(15,23,42,0.16)',
              padding: '8px 10px',
            },
            '.g2-tooltip-title': { 'font-weight': '600', 'padding-bottom': '4px' },
            '.g2-tooltip-list': { 'row-gap': '5px' },
            '.g2-tooltip-list-item': {
              display: 'grid',
              'grid-template-columns': '1fr auto',
              'column-gap': '10px',
              'align-items': 'start',
            },
            '.g2-tooltip-list-item-name': { 'white-space': 'normal', overflow: 'visible' },
            '.g2-tooltip-list-item-name-label': {
              'white-space': 'normal',
              'word-break': 'break-word',
              'text-overflow': 'clip',
              overflow: 'visible',
            },
            '.g2-tooltip-list-item-value': {
              'white-space': 'nowrap',
              'text-align': 'right',
              'font-variant-numeric': 'tabular-nums',
              'font-weight': '500',
            },
          },
        },
        // TensorBoard 式 x 向框选手势:只借其 drag 手势与 brush:end(selection 已是数据域,
        // selectionOf 完成像素→invert→scale.invert,Date/log 均正确)。仅 Select/Exclude
        /// 模式激活时注入(false 时 G2 update 会销毁旧实例)——默认无手势,与 tooltip 零冲突。
        // 不用 brushXFilter:它会钉死 y domain,行级过滤后 y 无法自适应。
        // 排除/过滤完成后立刻 chart.emit('brush:remove') 清 mask 与 active/inactive 态。
        brushXHighlight:
          brushMode !== 'none'
            ? {
                maskFill: '#3b82f6',
                maskFillOpacity: 0.22,
                maskStroke: '#3b82f6',
                maskStrokeOpacity: 0.85,
                maskLineWidth: 1.5,
              }
            : false,
      },
      animate: { enter: { type: 'waveIn' } }
    };

    // 色板解析链:显式 colors → 图表主题色板(激活时) → 内置缺省(缺省态兜底,与历史一致)
    // 提到分支外:重启残留段覆盖 mark 复用同一色板/取色逻辑(见下方 children 构建)
    const palette = colors ?? chartPalette() ?? ['#3b82f6', '#ef4444', '#10b981', '#f59e0b', '#8b5cf6', '#ec4898', '#06b6d4', '#f97316', '#6366f1', '#14b8a6'];
    if (seriesField) {
      options.encode = {
        x: xField,
        y: yField,
        color: seriesField,
      };
      options.type = 'line';
      options.scale = { ...((options.scale ?? {}) as Record<string, unknown>), color: { range: palette } };
      // lineWidth is safe to set with seriesField (doesn't override color encoding)
      options.style = { lineWidth, ...(smooth ? { shape: 'smooth' } : {}) };
    } else {
      options.style = {
        stroke: color ?? chartPalette()?.[0] ?? '#2563eb',
        lineWidth,
        ...(smooth ? { shape: 'smooth' } : {}),
      };
    }

    if (point) {
      options.point = {
        size: 3,
        shape: 'point',
      };
    }

    // ─── 断点续训重启可视化 + 最新点脉冲标记:任一存在 → view + children 形态 ───
    // 分段(restarts.ts splitByRestarts):残留旧点段(崩溃前写入、重跑未覆盖)
    // 用同 run 色 + 虚线 + 半透明渲染,当前数据段保持实线——不引入新颜色/新
    // 系列名,Explore 多 run 的"同 run 一色"语义不受影响;多次重启 = 多个
    // 残留段,样式统一。边界用中性灰细竖线(不占 run 色)。
    const hasWallTime = plotData.some((d) => 'wall_time' in d);
    const segments = hasWallTime ? splitByRestarts(plotData, seriesField) : null;
    const staleSegments = segments ? segments.filter((s) => s.stale) : [];
    let mainData = segments ? segments.flatMap((s) => (s.stale ? [] : s.rows)) : plotData;
    /// 复刻 G2 色板分配:色域按数据首次出现顺序 → 覆盖段用固定 stroke 不占色槽
    const seriesOrder: string[] = [];
    for (const r of mainData) {
      if (!seriesField) break;
      const v = String(r[seriesField] ?? '');
      if (!seriesOrder.includes(v)) seriesOrder.push(v);
    }
    const seriesColor = (v: string): string => {
      const i = seriesOrder.indexOf(v);
      return palette[(i >= 0 ? i : seriesOrder.length) % palette.length];
    };

    // 墙钟视图(xIsTime):splitByRestarts 内部按 step 重排会打乱时间排序——
    // 主线与残留段覆盖 mark 都按 x 升序重排,保持折线沿时间先后连接。
    if (xIsTime) {
      mainData = [...mainData].sort((a, b) => toNum(a[xField]) - toNum(b[xField]));
      for (const seg of staleSegments) {
        seg.rows.sort((a, b) => toNum(a[xField]) - toNum(b[xField]));
      }
    }

    // 边界 x 坐标与标签用原始行(data 未做 xIsTime Date 转换):转换后 xField
    // (=wall_time) 已是 Date,再取秒→ms 会双重换算;墙钟视图下行内 step 已是
    // ms 时间戳,标签必须取原始 step。
    const rawRows = filterLineData(
      data as unknown as Array<Record<string, unknown>>,
      { xField, seriesField, xWindow, excludeRanges, excludePoints },
    ).slice().sort((a, b) => toNum(a.step) - toNum(b.step));
    const rawStale = rawRows.some((d) => 'wall_time' in d)
      ? splitByRestarts(rawRows, seriesField).filter((s) => s.stale)
      : [];
    const rawWtByKey = new Map<string, number>();
    for (const d of data as unknown as Array<Record<string, unknown>>) {
      const s = seriesField ? String(d[seriesField] ?? '') : '_single';
      const st = toNum(d.step);
      const wt = Number(d.wall_time);
      if (Number.isFinite(st) && Number.isFinite(wt)) rawWtByKey.set(`${s}|${st}`, wt);
    }
    // 统一重启点:倒退指纹行(残留段起点) ∪ meta/restart 续写点,按 step 去重。
    // 倒退 = 残留旧数据(虚线段);续写点 = 干净恢复(无倒退也有标记)。
    const restartRowsFlat: Array<Record<string, unknown>> = staleSegments.map((s, i) => {
      const rawFirst = rawStale[i]?.rows[0];
      const stepLabel = rawFirst ? toNum(rawFirst.step) : null;
      return {
        ...s.rows[0],
        restartLabel:
          stepLabel != null ? `stale data from step ${stepLabel}` : 'stale data',
      };
    });
    const markSteps = new Map<number, string>();
    for (const r of restartRowsFlat) markSteps.set(toNum(r.step), 'stale');
    const resumePointRows: Array<Record<string, unknown>> = [];
    for (const st of restartSteps ?? []) {
      if (markSteps.has(st)) continue;
      const row = plotData.find((r) => toNum(r.step) === st);
      if (!row) continue;
      resumePointRows.push({ ...row, restartLabel: `Restart (resume) — step ${st}` });
      markSteps.set(st, 'resume');
    }
    const restartMarks = unionRestartRows(restartRowsFlat, resumePointRows);
    const restartXs = restartMarks.map((r) => {
      if (!xIsTime) return toNum(r.step);
      const key = `${seriesField ? String(r[seriesField] ?? '') : '_single'}|${toNum(r.step)}`;
      const raw = rawWtByKey.get(key) ?? Number(r.wall_time);
      const ms = !isNaN(raw) && raw > 0 && raw < 1e11 ? raw * 1000 : raw;
      return new Date(ms);
    });
    if (staleSegments.length > 0 || resumePointRows.length > 0 || markers.length > 0 || annotations.length > 0) {
      const lineSpec: Record<string, unknown> = { ...options, data: mainData };
      delete lineSpec.animate;
      options.type = 'view';
      options.data = mainData;
      const children: Array<Record<string, unknown>> = [lineSpec];
      // 残留旧点段:虚线 + 半透明。多系列走 color 编码(共享视图色 scale,同 run
      // 同色);单系列用固定 stroke(与主线的取色逻辑一致)。
      for (const seg of staleSegments) {
        const firstVal = seriesField ? String(seg.rows[0][seriesField] ?? '') : null;
        const stroke = firstVal != null ? seriesColor(firstVal) : (color ?? chartPalette()?.[0] ?? '#2563eb');
        children.push({
          type: 'line',
          data: seg.rows,
          encode: { x: xField, y: yField },
          style: {
            stroke,
            lineWidth,
            lineDash: [4, 3],
            strokeOpacity: 0.45,
            ...(smooth ? { shape: 'smooth' } : {}),
          },
          animate: false,
        });
      }
      if (restartXs.length > 0) {
        // lineX 注入标线:data 直接给 x 值数组(MaybeTupleX),0→1 纵贯绘图区。
        // 中性灰细虚线只定位边界,颜色语义全部由曲线分段承担。
        children.push({
          type: 'lineX',
          data: restartXs,
          style: {
            stroke: '#94a3b8',
            lineDash: [2, 3],
            lineWidth: 1,
            strokeOpacity: 0.7,
          },
          animate: false,
        });
        // 重启点标记:粉色空心大圆 + 内实心小圆(同心 ◎),悬浮显示断点续训信息。
        // ⚠️ 半径必须走 encode.size 通道(函数式常量):style.r 不参与几何计算
        // (G2 用主题默认 r=3 建路径,此前"空心圈"被内点填成实心圆的根因);
        // encode.shape 字符串也会被当作字段名解析,均不可用(已实证)。
        // 标签取原始 step(配对 rawStale,墙钟视图下行内 step 已是 ms 时间戳),
        // 文案短句(过长会把悬浮框 name 列挤成逐字母换行);内点 tooltip:false
        // 避免悬浮重复项。
        children.push({
          type: 'point',
          data: restartMarks,
          encode: { x: xField, y: yField, size: () => 3 },
          // ⚠️ size 通道必须显式 identity scale:否则数值被比例尺映射吞掉
          //(渲染恒为默认 r≈4.5,改 encode.size 无效;lineWidth 等 style 键不受影响)
          scale: { size: { type: 'identity' } },
          style: { fill: 'transparent', stroke: '#f43f5e', lineWidth: 0.75, cursor: 'pointer' },
          tooltip: { items: [{ field: 'restartLabel', name: 'Restart' }] },
          animate: false,
        });
        children.push({
          type: 'point',
          data: restartMarks,
          encode: { x: xField, y: yField, size: () => 1.8 },
          scale: { size: { type: 'identity' } },
          style: { fill: '#f43f5e', stroke: '#f43f5e', lineWidth: 1, fillOpacity: 0.5 },
          tooltip: false,
          animate: false,
        });
      }
      if (markers.length > 0) {
        // Markers may be in sec/ms — convert to Date objects to match time axis.
        // pulseMarker 标记随数据行进入渲染元素的 __data__,供元素级脉冲动画定位。
        let plotMarkers: Array<Record<string, unknown>> = markers.map(m => ({ ...m, pulseMarker: 1 }));
        if (xIsTime && markers.length > 0) {
          plotMarkers = plotMarkers.map(m => {
            const raw = Number(m.step);
            const ms = !isNaN(raw) && raw > 0 && raw < 1e11 ? raw * 1000 : raw;
            return { ...m, step: new Date(ms) };
          });
        }
        // 窗口/排除区段外的最新点标记不画(markers 无 series 信息,点选排除不参与)
        plotMarkers = filterLineData(plotMarkers, { xField: 'step', xWindow, excludeRanges });
        children.push({
          type: 'point',
          data: plotMarkers,
          encode: { x: xField, y: yField },
          style: {
            fill: '#22c55e',
            r: 18,
            stroke: null,
            lineWidth: 0,
            cursor: 'pointer',
            opacity: 0.9,
          },
          animate: false,
        });
      }
      // 用户标注:children 末尾追加(编译层已容错,非法项跳过)。
      // 标注值吸附数据点/反演自 plot 内点击,均落在当前 scale 域内,不撑大坐标域。
      // 带标签的点需要渲染后的 y scale 算引线端点——首渲染拿不到会降级贴点,
      // 置位 leaderRetryPending,渲染完成后补一次热更新(drawn with leader)
      if (annotations.length > 0) {
        const scales = (chart as any)?.getScale?.();
        const scaleOk = !!(scales?.y?.map && scales?.y?.invert);
        // 标注色 = 所选点所属曲线的系列色(编译层统一 darkenHex 加深);
        // 单系列与主线 stroke 取色一致
        children.push(
          ...annotationsToChildren(annotations, {
            xField, yField, xIsTime,
            ...(scaleOk ? { scale: scales } : {}),
            colorOf: (a) =>
              seriesField
                ? seriesColor(String(a.series ?? ''))
                : (color ?? chartPalette()?.[0] ?? '#2563eb'),
          }),
        );
        if (!scaleOk && leaderRetriedFor !== chart) leaderRetryPending = true;
      }
      options.children = children;
    }

    return options;
  }

  let pulseAnims: Array<{ cancel(): void }> = [];

  function stopPulse() {
    for (const a of pulseAnims) { try { a.cancel(); } catch { /* ignore */ } }
    pulseAnims = [];
  }

  /// 在 G2 场景图中找最新点标记的图形对象。标记渲染结构:层组 g 的 __data__.data
  /// 携带 pulseMarker 数据行,圆点是其下的 path 元素(数据 join 后非 circle)。
  /// 桥接 G2 内部结构,保持 any。
  function findMarkerShapes(): any[] {
    if (!chart) return [];
    try {
      const root: any = (chart as any).getContext?.().canvas?.document?.documentElement;
      if (!root) return [];
      const out: any[] = [];
      const walk = (n: any) => {
        for (const c of n.childNodes ?? []) {
          const d = c?.__data__;
          if (d && Array.isArray(d.data) && d.data.some((x: any) => x?.pulseMarker)) {
            for (const p of c.childNodes ?? []) if (p.nodeName === 'path') out.push(p);
          }
          walk(c);
        }
      };
      walk(root);
      return out;
    } catch {
      return [];
    }
  }

  /// 脉冲用 @antv/g 的 WAAPI 无限动画直接驱动标记图形(transform scale + opacity),
  /// 绝不整图重渲染——整图 render() 会销毁 tooltip 状态,这是运行中 run 悬停闪烁的根因。
  /// path 几何在渲染期已定,不能动画 r;scale 配 transformOrigin:'center' 原位缩放。
  function startPulse() {
    stopPulse();
    if (!chart || markers.length === 0) return;
    for (const shape of findMarkerShapes()) {
      try {
        shape.style.transformOrigin = 'center';
        shape.style.transformBox = 'fill-box';
        const anim = shape.animate(
          [
            { transform: 'scale(1)', opacity: 1 },
            { transform: 'scale(1.2)', opacity: 0.25 },
            { transform: 'scale(1)', opacity: 1 },
          ],
          { duration: 900, iterations: Infinity, easing: 'ease-in-out' },
        );
        if (anim) pulseAnims.push(anim);
      } catch { /* 渲染环境不支持 WAAPI 时跳过 */ }
    }
  }

  /// 标签引线需要渲染后的 y scale:首渲染未就绪时置位,render 完成后补一次热更新。
  /// 以 chart 实例为幂等键——每个实例最多补一次,否则 scale 永不可用时热更新无限循环
  let leaderRetryPending = false;
  let leaderRetriedFor: unknown = null;

  /// render() 是异步的,元素就绪后再挂脉冲;epoch 比对防止过期 promise 给新图挂旧动画
  function renderAndPulse() {
    if (!chart) return;
    const c = chart;
    Promise.resolve(c.render())
      .then(() => {
        if (chart !== c) return;
        startPulse();
        // 首渲染 scale 未就绪(标签降级贴点)→ 这里补一次热更新把引线画上
        if (leaderRetryPending) {
          leaderRetryPending = false;
          leaderRetriedFor = c;
          hotUpdate();
        }
      })
      // 不要静默吞:渲染失败时保留错误现场(后台 tab 的动画冻结不算失败,可见后会恢复)
      .catch((e) => console.error('[trailer] line chart render failed', e));
  }

  /// 本地交互(框选/点选/按钮)引发的重渲染:绕过 hoverPause——这是用户主动操作,
  /// 立即生效优先于保护 tooltip;pending 一并清掉防止随后重复渲染。
  function requestUpdate() {
    if (!chart) return;
    pendingHotUpdate = false;
    hotUpdate();
  }

  /// 任一过滤状态变更后持久化:有 onFilterChange 走回调(入库),
  /// 否则 storageKey 写 localStorage,两者皆无则 no-op
  function persistFilter() {
    const state: FilterPersistState = {
      brushMode,
      xWindow,
      excludeRanges,
      excludePoints: [...excludePoints],
    };
    if (onFilterChange) {
      onFilterChange(state);
      return;
    }
    if (storageKey) saveFilterState(storageKey, state);
  }

  // ─── 框选:brushXHighlight 手势完成 → selection[0] 即 x 数据域(selectionOf 已做换算) ───
  function onBrushEnd(e: any) {
    if (brushMode === 'none') return;
    const selection = e?.data?.selection;
    if (!Array.isArray(selection)) return;
    const domainX = selection[0] as [unknown, unknown];
    if (!Array.isArray(domainX)) return;
    // Date(time 轴)→ms;零宽(单击误触)忽略
    let x0 = toNum(domainX[0]);
    let x1 = toNum(domainX[1]);
    if (!Number.isFinite(x0) || !Number.isFinite(x1) || x0 === x1) return;
    if (x0 > x1) [x0, x1] = [x1, x0];
    lastBrushAt = Date.now();
    if (brushMode === 'exclude') {
      excludeRanges = [...excludeRanges, [x0, x1] as ExcludeRange];
    } else {
      xWindow = [x0, x1];
    }
    // 清手势残留 mask(带 active/inactive 态),源码:onRemove 仅 !nativeEvent 时执行
    try { chart?.emit('brush:remove'); } catch { /* 尚未注册 interaction 时忽略 */ }
    persistFilter();
    requestUpdate();
  }

  // ─── 点选:Exclude 模式排除最近点;Tag 模式选点打标签。
  ///     用 plot:click(图内任意单击都触发,不必命中 1.5px 的线——
  ///     element:click 命中率过低是"点选不灵敏"的根因之一),按坐标找最近点。
  ///     延迟执行:双击序列会先发 detail=1 的 click,由 dblclick 在窗口内取消 ───
  function onPlotClick(e: any) {
    const tagging = tagMode;
    const excluding = brushMode === 'exclude';
    if (!tagging && !excluding) return;
    // 框选拖完浏览器仍会补发 click——短窗内忽略,防框选后误排除/误标注
    if (Date.now() - lastBrushAt < 350) return;
    if (clickExcludeTimer) clearTimeout(clickExcludeTimer);
    if (tagTimer) clearTimeout(tagTimer);
    const ox = e?.offsetX;
    const oy = e?.offsetY;
    if (!Number.isFinite(ox) || !Number.isFinite(oy)) return;
    if (excluding) {
      clickExcludeTimer = setTimeout(() => {
        clickExcludeTimer = null;
        applyPointExclude(ox, oy);
      }, 140);
    } else {
      tagTimer = setTimeout(() => {
        tagTimer = null;
        pickTagAt(ox, oy);
      }, 140);
    }
  }

  function applyPointExclude(ox: number, oy: number) {
    if (!chart || brushMode !== 'exclude') return;
    try {
      const coordinate = (chart as any).getCoordinate?.();
      const scales = (chart as any).getScale?.();
      if (!coordinate?.invert || !scales?.x?.invert || !scales?.y?.invert) return;
      const plotRect = getPlotRect();
      if (!plotRect) return;
      // offsetX/offsetY 相对 canvas → plot 内坐标;coordinate.invert 得到的是 scale range
      // 空间,**必须再 scale.invert 才是数据域**(selectionOf 同款两步换算——
      // 之前漏了第二步,点选排除用像素值当数据坐标比对,几乎点不中,用户反馈不灵敏)。
      const px = ox - plotRect.x;
      const py = oy - plotRect.y;
      const [rangeX, rangeY] = coordinate.invert([px, py]);
      const dataX = toNum(scales.x.invert(rangeX));
      const dataY = toNum(scales.y.invert(rangeY));
      if (!Number.isFinite(dataX) || !Number.isFinite(dataY)) return;
      const rows = lastPlotData;
      if (rows.length === 0) return;
      // 域跨度:可见行数据域归一化(找最近点用)
      let xMin = Infinity, xMax = -Infinity, yMin = Infinity, yMax = -Infinity;
      for (const r of rows) {
        const rx = toNum(r[xField]);
        const ry = Number(r[yField]);
        if (Number.isFinite(rx)) { if (rx < xMin) xMin = rx; if (rx > xMax) xMax = rx; }
        if (Number.isFinite(ry)) { if (ry < yMin) yMin = ry; if (ry > yMax) yMax = ry; }
      }
      const hit = findNearestDatum(rows, {
        xField, yField,
        clickX: dataX, clickY: dataY,
        xMin, xMax, yMin, yMax,
        // 像素阈值:点太远视为误点(排除模式下点击空白不动作)
        plotW: plotRect.w, plotH: plotRect.h, maxPixelDist: 48,
      });
      if (!hit) return;
      const s = seriesField ? String(hit[seriesField] ?? '') : null;
      excludePoints = new Set(excludePoints).add(pointKey(s, toNum(hit[xField])));
      persistFilter();
      requestUpdate();
    } catch { /* 坐标换算失败静默,不影响图 */ }
  }

  /// Tag 选点:plot:click 延迟后调用。两步反演同 applyPointExclude
  /// (coordinate.invert → scale.invert,time/log 均正确),吸附最近数据点
  /// (48px 阈值)——标签必须落在数据点上,点击空白不弹输入框。
  /// 命中后只记录候选点并弹输入框,文字确认才真正落标注。
  function pickTagAt(ox: number, oy: number) {
    if (!chart || !tagMode || !onAnnotationsChange) return;
    try {
      const coordinate = (chart as any).getCoordinate?.();
      const scales = (chart as any).getScale?.();
      if (!coordinate?.invert || !scales?.x?.invert || !scales?.y?.invert) return;
      const plotRect = getPlotRect();
      if (!plotRect) return;
      const px = ox - plotRect.x;
      const py = oy - plotRect.y;
      const [rangeX, rangeY] = coordinate.invert([px, py]);
      const dataX = toNum(scales.x.invert(rangeX));
      const dataY = toNum(scales.y.invert(rangeY));
      if (!Number.isFinite(dataX) || !Number.isFinite(dataY)) return;
      if (lastPlotData.length === 0) return;
      let xMin = Infinity, xMax = -Infinity, yMin = Infinity, yMax = -Infinity;
      for (const r of lastPlotData) {
        const rx = toNum(r[xField]);
        const ry = Number(r[yField]);
        if (Number.isFinite(rx)) { if (rx < xMin) xMin = rx; if (rx > xMax) xMax = rx; }
        if (Number.isFinite(ry)) { if (ry < yMin) yMin = ry; if (ry > yMax) yMax = ry; }
      }
      const snapped = findNearestDatum(lastPlotData, {
        xField, yField,
        clickX: dataX, clickY: dataY,
        xMin, xMax, yMin, yMax,
        plotW: plotRect.w, plotH: plotRect.h, maxPixelDist: 48,
      });
      if (!snapped) return; // 点击空白不选点
      pendingPick = {
        ax: toNum(snapped[xField]),
        ay: Number(snapped[yField]),
        px: ox,
        py: oy,
        series: seriesField ? String(snapped[seriesField] ?? '') : undefined,
      };
      tagText = '';
    } catch { /* 坐标换算失败静默,不影响图 */ }
  }

  /// 确认标签(Enter 或输入框失焦):新落点 push,editId 存在则只改 label。
  /// 空文字 = 取消(改标签时空文字删掉 label)。
  function commitTag() {
    const pick = pendingPick;
    if (!pick || !onAnnotationsChange) return;
    const label = tagText.trim();
    if (pick.editId) {
      onAnnotationsChange(
        annotations.map((a) => (a.id === pick.editId ? (label ? { ...a, label } : { ...a, label: undefined }) : a)),
      );
    } else {
      if (!label) { cancelTag(); return; }
      onAnnotationsChange([
        ...annotations,
        { id: newAnnotationId(), kind: 'point', x: pick.ax, y: pick.ay, label, ...(pick.series !== undefined ? { series: pick.series } : {}) },
      ]);
    }
    cancelTag();
  }

  function cancelTag() {
    pendingPick = null;
    tagText = '';
    if (tagTimer) {
      clearTimeout(tagTimer);
      tagTimer = null;
    }
  }

  /// 编辑已有标签(chips 点击):数据域坐标反算像素锚点(scale.map + coordinate.map),
  /// 失败回退图区左上角;输入框预填现有文字
  function editTag(id: string) {
    const a = annotations.find((x) => x.id === id);
    if (!a || a.kind !== 'point' || a.x === undefined || a.y === undefined || !onAnnotationsChange) return;
    let px = 12;
    let py = 12;
    try {
      const coordinate = (chart as any).getCoordinate?.();
      const scales = (chart as any).getScale?.();
      const plotRect = getPlotRect();
      if (coordinate?.map && scales?.x?.map && scales?.y?.map && plotRect) {
        const [mx, my] = coordinate.map([scales.x.map(a.x), scales.y.map(a.y)]);
        px = plotRect.x + mx;
        py = plotRect.y + my;
      }
    } catch { /* 回退默认锚点 */ }
    pendingPick = { ax: a.x, ay: a.y, px, py, series: a.series, editId: id };
    tagText = a.label ?? '';
  }

  /// 删除单条标注(chips × 按钮);空列表原样回调不发出
  function removeAnnotation(id: string) {
    if (!onAnnotationsChange) return;
    onAnnotationsChange(annotations.filter((a) => a.id !== id));
  }

  /// Tag 模式切换(与 Select/Exclude 互斥);模式瞬态不入库
  function toggleTag() {
    cancelTag();
    tagMode = !tagMode;
    if (tagMode) brushMode = 'none';
    requestUpdate();
  }

  /// 输入框锚点:点在输入框左下方,越界/贴顶时翻转并夹紧在容器内
  function tagInputPos(px: number, py: number): string {
    const w = container?.clientWidth ?? 300;
    const left = Math.max(4, Math.min(px + 6, w - 132));
    const top = py >= 36 ? py - 32 : py + 12;
    return `left: ${left}px; top: ${top}px;`;
  }

  /// plot 区域(canvas 内)原点与尺寸:遍历 G 场景找 className='plot' 的 rect。
  /// G 的 getBoundingClientRect 返回 viewport 相对,须再减 canvas 的 viewport 偏移。
  function getPlotRect(): { x: number; y: number; w: number; h: number } | null {
    const root: any = (chart as any)?.getContext?.().canvas?.document?.documentElement;
    if (!root) return null;
    let plot: any = null;
    const walk = (n: any) => {
      if (plot) return;
      if (n?.className === 'plot') { plot = n; return; }
      for (const c of n?.childNodes ?? []) walk(c);
    };
    walk(root);
    if (!plot?.getBoundingClientRect) return null;
    const canvasEl = (container?.querySelector('canvas') ?? null) as HTMLCanvasElement | null;
    const canvasRect = canvasEl?.getBoundingClientRect();
    const rect = plot.getBoundingClientRect();
    const originX = canvasRect ? (rect.x ?? rect.left) - canvasRect.left : (rect.x ?? rect.left ?? 0);
    const originY = canvasRect ? (rect.y ?? rect.top) - canvasRect.top : (rect.y ?? rect.top ?? 0);
    return { x: originX, y: originY, w: Number(rect.width) || 0, h: Number(rect.height) || 0 };
  }

  function cancelPointExclude() {
    if (clickExcludeTimer) {
      clearTimeout(clickExcludeTimer);
      clickExcludeTimer = null;
    }
  }

  function clearXWindow() {
    cancelPointExclude();
    cancelTag();
    if (xWindow === null) return;
    xWindow = null;
    persistFilter();
    requestUpdate();
  }

  function restoreExcluded() {
    if (excludeRanges.length === 0 && excludePoints.size === 0) return;
    excludeRanges = [];
    excludePoints = new Set();
    persistFilter();
    requestUpdate();
  }

  function toggleSelectMode() {
    cancelPointExclude();
    tagMode = false;
    brushMode = brushMode === 'select' ? 'none' : 'select';
    persistFilter();
    requestUpdate(); // interaction 开关随 options 重建(G2 update 会销毁/注入 brush 手势)
  }

  function toggleExcludeMode() {
    cancelPointExclude();
    tagMode = false;
    brushMode = brushMode === 'exclude' ? 'none' : 'exclude';
    persistFilter();
    requestUpdate();
  }

  function fmtBound(v: number): string {
    if (xIsTime) {
      return new Date(v).toLocaleString('en-US', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false });
    }
    return String(Math.round(v * 1000) / 1000);
  }

  /// 标签 chips 文案(Tag 模式清单;有文字优先显示文字)
  function annChipLabel(a: ChartAnnotation): string {
    if (a.kind === 'lineX') return `│ ${fmtBound(a.x!)}`;
    if (a.kind === 'lineY') return `─ ${fmtBound(a.y!)}`;
    const label = (a.label ?? '').trim();
    return label ? `${label} (${fmtBound(a.x!)}, ${fmtBound(a.y!)})` : `● (${fmtBound(a.x!)}, ${fmtBound(a.y!)})`;
  }

  /// 输入框弹出后自动聚焦(pendingPick 变化 → DOM 就绪 → focus)
  $effect(() => {
    if (pendingPick) tagInput?.focus();
  });

  /// G2 emitter 事件统一挂载/卸载(createChart 重建时旧实例已 destroy,只需新挂)。
  /// ?.防御:测试环境中 Chart mock 可能无 emitter 方法。
  function bindChartEvents(c: Chart) {
    c.on?.('brush:end', onBrushEnd);
    c.on?.('plot:click', onPlotClick);
  }

  function createChart() {
    stopPulse();
    chart?.destroy();
    const theme = g2Theme();
    chart = new Chart({
      container,
      autoFit: true,
      height,
      // G2 v5 运行时接受主题对象(chartTheme 注入链依赖),但 5.2 的 RuntimeOptions
      // 类型只标 theme?: string——类型滞后,按实际运行时行为断言
      ...(theme ? { theme: theme as unknown as string } : {}),
    });
    chart.options(buildOptions());
    bindChartEvents(chart);
    prevStructKey = structKey();
    pendingHotUpdate = false;
    renderAndPulse();
  }

  /// 数据/标记热更新:只换 options 重渲染,不重建 Chart 实例
  function hotUpdate() {
    if (!chart) return;
    chart.options(buildOptions());
    renderAndPulse();
  }

  // ─── 悬停期间推迟热更新(轮询渲染会打断 tooltip),移开后补一次渲染 ───
  let hoverPause = false;
  let pendingHotUpdate = false;

  function flushPendingHotUpdate() {
    hoverPause = false;
    if (pendingHotUpdate) {
      pendingHotUpdate = false;
      hotUpdate();
    }
  }

  /// props 变化 → 图表更新的命令式通道:use: action 的 update 在参数表达式
  /// 变化时被模板调用,不经过 $effect。悬停监听也挂在这里(action 挂载即注册)。
  function chartSync(node: HTMLDivElement, _params: { data: DataPoint[]; markers: Props['markers']; annotations: Props['annotations'] }) {
    const onEnter = () => { hoverPause = true; };
    node.addEventListener('pointerenter', onEnter);
    node.addEventListener('pointerleave', flushPendingHotUpdate);
    // 图内松开指针(拖框选/调手柄)也补一次 flush——hoverPause 只在 leave 恢复,
    // 手停在卡片上时 pending 永不执行,回放/实时流视觉上会"卡死"。拖完即恢复数据流,
    // 之后继续悬停看 tooltip 若被下一 tick 刷新,以「图继续运行」优先。
    const onWindowPointerUp = () => flushPendingHotUpdate();
    window.addEventListener('pointerup', onWindowPointerUp);
    // 双击还原显示窗口(TensorBoard 习惯);顺带取消挂起的点选排除(双击≠两次点选)
    node.addEventListener('dblclick', clearXWindow);
    return {
      update() {
        if (!chart) return; // onMount 尚未建图,由 onMount 用最新 props 创建
        if (structKey() !== prevStructKey) {
          createChart();
        } else if (hoverPause) {
          pendingHotUpdate = true;
        } else {
          hotUpdate();
        }
      },
      destroy() {
        node.removeEventListener('pointerenter', onEnter);
        node.removeEventListener('pointerleave', flushPendingHotUpdate);
        window.removeEventListener('pointerup', onWindowPointerUp);
        node.removeEventListener('dblclick', clearXWindow);
      },
    };
  }

  let offChartTheme: (() => void) | null = null;
  let resizeObs: ResizeObserver | null = null;

  onMount(() => {
    createChart();
    // 容器尺寸变化(如列数切换)时销毁重建,让 G2 autoFit 重新计算
    if (container && typeof ResizeObserver !== 'undefined') {
      resizeObs = new ResizeObserver(() => createChart());
      resizeObs.observe(container);
    }
    // 主题切换销毁重建(外部事件订阅,非 effect)
    offChartTheme = onChartThemeChange(() => createChart());
  });

  onDestroy(() => {
    offChartTheme?.();
    resizeObs?.disconnect();
    cancelPointExclude();
    stopPulse();
    chart?.destroy();
    chart = null;
  });
</script>

<div class="w-full">
  {#if title}
    <h3 class="text-sm font-semibold mb-2 text-foreground">{title}</h3>
  {/if}
  <div class="relative w-full">
    <div
      bind:this={container}
      class="w-full {brushMode !== 'none' || tagMode ? 'cursor-crosshair' : ''}"
      style="height: {height}px;"
      use:chartSync={{ data, markers, annotations }}
    ></div>
    <!-- 图内工具条(卡片右上):Select/Exclude 模式按钮(互斥,需先点按钮再操作)、
         恢复排除、显示窗口提示。仅图会话状态,文案英文。 -->
    <div class="absolute top-1 right-1 z-10 flex items-center gap-1">
      {#if xWindow}
        <button
          type="button"
          class="flex items-center gap-1 px-1.5 py-0.5 text-[10px] leading-none border border-border rounded bg-background/90 text-muted-foreground hover:text-foreground transition-colors"
          title="Visible range — click to reset (double-click chart also resets)"
          onclick={clearXWindow}
        >
          {fmtBound(xWindow[0])} ~ {fmtBound(xWindow[1])}
          <span aria-hidden="true">×</span>
        </button>
      {/if}
      {#if excludeCount > 0}
        <button
          type="button"
          class="flex items-center gap-1 px-1.5 py-0.5 text-[10px] leading-none border border-border rounded bg-background/90 text-muted-foreground hover:text-foreground transition-colors"
          title="Restore all exclusions"
          onclick={restoreExcluded}
        >
          Restore ({excludeCount})
        </button>
      {/if}
      {#if onSmoothToggle}
        <button
          type="button"
          class="flex items-center px-1.5 py-0.5 text-[10px] leading-none border rounded transition-colors {smoothOn
            ? 'border-primary/60 bg-primary/15 text-primary'
            : 'border-border bg-background/90 text-muted-foreground hover:text-foreground'}"
          title={smoothOn
            ? `Moving average on${smoothLabel ? ` (window ${smoothLabel})` : ''} — click to turn off`
            : 'Smooth: apply moving average to the lines'}
          aria-pressed={smoothOn}
          onclick={onSmoothToggle}
        >
          Smooth{smoothOn && smoothLabel ? ` ${smoothLabel}` : ''}
        </button>
      {/if}
      <button
        type="button"
        class="flex items-center px-1.5 py-0.5 text-[10px] leading-none border rounded transition-colors {brushMode === 'select'
          ? 'border-blue-500 bg-blue-500/15 text-blue-600 dark:text-blue-400'
          : 'border-border bg-background/90 text-muted-foreground hover:text-foreground'}"
        title={brushMode === 'select'
          ? 'Selecting: drag on chart to filter the x range (double-click to reset)'
          : 'Select mode: drag on chart to show only a range'}
        aria-pressed={brushMode === 'select'}
        onclick={toggleSelectMode}
      >
        Select
      </button>
      <button
        type="button"
        class="flex items-center px-1.5 py-0.5 text-[10px] leading-none border rounded transition-colors {brushMode === 'exclude'
          ? 'border-amber-500 bg-amber-500/15 text-amber-600 dark:text-amber-400'
          : 'border-border bg-background/90 text-muted-foreground hover:text-foreground'}"
        title={brushMode === 'exclude'
          ? 'Excluding: drag to exclude an x span, click a point to exclude it'
          : 'Exclude mode: remove outlier spans/points (y re-adapts)'}
        aria-pressed={brushMode === 'exclude'}
        onclick={toggleExcludeMode}
      >
        Exclude
      </button>
      {#if onAnnotationsChange}
        <button
          type="button"
          class="flex items-center gap-0.5 px-1.5 py-0.5 text-[10px] leading-none border rounded transition-colors {tagMode
            ? 'border-violet-500 bg-violet-500/15 text-violet-600 dark:text-violet-400'
            : 'border-border bg-background/90 text-muted-foreground hover:text-foreground'}"
          title={tagMode
            ? 'Tagging: click a data point, type a label (Esc cancels)'
            : 'Tag: click a data point to attach a label'}
          aria-pressed={tagMode}
          onclick={toggleTag}
        >
          <span aria-hidden="true">🏷</span> Tag
        </button>
      {/if}
    </div>
    <!-- 标签清单(仅 Tag 模式激活时):点文字改标签,点 × 删除;紫色系与按钮一致 -->
    {#if tagMode && annotations.length > 0 && onAnnotationsChange}
      <div class="absolute top-8 right-1 z-10 flex flex-col items-end gap-1">
        {#each annotations as a (a.id)}
          <div class="flex items-center border border-violet-500/50 rounded bg-background/90 text-[10px] leading-none overflow-hidden">
            <button
              type="button"
              class="px-1.5 py-0.5 text-violet-600 dark:text-violet-400 hover:bg-violet-500/10 transition-colors"
              title="Edit this label"
              onclick={() => editTag(a.id)}
            >
              {annChipLabel(a)}
            </button>
            <button
              type="button"
              class="px-1 py-0.5 text-muted-foreground hover:text-foreground border-l border-violet-500/30 transition-colors"
              title="Remove this annotation"
              onclick={() => removeAnnotation(a.id)}
            >
              <span aria-hidden="true">×</span>
            </button>
          </div>
        {/each}
      </div>
    {/if}
    <!-- 标签输入框(选点后弹出):Enter 确认 / Esc 取消 / 失焦确认 -->
    {#if pendingPick}
      <input
        bind:this={tagInput}
        bind:value={tagText}
        type="text"
        placeholder="label"
        maxlength="60"
        class="absolute z-20 w-32 px-1.5 py-1 text-[11px] border border-violet-500 rounded bg-background/95 text-foreground shadow-sm outline-none focus:border-violet-600"
        style={tagInputPos(pendingPick.px, pendingPick.py)}
        onkeydown={(ev) => {
          if (ev.key === 'Enter') commitTag();
          else if (ev.key === 'Escape') cancelTag();
        }}
        onblur={commitTag}
      />
    {/if}
  </div>
</div>
