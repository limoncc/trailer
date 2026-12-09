/**
 * LineChart 自定义标注(mark)的纯函数(与 G2 解耦,便于单测)。
 *
 * 核心交互 = 选点打标签:Tag 模式点击图内数据点(吸附最近点)→ 输入文字 →
 * point 标注 + 文字标签渲染在点上,经 widget.annotations 随 layout 入库
 * (无后端改动——run_dashboards.layout 本就是不透明 JSON)。
 * lineX/lineY 竖/横参考线是首版遗留类型,仅保留解析与渲染兼容,UI 不再提供。
 *
 * 坐标一律存数据域值(非像素):resize/log 切换/窗口缩放后经 G2 scale 体系
 * 自动重投影;像素坐标会漂移,不可持久化。与 filter.xWindow 同语义:标注
 * 跟随 widget 的 xKind(step/wall_time),切轴后不换算(xWindow 现状如此)。
 */

/// 标注类型白名单
export type AnnotationKind = 'lineX' | 'lineY' | 'point';

const ANNOTATION_KINDS: readonly string[] = ['lineX', 'lineY', 'point'];

export interface ChartAnnotation {
  id: string;
  kind: AnnotationKind;
  /** lineX/point: x 数据域值(time 轴为 ms) */
  x?: number;
  /** lineY/point: y 数据域值 */
  y?: number;
  /** 点标签文字(point 类型;trim 后非空才保留) */
  label?: string;
}

/// 新标注 id(同 newWidgetId 惯例的独立前缀)
export function newAnnotationId(): string {
  return `an_${Math.random().toString(16).slice(2, 10)}`;
}

/**
 * 容错解析标注列表(layout 入库与恢复共用):
 * 逐项校验——kind 白名单、id 非空字符串、按 kind 校验坐标字段齐备且有限;
 * 非法项丢弃(与 parseFilterState 同规则),整体非数组返回 []。
 */
export function parseAnnotations(raw: unknown): ChartAnnotation[] {
  if (!Array.isArray(raw)) return [];
  const out: ChartAnnotation[] = [];
  for (const item of raw) {
    if (typeof item !== 'object' || item === null) continue;
    const r = item as Record<string, unknown>;
    if (typeof r.id !== 'string' || !r.id) continue;
    if (typeof r.kind !== 'string' || !ANNOTATION_KINDS.includes(r.kind)) continue;
    const kind = r.kind as AnnotationKind;
    const x = Number(r.x);
    const y = Number(r.y);
    const label = typeof r.label === 'string' && r.label.trim() ? r.label.trim() : undefined;
    if (kind === 'lineX' && Number.isFinite(x)) out.push({ id: r.id, kind, x, label });
    else if (kind === 'lineY' && Number.isFinite(y)) out.push({ id: r.id, kind, y, label });
    else if (kind === 'point' && Number.isFinite(x) && Number.isFinite(y)) {
      out.push({ id: r.id, kind, x, y, label });
    }
  }
  return out;
}

// ─── 渲染编译:标注 → G2 view.children 的 mark spec ───

/** 标注统一用紫色系,与主线色板(蓝/红/绿…)、重启灰线、排除粉点错开 */
export const ANNOTATION_COLOR = '#8b5cf6';

/** time 轴 ms 归一:秒级时间戳(>0 且 <1e11)×1000,同 LineChart 数据侧启发式 */
function toMs(v: number): number {
  return v > 0 && v < 1e11 ? v * 1000 : v;
}

export interface AnnotationMarkOptions {
  xField: string;
  yField: string;
  /** time 轴:x 数据转 Date(G2 time scale 只认 Date) */
  xIsTime?: boolean;
}

/**
 * 单条标注编译为 G2 mark spec;非法(缺坐标)返回 null。
 * - lineX/lineY:MaybeTupleX/Y(data 直接给值数组),虚线细线
 * - point:data 一行 + encode.size 函数式常量——⚠️ 半径必须走 size 通道
 *   (style.r 不参与几何计算,G2 用主题默认建路径,实证教训见 LineChart 重启点注释);
 *   size 数值需 identity scale,否则被比例尺映射吞掉
 */
export function annotationToMark(
  a: ChartAnnotation,
  opts: AnnotationMarkOptions,
): Record<string, unknown> | null {
  const { xField, yField, xIsTime } = opts;
  if (a.kind === 'lineX') {
    if (!Number.isFinite(a.x)) return null;
    return {
      type: 'lineX',
      data: [xIsTime ? new Date(toMs(a.x!)) : a.x],
      style: {
        stroke: ANNOTATION_COLOR,
        lineDash: [4, 3],
        lineWidth: 1.2,
        strokeOpacity: 0.85,
      },
      animate: false,
    };
  }
  if (a.kind === 'lineY') {
    if (!Number.isFinite(a.y)) return null;
    return {
      type: 'lineY',
      data: [a.y],
      style: {
        stroke: ANNOTATION_COLOR,
        lineDash: [4, 3],
        lineWidth: 1.2,
        strokeOpacity: 0.85,
      },
      animate: false,
    };
  }
  // point:选点打标签——data 一行 + encode.size 函数式常量——⚠️ 半径必须走 size 通道
  // (style.r 不参与几何计算,G2 用主题默认建路径,实证教训见 LineChart 重启点注释);
  // size 数值需 identity scale,否则被比例尺映射吞掉。
  // label 经 labels.text 函数从 datum.tagText 取(position top + dy 上移)。
  if (!Number.isFinite(a.x) || !Number.isFinite(a.y)) return null;
  const tagText = (a.label ?? '').trim();
  return {
    type: 'point',
    data: [{ [xField]: xIsTime ? new Date(toMs(a.x!)) : a.x, [yField]: a.y, tagText }],
    encode: { x: xField, y: yField, size: () => 3 },
    scale: { size: { type: 'identity' } },
    style: {
      fill: ANNOTATION_COLOR,
      stroke: ANNOTATION_COLOR,
      lineWidth: 1,
      fillOpacity: 0.75,
    },
    ...(tagText
      ? {
          labels: [
            {
              text: (d: { tagText?: string }) => d.tagText ?? '',
              position: 'top',
              // 居中于点正上方并上移,避开曲线;白色描边 halo 保证压线时可读
              textAlign: 'center',
              dy: -10,
              fontSize: 11,
              fontWeight: 600,
              fill: ANNOTATION_COLOR,
              stroke: '#ffffff',
              lineWidth: 3,
              strokeLineJoin: 'round',
            },
          ],
        }
      : {}),
    tooltip: false,
    animate: false,
  };
}

/** 批量编译(过滤非法项) */
export function annotationsToChildren(
  annotations: ChartAnnotation[],
  opts: AnnotationMarkOptions,
): Array<Record<string, unknown>> {
  const out: Array<Record<string, unknown>> = [];
  for (const a of annotations) {
    const mark = annotationToMark(a, opts);
    if (mark) out.push(mark);
  }
  return out;
}
