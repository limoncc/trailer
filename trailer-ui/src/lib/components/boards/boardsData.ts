import type { HistogramPoint } from '$lib/charts/HistogramChart.svelte';
import type { DashWidget } from '$lib/utils/dashboard';
import type { MetricRef } from '$lib/utils/explore';

// ─── Boards 面板的数据层:run 页五类 log 的按需拉取与增量合并 ───
// row 类型与各 Explorer 内部定义保持同构(figures/texts/media 无 id 的以 name+step 引用)

export interface FigureRow {
  run_id: string;
  step: number;
  name: string;
  /** 端点可按 kinds 过滤(pca/landscape/png/g2/model) */
  kind: string;
  body: string;
}

export interface TextRow {
  run_id: string;
  step: number;
  name: string;
  body: string;
}

export interface TableRow {
  id: number;
  run_id: string;
  step: number;
  name: string;
  columns: string[];
  data: unknown[][];
  row_count: number;
}

export interface MediaRow {
  id: number;
  run_id: string;
  step: number;
  name: string;
  kind: 'image' | 'video' | 'audio';
  ext: string;
  size: number;
}

export interface MetricSeries {
  key: string;
  context: string;
  points: Array<{ step: number; value: number; idx: number; wall_time?: number }>;
  /** 来源 run(Explore 多 run 展平);Boards 单 run 不传 → 原逻辑不变 */
  run_id?: string;
}

export interface BoardsData {
  histograms: HistogramPoint[];
  figures: FigureRow[];
  texts: TextRow[];
  tables: TableRow[];
  media: MediaRow[];
}

export const EMPTY_BOARDS_DATA: BoardsData = {
  histograms: [],
  figures: [],
  texts: [],
  tables: [],
  media: [],
};

/** 看板实际需要的日志数据类型集合(未出现的类型绝不发网络请求) */
export interface BoardsNeed {
  histograms?: boolean;
  /** 需要拉取的 figure kinds(如 ['png', 'g2'] / ['pca'] / ['landscape']) */
  figureKinds?: string[];
  texts?: boolean;
  /** 仅拉表元数据列表(include_data=false,供 WidgetPicker 挑选表) */
  tableList?: boolean;
  /** 按需拉取指定 tableId 的完整数据(走 /tables/{id}) */
  tableIds?: number[];
  media?: boolean;
}

/** 打开 WidgetPicker 时的完整元数据需求(表格仅拿元信息不含大 data 矩阵) */
export const ALL_PICKER_NEED: BoardsNeed = {
  histograms: true,
  figureKinds: ['png', 'g2', 'pca', 'landscape'],
  texts: true,
  tableList: true,
  media: true,
};

/** 从当前看板的 widgets 精确推导需要的日志数据类型 */
export function collectBoardsNeed(widgets: DashWidget[]): BoardsNeed {
  const figureKinds = new Set<string>();
  const tableIds = new Set<number>();
  let histograms = false;
  let texts = false;
  let media = false;

  for (const w of widgets) {
    if (w.type === 'hist') histograms = true;
    else if (w.type === 'figure') {
      figureKinds.add('png');
      figureKinds.add('g2');
    } else if (w.type === 'pca') figureKinds.add('pca');
    else if (w.type === 'landscape') figureKinds.add('landscape');
    else if (w.type === 'text') texts = true;
    else if (w.type === 'table' && typeof w.tableId === 'number') tableIds.add(w.tableId);
    else if (w.type === 'media') media = true;
  }

  return {
    histograms,
    figureKinds: [...figureKinds].sort(),
    texts,
    tableList: false,
    tableIds: [...tableIds].sort((a, b) => a - b),
    media,
  };
}

/** 从当前看板的 widgets 提取所需的去重指标列表(line 曲线 + info 指标瓦片) */
export function collectBoardMetrics(widgets: DashWidget[]): MetricRef[] {
  const seen = new Set<string>();
  const out: MetricRef[] = [];
  const add = (key: string, context: string) => {
    const k = `${key}\u0000${context}`;
    if (seen.has(k)) return;
    seen.add(k);
    out.push({ key, context });
  };
  for (const w of widgets) {
    if (w.type === 'line') {
      for (const m of w.metrics) add(m.key, m.context);
    } else if (w.type === 'info') {
      for (const it of w.items) {
        if (it.src === 'metric') add(it.key, it.context);
      }
    }
  }
  return out;
}

/** 计算尚未满足的需求差集(避免切换子看板/重复打开 picker 时重复拉取已加载类型) */
export function diffBoardsNeed(target: BoardsNeed, loaded: BoardsNeed): BoardsNeed {
  const loadedKinds = new Set(loaded.figureKinds ?? []);
  const loadedTables = new Set(loaded.tableIds ?? []);
  return {
    histograms: Boolean(target.histograms && !loaded.histograms),
    figureKinds: (target.figureKinds ?? []).filter((k) => !loadedKinds.has(k)),
    texts: Boolean(target.texts && !loaded.texts),
    tableList: Boolean(target.tableList && !loaded.tableList),
    tableIds: (target.tableIds ?? []).filter((id) => !loadedTables.has(id)),
    media: Boolean(target.media && !loaded.media),
  };
}

