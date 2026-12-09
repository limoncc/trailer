<script lang="ts">
  // ─── Widget 内容渲染分发(唯一扩展点:新增类型加一个分支) ───
  import { untrack } from 'svelte';
  import { chartPalette } from '$lib/charts/chartTheme.svelte';
  import LineChart from '$lib/charts/LineChart.svelte';
  import HistogramChart from '$lib/charts/HistogramChart.svelte';
  import G2SpecChart from '$lib/charts/G2SpecChart.svelte';
  import PCACard from '$lib/charts/PCACard.svelte';
  import type { PcaFigureRow, PcaGroup } from '$lib/pca/pcaTypes';
  import LandscapeCard from '$lib/charts/landscape/LandscapeCard.svelte';
  import type { LandscapeFigureRow, LandscapeGroup } from '$lib/charts/landscape/landscape';
  import MarkdownRenderer from '$lib/components/MarkdownRenderer.svelte';
  import {
    displayMetricName,
    canonicalKey,
    isSystemContext,
  } from '$lib/utils/systemMetrics';
  import { metricId } from '$lib/utils/metricGroups';
  import type { DashWidget, RunInfo } from '$lib/utils/dashboard';
  import { defaultWidgetTitle } from '$lib/utils/dashboard';
  import type { MetricRef } from '$lib/utils/explore';
  import type { BoardsData, MediaRow, MetricSeries } from './boardsData';
  import type { FilterPersistState } from '$lib/charts/lineFilter';
  import type { ChartAnnotation } from '$lib/charts/chartAnnotations';
  import InfoCard from './InfoCard.svelte';
  // ─── Explore 对比看板分支(scatter/pair/parallel/diff/summary)与多 run line ───
  import ScatterChart from '$lib/charts/ScatterChart.svelte';
  import ParallelChart from '$lib/charts/ParallelChart.svelte';
  import {
    buildScalarScatterRows,
    buildPairScatterRows,
    buildParallelData,
    scalarAxisName,
    safeFieldName,
  } from '$lib/utils/explore';
  import {
    PALETTE,
    computeConfigDiff,
    buildSummaryRows,
    formatStat,
    lineSeriesKey,
    shortMetricPath,
    fullMetricPath,
    type ExploreCtx,
  } from '$lib/utils/exploreWidgets';
  import * as Tabs from '$lib/components/ui/tabs';
  import { Badge } from '$lib/components/ui/badge';
  import { Separator } from '$lib/components/ui/separator';
  import * as Table from '$lib/components/ui/table';
  import {
    diffKeyRows,
    summaryMatrix,
    lowerIsBetter,
    mergeSummaryContexts,
    type SummaryStat,
  } from '$lib/utils/exploreViz';
  import { Trophy, Clock, ArrowDown, ArrowUp } from 'lucide-svelte';

  interface Props {
    widget: DashWidget;
    runId: string;
    metrics: MetricSeries[];
    data: BoardsData;
    /** 卡片内容区可用高度(px,line 图需要显式高度) */
    heightPx: number;
    /** run 运行中:line 图最新点显示绿色脉冲标记(同 Metrics 卡片) */
    running?: boolean;
    /** 信息卡状态文本用 */
    runState?: string;
    /** 信息卡所需的 run 元信息 */
    runInfo?: RunInfo;
    /** summary 卡视图态卡内标题改名(持久化 widget.title) */
    onTitleChange?: (title: string) => void;
    /** info 卡编辑态:瓦片 label 双击改名 */
    editing?: boolean;
    onLabelEdit?: (itemIdx: number, label: string) => void;
    /** info 卡编辑态:双击模型名改显示别名 */
    onModelLabelEdit?: (label: string) => void;
    /** line 卡 Select/Exclude 过滤状态变更 → 上抛写回 widget.filter 并入库 */
    onFilterChange?: (filter: FilterPersistState) => void;
    /** line 卡自定义标注变更 → 上抛写回 widget.annotations 并入库 */
    onAnnotationsChange?: (annotations: ChartAnnotation[]) => void;
    /** 全局回放步(Boards 回放);null = 非回放态 */
    replayStep?: number | null;
    /** 图上 Smooth 快捷按钮 → 写回 widget.smooth(0=关,>0=窗口) */
    onSmoothChange?: (smooth: number) => void;
    /** Explore 对比看板上下文;缺省 = Boards 单 run 原逻辑 */
    explore?: ExploreCtx;
  }

  let { widget, runId, metrics, data, heightPx, running = false, runState = '', runInfo, editing = false, onLabelEdit, onModelLabelEdit, onFilterChange, onAnnotationsChange, replayStep = null, onSmoothChange, onTitleChange, explore }: Props = $props();

  // ─── 视口内懒挂载:G2/Three 实例创建贵(单卡 100ms+),新增卡/整板加载时
  // 只渲染视口附近的卡,滚到附近(300px 预载)才挂载真实内容;一次性闩,之后保持
  // 挂载(指标轮询持续更新)。info 卡轻量,不参与懒挂载。
  // 400ms 轮询 rect 直到命中——不依赖 scroll/IO 事件(嵌入式环境事件不可靠),
  // 未命中卡片只有个位数,开销可忽略。 ───
  let hostEl = $state<HTMLElement | null>(null);
  let inView = $state(false);
  $effect(() => {
    if (!hostEl || inView || widget.type === 'info') return;
    const MARGIN = 300;
    const check = () => {
      if (inView || !hostEl) return;
      const r = hostEl.getBoundingClientRect();
      const vh = window.innerHeight || document.documentElement.clientHeight;
      if (r.bottom > -MARGIN && r.top < vh + MARGIN) inView = true;
    };
    check();
    const timer = setInterval(check, 400);
    return () => clearInterval(timer);
  });


  function seriesName(key: string, context: string): string {
    return displayMetricName(key, context) ?? (context ? `${key} [${context}]` : key);
  }

  // 单位族:所有指标同为系统指标且单位一致时,y 轴/tooltip 统一格式化
  function unitFamily(key: string, context: string): string | null {
    if (!isSystemContext(context)) return null;
    const c = canonicalKey(key, context);
    if (c === 'vram_used' || c === 'mem_used') return 'gb';
    if (c.endsWith('_util')) return 'pct';
    if (c === 'power_w') return 'w';
    if (c === 'temp_c') return 'c';
    return null;
  }

  const UNIT_FMT: Record<string, (v: number) => string> = {
    gb: (v) => `${(v / 1024).toFixed(1)} GB`,
    pct: (v) => `${Math.round(v * 100)}%`,
    w: (v) => `${Math.round(v)} W`,
    c: (v) => `${Math.round(v)}°C`,
  };

  // ─── line ───
  // 与 Metrics 卡片同款观感:smooth>0 时每条指标画「原始半透明线 + 平滑实线」两条。
  // series 命名 "<指标名>__raw" / "<指标名>__smooth",色板按指标序分配(同一指标两线同色),
  // 颜色由下方 lineColors 展开成成对色值({ name: [rawColor, solidColor] })。
  const RAW_ALPHA = '40';
  function withAlpha(hex: string, alphaHex: string): string {
    return /^#[0-9a-fA-F]{6}$/.test(hex) ? `${hex}${alphaHex}` : hex;
  }

  // ─── line 逻辑系列:Boards = 每指标一条(单 run);Explore = 每 (指标 × 可见 run) 一条 ───
  // cv = 该系列所属 run 在 colorBy 维度下的色值,供稳定配色查表
  interface LineSeries {
    name: string;
    /** 系列的 run 显示名(Explore);Boards 单 run 为空串 */
    label: string;
    /** 系列的指标(context/key 完整信息,表格分列用) */
    m: MetricRef;
    cv: string;
    groups: MetricSeries[];
  }
  let lineSeriesList = $derived.by((): LineSeries[] => {
    if (widget.type !== 'line') return [];
    if (explore) {
      // 着色按 run(缺省)时每 (run, 指标) 一个色键 —— 同 run 的多指标不再挤同一种颜色;
      // 选了 config/project 等维度时仍按该维度的值着色(用户主动要按值分组)
      const byRun = !widget.colorBy || widget.colorBy.kind === 'run';
      // 同名 run(run.name 相同、run_id 不同,如同一脚本起两次)→ label 加 run_id 前 6 位消歧:
      // 否则按 run 分组的组头撞名 → 组内两条 (s.name) 相同 → each_key_duplicate,整卡 "Widget failed to render"
      const idsByLabel = new Map<string, Set<string>>();
      if (byRun) {
        for (const g of metrics) {
          const lb = explore.labelOf(g.run_id ?? '');
          const set = idsByLabel.get(lb) ?? new Set<string>();
          set.add(g.run_id ?? '');
          idsByLabel.set(lb, set);
        }
      }
      const runLabel = (runId: string): string => {
        const lb = explore.labelOf(runId);
        const ids = idsByLabel.get(lb);
        return ids && ids.size > 1 ? `${lb} (${runId.slice(0, 6)})` : lb;
      };
      const raw: Array<{ label: string; m: (typeof widget.metrics)[number]; cv: string; groups: MetricSeries[] }> = [];
      for (const m of widget.metrics) {
        for (const g of metrics) {
          if (g.key !== m.key || g.context !== m.context) continue;
          const runId = g.run_id ?? '';
          // 勾选细化到 run:只画 run_ids 勾中的 run(undefined = 全部,与 lineSeriesKeys 同源)
          if (m.run_ids && !m.run_ids.includes(runId)) continue;
          const run = explore.runs.find((r) => r.run_id === runId);
          const cv = byRun ? lineSeriesKey(runId, m) : run ? explore.colorValueOf(run, widget.colorBy) : runId;
          // 着色按 run → 显示 run 名;按其他维度 → 显示该维度的值(project 名/config 值)
          const label = byRun ? (runId ? runLabel(runId) : '') : cv;
          raw.push({ label, m, cv, groups: [g] });
        }
      }
      // 显示名:<run>/<context 首段>/<key>(如 midtrain-x/train/loss);
      // 同卡内短名撞车(同 run 的 train/s1 与 train/s2 两级 context)才补全完整 context 消歧;
      // full 后仍撞(按值着色时不同 run 同 cv 同指标)→ 再追加 run_id 短码兜底,保证 each key / G2 domain 唯一
      const short = (x: (typeof raw)[number]) => `${x.label}/${shortMetricPath(x.m)}`;
      const full = (x: (typeof raw)[number]) => `${x.label}/${fullMetricPath(x.m)}`;
      const hits = new Map<string, number>();
      for (const x of raw) hits.set(short(x), (hits.get(short(x)) ?? 0) + 1);
      const names = raw.map((x) => ((hits.get(short(x)) ?? 0) > 1 ? full(x) : short(x)));
      const nameHits = new Map<string, number>();
      for (const n of names) nameHits.set(n, (nameHits.get(n) ?? 0) + 1);
      return raw.map((x, i) => ({
        name:
          (nameHits.get(names[i]) ?? 0) > 1
            ? `${names[i]} (${(x.groups[0]?.run_id ?? '').slice(0, 6)})`
            : names[i],
        label: x.label,
        m: x.m,
        cv: x.cv,
        groups: x.groups,
      }));
    }
    return widget.metrics
      .filter((m) => metrics.some((g) => g.key === m.key && g.context === m.context))
      .map((m) => ({
        name: seriesName(m.key, m.context),
        label: '',
        m,
        cv: '',
        groups: [metrics.find((g) => g.key === m.key && g.context === m.context)!],
      }));
  });
  let lineSeriesNames = $derived(lineSeriesList.map((s) => s.name));
  let lineSmoothOn = $derived(widget.type === 'line' && (widget.smooth ?? 0) > 0);

  // ─── Explore 系列清单(表格化图例):名 = <run>/<context>/<key>,色与曲线同源 ───
  // 首现序 = lineData 排序后的序 = G2 color domain 序 → 表格行序与曲线颜色一一对齐
  // 系列清单按名字母序(= 曲线 color domain 序),**不依赖 lineData** —— 否则被筛掉的
  // 行会从表里消失,就点不回来了
  interface LegendItem {
    name: string;
    run: string;
    context: string;
    metric: string;
    color: string;
    hidden: boolean;
  }
  const seriesLegend = $derived.by((): LegendItem[] => {
    if (widget.type !== 'line' || !explore) return [];
    // 只列**图上真的画了**的系列:batch-query 对无数据的 (run, 指标) 也回一个空组,
    // lineSeriesList 因此会含 6 run × N 指标的全组合,过滤掉空组才是"图有的指标"
    const drawn = (item: LineSeries) => item.groups.some((g) => g.points.length > 0);
    return [...lineSeriesList]
      .filter(drawn)
      .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
      .map((item) => ({
        name: item.name,
        run: item.label,
        context: item.m.context,
        metric: item.m.key,
        color: explore.colorOfValue(item.cv),
        hidden: hiddenSeries.has(item.name),
      }));
  });

  /** 层级树的层1:按 run 分组(legend 已按 name 排序 → 组序与组内序都稳定) */
  const seriesGroups = $derived.by((): Array<[string, LegendItem[]]> => {
    const map = new Map<string, LegendItem[]>();
    for (const item of seriesLegend) {
      const list = map.get(item.run);
      if (list) list.push(item);
      else map.set(item.run, [item]);
    }
    return [...map.entries()];
  });

  // smooth>0 时同一逻辑系列的两条线共用一个基色(色板索引按指标序而非 series 序)。
  // Explore:颜色是系列身份的函数(取稳定配色表),按 lineData 出现序展开 → 显隐不换色。
  let lineColors = $derived.by(() => {
    if (widget.type !== 'line') return PALETTE;
    // 图表主题激活时用主题色板,否则内置 AntV 10 色(与历史一致)
    const pal = chartPalette() ?? PALETTE;
    const out: string[] = [];
    if (explore) {
      // 按可见系列在 lineData 中的首现序(= 排序后的 domain 序)取稳定色,
      // 被筛掉的系列不占 range 槽位,G2 domain 与数组一一对齐
      const strip = (s: string) => (lineSmoothOn ? s.replace(/__(raw|smooth)$/, '') : s);
      const seen = new Map<string, string>();
      for (const row of lineData) {
        const key = strip(row.series);
        if (seen.has(key)) continue;
        const item = lineSeriesList.find((x) => x.name === key);
        seen.set(key, item ? explore.colorOfValue(item.cv) : pal[0]);
      }
      for (const color of seen.values()) {
        if (lineSmoothOn) out.push(withAlpha(color, RAW_ALPHA), color);
        else out.push(color);
      }
      return out;
    }
    lineSeriesNames.forEach((_, i) => {
      const base = pal[i % pal.length];
      if (lineSmoothOn) out.push(withAlpha(base, RAW_ALPHA), base);
      else out.push(base);
    });
    return out;
  });

  // 断点续训重启点:meta/restart 指标的 step 列表 → LineChart ◎ 标记(权威重启来源)。
  // 多 run overlay(带 seriesField)暂不标注:各 run 的 meta/restart 不同,需按 series 区分。
  const restartStepsForLine = $derived.by(() => {
    if (widget.type !== 'line') return [];
    const s = metrics.find((m) => m.key === 'restart' && m.context === 'meta');
    return s ? s.points.map((p) => p.step) : [];
  });

  let lineData = $derived.by(() => {
    if (widget.type !== 'line') return [];
    // wall_time 必须透传(LineChart 重启标记检测的输入,见 charts/restarts.ts)
    const rows: Array<{ step: number; value: number; series: string; wall_time?: number }> = [];
    const xWall = widget.xKind === 'wall_time';
    const win = (widget.smooth ?? 0) * 2 + 1;
    for (const s of lineSeriesList) {
      if (explore && hiddenSeries.has(s.name)) continue; // 筛选:被点掉的系列不画
      const name = s.name;
      for (const g of s.groups) {
        const pts = g.points
          .map((p) => ({
            step: xWall && p.wall_time != null ? p.wall_time * 1000 : p.step,
            value: p.value,
            ...(p.wall_time != null ? { wall_time: p.wall_time } : {}),
          }))
          .sort((a, b) => a.step - b.step);
        if (lineSmoothOn && pts.length > 1) {
          for (const p of pts) rows.push({ ...p, series: `${name}__raw` });
          const half = Math.floor(win / 2);
          for (let i = 0; i < pts.length; i++) {
            const slice = pts.slice(Math.max(0, i - half), Math.min(pts.length, i + half + 1));
            const avg = slice.reduce((sum, q) => sum + q.value, 0) / slice.length;
            rows.push({
              step: pts[i].step,
              value: avg,
              series: `${name}__smooth`,
              ...(pts[i].wall_time != null ? { wall_time: pts[i].wall_time } : {}),
            });
          }
        } else {
          for (const p of pts) rows.push({ ...p, series: name });
        }
      }
    }
    // 按 series 分组排序,保证 G2 连线连续(series 序:同指标的 raw 在 smooth 前)
    return rows.sort((a, b) => (a.series === b.series ? a.step - b.step : a.series < b.series ? -1 : 1));
  });
  let lineYFormat = $derived.by(() => {
    if (widget.type !== 'line') return undefined;
    const fams = widget.metrics.map((m) => unitFamily(m.key, m.context));
    if (fams.length === 0 || fams.some((f) => f === null)) return undefined;
    const first = fams[0]!;
    return fams.every((f) => f === first) ? UNIT_FMT[first] : undefined;
  });

  // 运行中:每条 series 的最新点做绿色脉冲标记(step 已是绘图坐标,wall_time 视图即 ms)。
  // Explore 多 run:按各系列所属 run 的运行态逐系列判断(卡级 running 只服务 Boards)。
  let lineMarkers = $derived.by(() => {
    if (widget.type !== 'line' || lineData.length === 0) return [];
    const live = new Set<string>();
    for (const s of lineSeriesList) {
      const rid = s.groups[0]?.run_id;
      const on = explore ? (rid ? explore.isRunning(rid) : false) : running;
      if (on) live.add(s.name);
    }
    if (live.size === 0) return [];
    // 平滑关闭时每条逻辑系列一个点;开启时原始线/平滑线各一个(与 Metrics 一致)
    const lastBySeries = new Map<string, { step: number; value: number }>();
    for (const row of lineData) {
      const key = lineSmoothOn ? row.series.replace(/__(raw|smooth)$/, '') : row.series;
      if (!live.has(key)) continue;
      lastBySeries.set(row.series, { step: row.step, value: row.value });
    }
    return [...lastBySeries.values()].map((p) => ({ ...p, color: '#22c55e' }));
  });

  // ─── Explore 专用卡数据(无 explore ctx 时渲染空态) ───
  let scatterRows = $derived.by(() => {
    if (widget.type !== 'scatter' || !explore) return null;
    return buildScalarScatterRows(explore.runs, widget.x, widget.y, widget.colorBy ?? { kind: 'run' });
  });
  let pairRows = $derived.by(() => {
    if (widget.type !== 'scatter-pair' || !explore) return null;
    return buildPairScatterRows(explore.runs, widget.x, widget.y, widget.colorBy ?? { kind: 'run' }, explore.series);
  });
  let parallelData = $derived.by(() => {
    if (widget.type !== 'parallel' || !explore) return null;
    return buildParallelData(explore.runs, widget.dims);
  });
  // parallel 的着色字段:取第一个 summary 维度(如 accuracy.last),缺省按 run
  let parallelMetricField = $derived.by(() => {
    if (widget.type !== 'parallel') return undefined;
    const s = widget.dims.find((d) => d.kind === 'summary');
    return s ? safeFieldName(scalarAxisName(s)) : undefined;
  });
  let diffRows = $derived.by(() =>
    widget.type === 'diff' && explore ? computeConfigDiff(explore.runs, widget.paths) : []
  );
  let summaryTable = $derived.by(() =>
    widget.type === 'summary' && explore
      ? mergeSummaryContexts(buildSummaryRows(explore.runs, widget.metrics))
      : null
  );

  // ─── Summary 卡视图态(矩阵热力):每指标独立口径(列头图标循环)+ 独立方向(列头箭头),均不入库 ───
  /** 单按钮口径循环:last → min → max(best 由用户自行判定,不内置) */
  type Stat3 = 'last' | 'min' | 'max';
  const STAT_CYCLE: Stat3[] = ['last', 'min', 'max'];
  const STAT_ICONS: Record<Stat3, typeof Clock> = { last: Clock, min: ArrowDown, max: ArrowUp };
  const STAT_LABEL: Record<Stat3, string> = { last: 'last', min: 'min', max: 'max' };
  /** 指标 key → 显式口径;缺省 last(原始最新值) */
  let metricStats = $state<Record<string, Stat3>>({});
  /** 综合依据 = 用户最后操作的指标;缺省(未操作)= 最后一个指标 */
  let refMetricKey = $state<string | null>(null);
  /** summary 卡内标题行(视图态):单击改名,onTitleChange 持久化 */
  let titleEditing = $state(false);
  let titleDraft = $state('');
  const cardTitle = $derived(defaultWidgetTitle(widget));
  function startTitleEdit() {
    titleDraft = cardTitle;
    titleEditing = true;
  }
  function commitTitle() {
    if (!titleEditing) return;
    titleEditing = false;
    const t = titleDraft.trim();
    if (t && t !== cardTitle) onTitleChange?.(t);
  }
  /** 改名输入框挂载即聚焦(避免 a11y autofocus 警告) */
  function focusOnMount(node: HTMLElement) {
    node.focus();
  }
  /** 指标 key(`${key}/${context}`) → 显式方向;缺省按 lowerIsBetter 推断 */
  let metricDirs = $state<Record<string, 'lower' | 'upper'>>({});

  let summaryLowers = $derived.by(() => {
    if (!summaryTable) return [];
    return summaryTable.metrics.map((m) => {
      const d = metricDirs[`${m.key}/${m.context}`];
      if (d) return d === 'lower';
      return lowerIsBetter(m, explore?.runs); // 与后端 best 同源的初始方向
    });
  });
  let summaryStats = $derived.by(() => {
    if (!summaryTable) return [];
    return summaryTable.metrics.map((m) => metricStats[`${m.key}/${m.context}`] ?? 'last');
  });
  /** 综合依据列(表头高亮):初始 = 最后一个指标 */
  let refIndex = $derived.by(() => {
    if (!summaryTable || summaryTable.metrics.length === 0) return -1;
    if (refMetricKey) {
      const i = summaryTable.metrics.findIndex((m) => `${m.key}/${m.context}` === refMetricKey);
      if (i >= 0) return i;
    }
    return summaryTable.metrics.length - 1;
  });
  let matrixView = $derived.by(() =>
    summaryTable
      ? summaryMatrix(summaryTable, { stats: summaryStats, lowers: summaryLowers, sortByIndex: refIndex })
      : null
  );
  let matrixRows = $derived.by(() => {
    if (!matrixView || !explore) return [];
    return matrixView.rows.map((r) => {
      const run = explore.runs.find((x) => x.run_id === r.runId);
      return {
        ...r,
        label: explore.labelOf(r.runId),
        color: run ? explore.colorOfValue(explore.colorValueOf(run)) : chartPalette()?.[0] ?? PALETTE[0],
      };
    });
  });
  /** 单按钮:单击循环口径(延迟触发),双击切方向 —— 双击时取消未决的单击 */
  let statBtnTimer: ReturnType<typeof setTimeout> | undefined;
  function onStatBtnClick(key: string) {
    if (statBtnTimer !== undefined) {
      clearTimeout(statBtnTimer);
      statBtnTimer = undefined;
      return; // 第二次 click = 双击前半,交给 dblclick 切方向
    }
    statBtnTimer = setTimeout(() => {
      statBtnTimer = undefined;
      cycleStat(key);
    }, 220);
  }
  function cycleStat(key: string) {
    const cur = (metricStats[key] ?? 'last') as Stat3;
    const i = STAT_CYCLE.indexOf(cur);
    metricStats = { ...metricStats, [key]: STAT_CYCLE[(i + 1) % STAT_CYCLE.length] };
    refMetricKey = key; // 最后操作的指标 = 综合依据
  }
  function flipDir(key: string, lower: boolean) {
    if (statBtnTimer !== undefined) {
      clearTimeout(statBtnTimer);
      statBtnTimer = undefined;
    }
    metricDirs = { ...metricDirs, [key]: lower ? 'upper' : 'lower' };
    refMetricKey = key;
  }

  /** 每键独立的基准 run(点击卡切换,视图态不入库;缺省 runs[0]) */
  let diffBases = $state<Record<string, string>>({});
  function setDiffBase(path: string, runId: string) {
    diffBases = { ...diffBases, [path]: runId };
  }
  let diffKeyList = $derived.by(() => {
    if (!(widget.type === 'diff' && explore)) return [];
    const e = explore;
    return diffKeyRows(e.runs, diffRows, {
      baseByPath: diffBases,
      colorOf: (r) => e.colorOfValue(e.colorValueOf(r)),
    });
  });

  // ─── hist ───
  let histFrames = $derived.by(() => {
    if (widget.type !== 'hist') return [];
    return data.histograms
      .filter((h) => h.key === widget.key && h.context === widget.context)
      .sort((a, b) => a.step - b.step);
  });

  // ─── pca:figures 表 kind='pca' 按 name 取整组(卡内滑块浏览 step);step 为数字时只看该步 ───
  let pcaGroup = $derived.by(() => {
    if (widget.type !== 'pca') return null;
    const rows = data.figures
      .filter((f) => f.kind === 'pca' && f.name === widget.name)
      .sort((a, b) => a.step - b.step) as PcaFigureRow[];
    const group: PcaGroup = {
      name: widget.name,
      rows: typeof widget.step === 'number' ? rows.filter((r) => r.step === widget.step) : rows,
    };
    return group;
  });

  // ─── landscape:figures 表 kind='landscape',结构与 pca 同法 ───
  let landscapeGroup = $derived.by(() => {
    if (widget.type !== 'landscape') return null;
    const rows: LandscapeFigureRow[] = data.figures
      .filter((f) => f.kind === 'landscape' && f.name === widget.name)
      .sort((a, b) => a.step - b.step);
    const group: LandscapeGroup = {
      name: widget.name,
      rows: typeof widget.step === 'number' ? rows.filter((r) => r.step === widget.step) : rows,
    };
    return group;
  });

  // ─── figure / text:name(+step,'latest'/缺省取最新) ───
  function resolveByName<T extends { name: string; step: number }>(
    rows: T[],
    name: string,
    step: 'latest' | number | undefined
  ): T | null {
    const matches = rows.filter((r) => r.name === name);
    if (matches.length === 0) return null;
    if (typeof step === 'number') {
      const hit = matches.find((r) => r.step === step);
      if (hit) return hit;
    }
    return matches.reduce((a, b) => (a.step >= b.step ? a : b));
  }

  let figureRow = $derived(
    widget.type === 'figure' ? resolveByName(data.figures, widget.name, widget.step) : null
  );
  let textRow = $derived(widget.type === 'text' ? resolveByName(data.texts, widget.name, widget.step) : null);
  let figureSpec = $derived.by(() => {
    if (!figureRow || figureRow.kind !== 'g2') return null;
    try {
      return JSON.parse(figureRow.body) as Record<string, unknown>;
    } catch {
      return null;
    }
  });

  // ─── table / media:按数字 id ───
  let tableRow = $derived(
    widget.type === 'table' ? (data.tables.find((t) => t.id === widget.tableId) ?? null) : null
  );
  let mediaRow = $derived(
    widget.type === 'media' ? (data.media.find((m) => m.id === widget.mediaId) ?? null) : null
  );

  function formatCell(val: unknown): string {
    if (val === null || val === undefined) return '—';
    if (typeof val === 'number') return val.toPrecision(4);
    return String(val);
  }

  let tableVisibleRows = $state(50);

  // ─── Explore 系列面板:JS hover 打开、fixed 定位(卡片 overflow-hidden 会裁掉
  //     absolute 浮层 —— "点开看不到东西"的根因);坐标在打开时记录 ───
  let seriesPanel = $state(false);
  let seriesAnchor = $state<HTMLElement | null>(null);
  let seriesPanelPos = $state({ x: 0, y: 0 });
  function openSeriesPanel() {
    if (!seriesAnchor) return;
    const r = seriesAnchor.getBoundingClientRect();
    seriesPanelPos = { x: r.left, y: r.bottom + 4 };
    seriesPanel = true;
  }

  // ─── Explore 系列筛选(会话态,不入库):点系列表格的行切换显隐 ───
  let hiddenSeries = $state<Set<string>>(new Set());
  function toggleSeries(name: string) {
    const next = new Set(hiddenSeries);
    if (next.has(name)) next.delete(name);
    else next.add(name);
    hiddenSeries = next;
  }

  // 媒体文件流需鉴权:fetch(带 token)→ object URL(同 MediaExplorer)。
  // 仅当卡片进入视口附近(inView)后才下载二进制媒体,避免屏外图片/视频/音频阻塞首屏;
  // 卸载时释放 ObjectURL 防内存泄漏。
  let blobUrls = $state<Map<number, string>>(new Map());
  $effect(() => {
    if (!inView || !mediaRow) return;
    const id = mediaRow.id;
    if (untrack(() => blobUrls.has(id))) return;
    const url = `/api/v1/runs/${encodeURIComponent(runId)}/media/${id}/file`;
    fetch(url)
      .then((r) => (r.ok ? r.blob() : Promise.reject(new Error(`HTTP ${r.status}`))))
      .then((b) => {
        untrack(() => {
          blobUrls = new Map(blobUrls).set(id, URL.createObjectURL(b));
        });
      })
      .catch(() => {});
  });
  $effect(() => {
    return () => {
      for (const u of untrack(() => blobUrls.values())) URL.revokeObjectURL(u);
    };
  });
</script>

<div bind:this={hostEl} class="h-full">
{#if widget.type !== 'info' && !inView}
  <!-- 未进入视口:占位(卡片高度由网格保证),滚到附近再挂载重型内容 -->
{:else if widget.type === 'line'}
  <!-- LineChart 始终挂载:回放从全局 min step 截断时本卡可能瞬时变空,
       用 {#if} 卸载会销毁组件 → 框选窗口/排除状态全部丢失(用户反馈:回放后排除消失)。
       空数据由 G2 graceful 渲染,占位文案仅作 overlay 提示。
       过滤状态经 widget.filter 随 layout 入库(initialFilter 恢复 + onFilterChange 写回)。 -->
  <!-- relative:系列按钮的定位上下文必须是内容区 —— 否则相对卡片(含 32px 标题栏)定位会压住标题 -->
  <div class="h-full flex flex-col relative" data-series-anchor>
    <!-- 表格化系列清单:色点 + run/context/key,行间横线区分(信息比曲线本身可靠辨认) -->
    <!-- 系列按钮:不占图高;hover 展开层级表格浮层,点行筛选显隐(会话态) -->
    {#if seriesLegend.length > 0}
      <!-- 绘图区顶部空白行(header 下沿、1.8 首行刻度上方),x 靠右避开 y 轴刻度列;
           相对内容区定位(见 data-series-anchor);mouseleave 在 wrapper(移入浮层不关闭) -->
      <div
        class="absolute top-1 left-16 z-30"
        data-series-toggle
        bind:this={seriesAnchor}
        role="group"
        onmouseleave={() => (seriesPanel = false)}
      >
        <button
          type="button"
          class="flex items-center gap-1 px-1.5 py-0.5 text-[10px] leading-none border border-border rounded bg-background/90 text-muted-foreground hover:text-foreground transition-colors"
          title="Series — hover to view and filter"
          onmouseenter={openSeriesPanel}
          onclick={openSeriesPanel}
        >
          <span aria-hidden="true">▤</span>
          Series {seriesLegend.filter((l) => !l.hidden).length}/{seriesLegend.length}
        </button>
        {#if seriesPanel}
        <div class="fixed z-50 pt-1" style="left: {seriesPanelPos.x}px; top: {seriesPanelPos.y}px" data-series-panel>
          <div
            class="w-[min(480px,84vw)] max-h-[55vh] overflow-auto bg-card/75 backdrop-blur-[4px] border border-border/50 rounded-md shadow-lg text-[11px]"
          >
            <div data-series-table data-has-head="true">
              <div
                class="px-2.5 py-1.5 bg-muted/50 border-b border-border/60 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground sticky top-0"
              >
                Series · {seriesLegend.length} — click a line to show/hide
              </div>
              <!-- 层级树:层1 = run 分组标题,层2 = 缩进的 context/指标;组间横线 -->
              {#each seriesGroups as [run, items] (run)}
                <div
                  data-series-group
                  class="flex items-center gap-1.5 px-2.5 pt-2 pb-1 border-t border-border/50 first:border-t-0"
                >
                  <span class="size-1.5 rounded-full bg-muted-foreground/40 shrink-0"></span>
                  <span class="font-semibold truncate" title={run}>{run}</span>
                  <span class="text-[10px] font-normal text-muted-foreground shrink-0">
                    {items.filter((i) => !i.hidden).length}/{items.length}
                  </span>
                </div>
                {#each items as s (s.name)}
                  <div
                    class="flex items-center gap-1.5 pl-7 pr-2.5 py-1 border-b border-border/30 last:border-b-0 cursor-pointer hover:bg-accent/50 {s.hidden
                      ? 'opacity-40'
                      : ''}"
                    data-series-row
                    data-series-hidden={s.hidden ? 'true' : 'false'}
                    role="button"
                    tabindex="0"
                    onclick={() => toggleSeries(s.name)}
                    onkeydown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        toggleSeries(s.name);
                      }
                    }}
                  >
                    <span
                      data-series-dot
                      class="size-2.5 rounded-full border border-black/10 shrink-0"
                      style="background: {s.color}"
                    ></span>
                    <span data-series-leaf class="font-mono truncate" title={s.name}>
                      {s.context ? `${s.context}/${s.metric}` : s.metric}
                    </span>
                  </div>
                {/each}
              {/each}
            </div>
          </div>
        </div>
        {/if}
      </div>
    {/if}
    <div class="relative flex-1 min-h-0">
    <LineChart
      data={lineData}
      height={heightPx}
      seriesField="series"
      colors={lineColors}
      restartSteps={restartStepsForLine}
      xIsTime={widget.xKind === 'wall_time'}
      logX={widget.xLog === true}
      logY={widget.yLog === true}
      smoothOn={lineSmoothOn}
      smoothLabel={lineSmoothOn ? String(widget.smooth ?? 0) : ''}
      onSmoothToggle={onSmoothChange
        ? () => onSmoothChange(lineSmoothOn ? 0 : 5)
        : undefined}
      yFormat={lineYFormat}
      markers={lineMarkers}
      initialFilter={widget.filter}
      {onFilterChange}
      annotations={widget.annotations ?? []}
      {onAnnotationsChange}
    />
    {#if lineData.length === 0}
      <div
        class="absolute inset-0 flex items-center justify-center text-xs text-muted-foreground pointer-events-none"
      >
        Waiting for metric data…
      </div>
    {/if}
    </div>
  </div>
{:else if widget.type === 'hist'}
  {#if histFrames.length === 0}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      No histogram frames yet
    </div>
  {:else}
    <!-- 完整分布视图可能高于卡片:容器可滚动;≤12 列(约 1/3 板宽)用 compact 模式隐藏坐标轴,挤成竖排不可读 -->
    <div class="h-full overflow-auto">
      <HistogramChart data={histFrames} key={widget.key} context={widget.context} compact={widget.w <= 12} followStep={replayStep} />
    </div>
  {/if}
{:else if widget.type === 'pca'}
  {#if !pcaGroup || pcaGroup.rows.length === 0}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      PCA data not found
    </div>
  {:else}
    <PCACard group={pcaGroup} chromeless chartHeight={Math.max(160, heightPx - 120)} followStep={replayStep} />
  {/if}
{:else if widget.type === 'landscape'}
  {#if !landscapeGroup || landscapeGroup.rows.length === 0}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      Landscape data not found
    </div>
  {:else}
    <LandscapeCard group={landscapeGroup} chromeless chartHeight={Math.max(160, heightPx - 130)} followStep={replayStep} />
  {/if}
{:else if widget.type === 'figure'}
  {#if !figureRow}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      Figure not found
    </div>
  {:else if figureRow.kind === 'png'}
    <div class="h-full overflow-auto flex items-start justify-center">
      <img
        src="data:image/png;base64,{figureRow.body}"
        alt={figureRow.name}
        class="max-w-full h-auto rounded"
        loading="lazy"
      />
    </div>
  {:else if figureSpec}
    <G2SpecChart spec={figureSpec} height={Math.max(200, heightPx)} />
  {:else}
    <div class="h-full flex items-center justify-center text-xs text-destructive">Invalid G2 spec</div>
  {/if}
{:else if widget.type === 'text'}
  {#if !textRow}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      Text entry not found
    </div>
  {:else}
    <div class="h-full overflow-auto px-1 text-sm leading-relaxed">
      <MarkdownRenderer content={textRow.body} />
    </div>
  {/if}
{:else if widget.type === 'table'}
  {#if !tableRow}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      Table not found
    </div>
  {:else}
    <div class="h-full overflow-auto border border-border rounded">
      <table class="w-full text-xs">
        <thead>
          <tr>
            <th class="px-2 py-1.5 text-left text-muted-foreground font-medium sticky top-0 bg-muted/50 border-b border-border">#</th>
            {#each tableRow.columns as col}
              <th class="px-2 py-1.5 text-left text-muted-foreground font-medium sticky top-0 bg-muted/50 border-b border-border whitespace-nowrap">{col}</th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each tableRow.data.slice(0, tableVisibleRows) as row, i}
            <tr class="border-b border-border/50 hover:bg-accent/30 even:bg-muted/10">
              <td class="px-2 py-1 text-muted-foreground">{i}</td>
              {#each row as cell}
                <td class="px-2 py-1 whitespace-nowrap">{formatCell(cell)}</td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
      {#if tableRow.data.length > tableVisibleRows}
        <div class="text-center py-1.5 border-t border-border">
          <button
            class="px-3 py-1 text-xs text-muted-foreground hover:text-foreground"
            onclick={() => (tableVisibleRows += 50)}
          >
            Show more ({tableRow.data.length - tableVisibleRows} remaining)
          </button>
        </div>
      {/if}
    </div>
  {/if}
{:else if widget.type === 'media'}
  {#if !mediaRow}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">
      Media not found
    </div>
  {:else if !blobUrls.has(mediaRow.id)}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">Loading media…</div>
  {:else if mediaRow.kind === 'image'}
    <div class="h-full overflow-auto flex items-start justify-center">
      <img src={blobUrls.get(mediaRow.id)} alt={mediaRow.name} class="max-w-full h-auto rounded border border-border" />
    </div>
  {:else if mediaRow.kind === 'video'}
    <video controls class="max-w-full max-h-full rounded" preload="metadata">
      <source src={blobUrls.get(mediaRow.id)} />
    </video>
  {:else}
    <audio controls class="w-full" preload="metadata">
      <source src={blobUrls.get(mediaRow.id)} />
    </audio>
  {/if}
{:else if widget.type === 'scatter'}
  {#if !scatterRows}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">Select runs to plot</div>
  {:else}
    <ScatterChart
      data={scatterRows.rows as Array<{ x: number; y: number; [k: string]: unknown }>}
      xField="x"
      yField="y"
      colorField={scatterRows.colorField}
      logX={widget.xLog === true}
      logY={widget.yLog === true}
      regression={widget.regression === true}
      height={heightPx}
    />
  {/if}
{:else if widget.type === 'scatter-pair'}
  {#if !pairRows}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">Select runs to plot</div>
  {:else}
    <ScatterChart
      data={pairRows.rows as Array<{ x: number; y: number; [k: string]: unknown }>}
      xField="x"
      yField="y"
      colorField={pairRows.colorField}
      height={heightPx}
    />
  {/if}
{:else if widget.type === 'parallel'}
  {#if !parallelData}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">Select runs to plot</div>
  {:else}
    <ParallelChart data={parallelData.rows} dimensions={parallelData.dimensions} metricField={parallelMetricField} height={heightPx} title="Parallel" />
  {/if}
{:else if widget.type === 'diff'}
  {#if !explore || explore.runs.length < 2}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">Select 2+ runs to diff</div>
  {:else if diffKeyList.length === 0}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">No config differences</div>
  {:else}
    <!-- 一个 config 键一行卡片流;点任意 run 卡 → 该卡为基准(base)重算 Δ -->
    <div class="h-full overflow-auto flex flex-col gap-1.5" data-diff-card>
      {#each diffKeyList as kr (kr.path)}
        <div data-diff-key-row data-path={kr.path} data-same={kr.same ? 'true' : 'false'}>
          <div class="flex items-center gap-1.5 pb-0.5">
            <span class="size-2 rounded-full shrink-0 {kr.same ? 'bg-muted-foreground/40' : 'bg-destructive'}"></span>
            <span class="font-mono text-xs font-semibold truncate" title={kr.path}>{kr.path}</span>
            <span class="text-[10px] text-muted-foreground font-mono shrink-0"># {kr.valueType}</span>
            <Badge variant={kr.same ? 'secondary' : 'destructive'} class="ml-auto shrink-0" data-diff-flag>
              {kr.same ? 'same' : 'diff'}
            </Badge>
          </div>
          <div class="flex flex-wrap gap-1.5">
            {#each kr.cards as card (card.runId)}
              {@const run = explore.runs.find((x) => x.run_id === card.runId)}
              <!-- 同名 run 靠 id 前 6 位区分;labelOf 已是 name ?? rid12 的统一口径 -->
              {@const runLabel = run?.name ? `${explore.labelOf(card.runId)} (${card.runId.slice(0, 6)})` : explore.labelOf(card.runId)}
              <button
                type="button"
                data-diff-run-card
                data-run-id={card.runId}
                data-base={card.isBase ? 'true' : 'false'}
                onclick={() => setDiffBase(kr.path, card.runId)}
                class="flex-1 min-w-[128px] rounded-lg border p-1.5 text-left transition-colors {card.isBase
                  ? 'border-primary ring-1 ring-primary'
                  : 'border-border hover:bg-accent/40'}"
              >
                <div class="flex items-center gap-1.5">
                  <span class="size-2 rounded-full shrink-0" style="background:{card.color}"></span>
                  <span class="min-w-0 flex-1 truncate text-[11px] text-muted-foreground" title={runLabel}>{runLabel}</span>
                  <span
                    class="size-5 rounded-full grid place-items-center shrink-0 text-[10px] font-bold text-white"
                    style="background:{card.color}"
                  >{card.seq}</span>
                  {#if card.isBase}
                    <Trophy class="size-3.5 shrink-0 text-amber-500" />
                  {/if}
                </div>
                <div class="mt-0.5 font-mono text-xl font-semibold leading-none" style="color:{card.color}">{card.value}</div>
                <div class="mt-0.5 text-[10px] text-muted-foreground">
                  {#if card.deltaPct != null}
                    Δ {card.deltaPct >= 0 ? '+' : ''}{card.deltaPct.toFixed(1)}%
                  {:else}
                    Δ —
                  {/if}
                </div>
              </button>
            {/each}
          </div>
        </div>
      {/each}
    </div>
  {/if}
{:else if widget.type === 'summary'}
  {#if !summaryTable || summaryTable.metrics.length === 0}
    <div class="h-full flex items-center justify-center text-xs text-muted-foreground">Runs have no summary yet</div>
  {:else}
    <!-- 多指标矩阵热力:圆角色块 + 宽间距;列内独立归一着色,白点=列最优;
         单按钮双职责(单击循环口径 last/min/max,双击翻方向);Rank = 最后操作指标的名次 -->
    <div class="h-full overflow-auto" data-summary-card>
      {#if !editing}
        <div class="px-3 pt-1.5 pb-0.5" data-summary-title>
          {#if titleEditing}
            <input
              data-summary-title-input
              class="w-full max-w-[240px] px-1.5 py-0.5 text-xs border border-border rounded bg-background"
              bind:value={titleDraft}
              use:focusOnMount
              onkeydown={(e) => {
                if (e.key === 'Enter') commitTitle();
                if (e.key === 'Escape') { titleEditing = false; }
              }}
              onblur={commitTitle}
            />
          {:else}
            <button
              type="button"
              class="text-xs font-semibold truncate max-w-full text-left hover:text-primary transition-colors"
              title="Click to rename"
              onclick={startTitleEdit}
            >{cardTitle}</button>
          {/if}
        </div>
      {/if}

      <Table.Root class="w-full text-xs border-separate border-spacing-1">
        <Table.Header>
          <Table.Row class="hover:bg-transparent">
            <Table.Head class="sticky top-0 left-0 z-20 h-auto pl-3 pr-3 py-1 bg-card text-muted-foreground text-[11px]">Run</Table.Head>
            {#each summaryTable.metrics as m (m.key + '/' + m.context)}
              {@const mkey = `${m.key}/${m.context}`}
              {@const lower = summaryLowers[summaryTable.metrics.indexOf(m)] ?? true}
              <Table.Head class="sticky top-0 z-10 h-auto px-2 py-1 bg-card whitespace-nowrap text-xs">
                {@const stat = summaryStats[summaryTable.metrics.indexOf(m)] ?? 'last'}
                {@const StatIcon = STAT_ICONS[stat]}
                <span class="inline-flex items-center gap-1.5 {summaryTable.metrics.indexOf(m) === refIndex ? 'font-semibold text-foreground' : 'text-foreground/80'}">
                  {shortMetricPath(m)}
                  <!-- 单按钮双职责:单击循环口径(last/min/max),双击翻转方向 -->
                  <button
                    type="button"
                    data-matrix-btn={mkey}
                    data-lower={lower ? 'true' : 'false'}
                    data-ref={summaryTable.metrics.indexOf(m) === refIndex ? 'true' : 'false'}
                    title="stat: {stat} · direction: {lower ? 'lower is better' : 'higher is better'} (click: cycle stat, double-click: flip)"
                    aria-label="stat-direction"
                    class="inline-flex items-center justify-center gap-0.5 h-4 px-1 rounded border text-[9px] leading-none transition-colors {lower
                      ? 'border-red-500/40 bg-red-500/15 text-red-500'
                      : 'border-emerald-500/40 bg-emerald-500/15 text-emerald-600'}"
                    onclick={() => onStatBtnClick(mkey)}
                    ondblclick={() => flipDir(mkey, lower)}
                  >
                    <StatIcon class="size-3" />
                    <span>{lower ? '↓' : '↑'}</span>
                  </button>
                </span>
              </Table.Head>
            {/each}
            <Table.Head class="sticky top-0 z-10 h-auto px-2 py-1 bg-card text-right text-xs font-medium">Rank</Table.Head>
          </Table.Row>
        </Table.Header>
        <Table.Body>
          {#each matrixRows as row (row.runId)}
            <Table.Row data-matrix-row data-run-id={row.runId} class="hover:bg-transparent">
              <Table.Cell class="sticky left-0 z-10 bg-card pl-3 pr-3 py-1 whitespace-nowrap">
                <span class="flex items-center gap-2">
                  <span data-matrix-dot class="size-2 rounded-full border border-black/10 shrink-0" style="background:{row.color}"></span>
                  <span class="text-xs font-semibold">{row.label}</span>
                </span>
              </Table.Cell>
              {#each row.cells as cell, ci (ci)}
                <Table.Cell
                  data-matrix-cell
                  data-best={cell.isBest ? 'true' : 'false'}
                  data-metric={summaryTable.metrics[ci].key + '/' + summaryTable.metrics[ci].context}
                  class="relative rounded-lg px-3 py-1.5 text-center font-mono tabular-nums"
                  style={cell.t != null ? `background: color-mix(in srgb, var(--primary) ${Math.round(5 + cell.t * 95)}%, var(--card))` : 'background: var(--muted)'}
                >
                  <span class="text-sm font-semibold {cell.t != null && cell.t > 0.5 ? 'text-primary-foreground' : ''}">{cell.display}</span>
                  {#if cell.isBest}
                    <span data-matrix-best class="absolute top-1.5 right-1.5 size-2 rounded-full bg-white shadow-sm border border-black/10"></span>
                  {/if}
                </Table.Cell>
              {/each}
              {@const rank = refIndex >= 0 ? row.ranks[refIndex] : Math.round(row.avgRank)}
              <Table.Cell class="px-2 py-1 text-center whitespace-nowrap">
                <div class="text-sm font-semibold leading-none {rank === 1 ? 'text-primary' : 'text-foreground'}">{rank}{rank === 1 ? ' ★' : ''}</div>
                <div class="text-[8px] text-muted-foreground leading-none mt-0.5">
                  {refIndex >= 0 ? shortMetricPath(summaryTable.metrics[refIndex]) : ''}
                </div>
              </Table.Cell>
            </Table.Row>
          {/each}
        </Table.Body>
      </Table.Root>

      <div data-matrix-legend class="sticky bottom-0 bg-card px-3 py-1 flex items-center gap-2 text-[10px] text-muted-foreground">
        <span>worse</span>
        <span class="h-1.5 w-20 rounded-full border border-border/60" style="background: linear-gradient(to right, var(--card), var(--primary))"></span>
        <span>better</span>
        <span class="flex items-center gap-1"><span class="size-2 rounded-full bg-white shadow-sm border border-black/10 inline-block"></span> = column best</span>
        <span class="ml-auto">click: cycle stat (last/min/max) · double-click: flip</span>
      </div>
    </div>
  {/if}
{:else if widget.type === 'info'}
  <InfoCard {widget} {metrics} {running} {runState} {runInfo} {editing} {onLabelEdit} {onModelLabelEdit} />
{/if}
</div>