export function mergeBoardsNeed(a: BoardsNeed, b: BoardsNeed): BoardsNeed {
  return {
    histograms: Boolean(a.histograms || b.histograms),
    figureKinds: [...new Set([...(a.figureKinds ?? []), ...(b.figureKinds ?? [])])].sort(),
    texts: Boolean(a.texts || b.texts),
    tableList: Boolean(a.tableList || b.tableList),
    tableIds: [...new Set([...(a.tableIds ?? []), ...(b.tableIds ?? [])])].sort((x, y) => x - y),
    media: Boolean(a.media || b.media),
  };
}

export function isBoardsNeedEmpty(need: BoardsNeed): boolean {
  return (
    !need.histograms &&
    (!need.figureKinds || need.figureKinds.length === 0) &&
    !need.texts &&
    !need.tableList &&
    (!need.tableIds || need.tableIds.length === 0) &&
    !need.media
  );
}

async function getJson<T>(url: string, fetchImpl: typeof fetch = fetch): Promise<T> {
  const resp = await fetchImpl(url);
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return (await resp.json()) as T;
}

function maxStepOf<T extends { step: number }>(rows: T[]): number | undefined {
  if (rows.length === 0) return undefined;
  let mx = rows[0].step;
  for (let i = 1; i < rows.length; i++) {
    if (rows[i].step > mx) mx = rows[i].step;
  }
  return mx;
}

export interface FetchBoardsOptions {
  /** 轮询时传 true:对已有数据自动附带 after_step 仅拉增量 */
  incremental?: boolean;
  /** 可选注入 fetch(供单测 mock) */
  fetchImpl?: typeof fetch;
}

/**
 * 按需拉取看板所需的 log 数据并增量合并到 prev:
 * - 不传 need 时兼容旧行为(拉全部 5 类)
 * - 传 need 时仅拉取实际需要的类型;空 need 直接 0 次请求返回 prev
 * - incremental=true 时各类附带 after_step 仅拉新步数并原地去重合并
 */
export async function fetchBoardsData(
  runId: string,
  prev?: BoardsData,
  need?: BoardsNeed,
  opts?: FetchBoardsOptions,
): Promise<BoardsData> {
  const base = prev ?? EMPTY_BOARDS_DATA;
  const effNeed: BoardsNeed = need ?? {
    histograms: true,
    figureKinds: ['png', 'g2', 'pca', 'landscape', 'model'],
    texts: true,
    tableList: true,
    media: true,
  };
  if (isBoardsNeedEmpty(effNeed)) return base;

  const enc = encodeURIComponent(runId);
  const inc = opts?.incremental ?? false;
  const fx = opts?.fetchImpl ?? fetch;

  const safe = async <T>(p: Promise<T>, fallback: T): Promise<T> => {
    try {
      return await p;
    } catch {
      return fallback;
    }
  };

  // 1) Histograms
  const histPromise: Promise<HistogramPoint[] | null> = effNeed.histograms
    ? (() => {
        const after = inc ? maxStepOf(base.histograms) : undefined;
        const qs = after !== undefined ? `?after_step=${after}` : '';
        return safe<HistogramPoint[] | null>(
          getJson<HistogramPoint[]>(`/api/v1/runs/${enc}/histograms${qs}`, fx),
          null,
        );
      })()
    : Promise.resolve(null);

  // 2) Figures(按 kind 精确过滤;增量轮询时按各 kind 各自最大 step 避免跨 kind 漏步)
  const figKinds = effNeed.figureKinds ?? [];
  const figPromise: Promise<FigureRow[] | null> =
    figKinds.length > 0
      ? (async () => {
          if (!inc) {
            const qs = `?kinds=${encodeURIComponent(figKinds.join(','))}`;
            return safe<FigureRow[] | null>(
              getJson<FigureRow[]>(`/api/v1/runs/${enc}/figures${qs}`, fx),
              null,
            );
          }
          // 增量模式:按相同 after_step 分桶合并请求(通常只有 1~2 桶),避免跨 kind 最大步不一致丢帧
          const buckets = new Map<string, string[]>();
          for (const k of figKinds) {
            const existing = base.figures.filter((f) => f.kind === k);
            const after = maxStepOf(existing);
            const bucketKey = after === undefined ? 'all' : String(after);
            const list = buckets.get(bucketKey) ?? [];
            list.push(k);
            buckets.set(bucketKey, list);
          }
          const parts = await Promise.all(
            [...buckets.entries()].map(([bk, ks]) => {
              const afterPart = bk === 'all' ? '' : `&after_step=${bk}`;
              const url = `/api/v1/runs/${enc}/figures?kinds=${encodeURIComponent(ks.join(','))}${afterPart}`;
              return safe<FigureRow[] | null>(getJson<FigureRow[]>(url, fx), null);
            }),
          );
          if (parts.every((p) => p === null)) return null;
          return parts.flatMap((p) => p ?? []);
        })()
      : Promise.resolve(null);

  // 3) Texts
  const textPromise: Promise<TextRow[] | null> = effNeed.texts
    ? (() => {
        const after = inc ? maxStepOf(base.texts) : undefined;
        const qs = after !== undefined ? `?after_step=${after}` : '';
        return safe<TextRow[] | null>(
          getJson<TextRow[]>(`/api/v1/runs/${enc}/texts${qs}`, fx),
          null,
        );
      })()
    : Promise.resolve(null);

  // 4) Tables:tableList 用 include_data=false 仅拉元信息;tableIds 走 /tables/{id} 按需拉完整表体
  const tableListPromise: Promise<TableRow[] | null> = effNeed.tableList
    ? (() => {
        const after = inc ? maxStepOf(base.tables) : undefined;
        const afterPart = after !== undefined ? `&after_step=${after}` : '';
        return safe<TableRow[] | null>(
          getJson<TableRow[]>(`/api/v1/runs/${enc}/tables?include_data=false${afterPart}`, fx),
          null,
        );
      })()
    : Promise.resolve(null);

  const tableIdsToFetch = (effNeed.tableIds ?? []).filter((id) => {
    const existing = base.tables.find((t) => t.id === id);
    if (!existing) return true;
    // 元数据占位行(row_count > 0 但 data 为空)需要补拉完整表体
    return existing.row_count > 0 && (!Array.isArray(existing.data) || existing.data.length === 0);
  });
  const tableDetailsPromise: Promise<TableRow[]> =
    tableIdsToFetch.length > 0
      ? Promise.all(
          tableIdsToFetch.map((id) =>
            safe<TableRow | null>(getJson<TableRow>(`/api/v1/runs/${enc}/tables/${id}`, fx), null),
          ),
        ).then((rows) => rows.filter((r): r is TableRow => r !== null))
      : Promise.resolve([]);

  // 5) Media
  const mediaPromise: Promise<MediaRow[] | null> = effNeed.media
    ? (() => {
        const after = inc ? maxStepOf(base.media) : undefined;
        const qs = after !== undefined ? `?after_step=${after}` : '';
        return safe<MediaRow[] | null>(
          getJson<MediaRow[]>(`/api/v1/runs/${enc}/media${qs}`, fx),
          null,
        );
      })()
    : Promise.resolve(null);

  const [histInc, figInc, textInc, tableMetaInc, tableDetails, mediaInc] = await Promise.all([
    histPromise,
    figPromise,
    textPromise,
    tableListPromise,
    tableDetailsPromise,
    mediaPromise,
  ]);

  // 合并 Histograms(按 key|context|step 去重)
  let histograms = base.histograms;
  if (histInc && histInc.length > 0) {
    const seen = new Set(base.histograms.map((h) => `${h.key}|${h.context}|${h.step}`));
    const merged = [...base.histograms];
    for (const h of histInc) {
      const k = `${h.key}|${h.context}|${h.step}`;
      if (!seen.has(k)) {
        merged.push(h);
        seen.add(k);
      }
    }
    histograms = merged;
  }

  // 合并 Figures(按 kind|name|step 去重,覆盖更新)
  let figures = base.figures;
  if (figInc && figInc.length > 0) {
    const map = new Map(base.figures.map((f) => [`${f.kind}|${f.name}|${f.step}`, f]));
    for (const f of figInc) {
      map.set(`${f.kind}|${f.name}|${f.step}`, f);
    }
    figures = [...map.values()].sort((a, b) => a.step - b.step);
  }

  // 合并 Texts(按 name|step 去重)
  let texts = base.texts;
  if (textInc && textInc.length > 0) {
    const map = new Map(base.texts.map((t) => [`${t.name}|${t.step}`, t]));
    for (const t of textInc) {
      map.set(`${t.name}|${t.step}`, t);
    }
    texts = [...map.values()].sort((a, b) => a.step - b.step);
  }

  // 合并 Tables(按 id 合并:元数据不覆盖已加载的完整 data,单表详情覆盖占位元数据)
  let tables = base.tables;
  if ((tableMetaInc && tableMetaInc.length > 0) || tableDetails.length > 0) {
    const map = new Map(base.tables.map((t) => [t.id, t]));
    if (tableMetaInc) {
      for (const meta of tableMetaInc) {
        const existing = map.get(meta.id);
        if (existing && Array.isArray(existing.data) && existing.data.length > 0) {
          continue;
        }
        map.set(meta.id, meta);
      }
    }
    for (const full of tableDetails) {
      map.set(full.id, full);
    }
    tables = [...map.values()].sort((a, b) => a.step - b.step);
  }

  // 合并 Media(按 id 去重)
  let media = base.media;
  if (mediaInc && mediaInc.length > 0) {
    const map = new Map(base.media.map((m) => [m.id, m]));
    for (const m of mediaInc) {
      map.set(m.id, m);
    }
    media = [...map.values()].sort((a, b) => a.step - b.step);
  }

  return { histograms, figures, texts, tables, media };
}
