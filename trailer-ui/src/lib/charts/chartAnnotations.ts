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
  /** 所选点所属系列(seriesField 值)——标注取该曲线同色(加深);缺省用兜底色 */
  series?: string;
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
    const series = typeof r.series === 'string' && r.series ? r.series : undefined;
    if (kind === 'lineX' && Number.isFinite(x)) out.push({ id: r.id, kind, x, label, series });
    else if (kind === 'lineY' && Number.isFinite(y)) out.push({ id: r.id, kind, y, label, series });
    else if (kind === 'point' && Number.isFinite(x) && Number.isFinite(y)) {
      out.push({ id: r.id, kind, x, y, label, series });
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
  /** 活跃 y scale(带标签的点:引线端点经 range 空间换算,恒定占绘图区高度);
   *  缺省/不可用 = 降级为 point labels 贴点文字(首渲染 scale 未就绪时) */
  scale?: { y: { map(v: number): number; invert(v: number): number } };
  /** 标注基础色(一般取所选点所属曲线的系列色);缺省用 ANNOTATION_COLOR。
   *  渲染时统一 darkenHex 加深,与曲线本体区分 */
  colorOf?: (a: ChartAnnotation) => string;
}

/// 引线长度:绘图区(range 空间 0..1)高度的 7%;端点夹在 ≥0.03 内——
/// 视觉长度恒定且不越出数据域(不撑大 y 坐标域)
const LEADER_RANGE_DY = 0.07;
const LEADER_RANGE_MIN = 0.03;

/**
 * hex 色加深:RGB 各通道 × factor(缺省 0.72,"加深些"但色相可辨)。
 * 支持 #rgb/#rrggbb;非 hex 原样返回(主题变量等无法算术,交由调用方兜底)。
 */
export function darkenHex(hex: string, factor = 0.72): string {
  const m = /^#([0-9a-f]{6}|[0-9a-f]{3})$/i.exec(hex.trim());
  if (!m) return hex;
  const full = m[1].length === 3 ? [...m[1]].map((c) => c + c).join('') : m[1];
  const n = parseInt(full, 16);
  const ch = (v: number) => Math.max(0, Math.min(255, Math.round(v)));
  const r = ch(((n >> 16) & 255) * factor);
  const g = ch(((n >> 8) & 255) * factor);
  const b = ch((n & 255) * factor);
  return `#${((r << 16) | (g << 8) | b).toString(16).padStart(6, '0')}`;
}

/**
 * 单条标注编译为 G2 marks(children 数组元素);非法(缺坐标)返回 []。
 * - lineX/lineY:MaybeTupleX/Y(data 直接给值数组),虚线细线
 * - point 无标签:单点
 * - point 带标签:点 + 引线(line) + 远端文字(text)三件套——文字不压曲线;
 *   引线端点经 y scale range 空间换算(恒定占绘图区高度 7%,且夹在域内不撑大
 *   坐标域);scale 不可用(首渲染未就绪)时降级为 labels 贴点文字
 * ⚠️ point 半径必须走 encode.size 函数式常量(style.r 不参与几何计算,
 * 实证教训见 LineChart 重启点注释);size 数值需 identity scale
 */
export function annotationToMark(
  a: ChartAnnotation,
  opts: AnnotationMarkOptions,
): Array<Record<string, unknown>> {
  const { xField, yField, xIsTime, scale } = opts;
  // 标注色 = 所选点所在曲线的系列色加深(与曲线同色系但更醒目);无 colorOf 兜底紫
  const color = darkenHex(opts.colorOf ? opts.colorOf(a) : ANNOTATION_COLOR);
  const xv = xIsTime ? new Date(toMs(a.x ?? 0)) : a.x;
  if (a.kind === 'lineX') {
    if (!Number.isFinite(a.x)) return [];
    return [
      {
        type: 'lineX',
        data: [xv],
        style: {
          stroke: ANNOTATION_COLOR,
          lineDash: [4, 3],
          lineWidth: 1.2,
          strokeOpacity: 0.85,
        },
        animate: false,
      },
    ];
  }
  if (a.kind === 'lineY') {
    if (!Number.isFinite(a.y)) return [];
    return [
      {
        type: 'lineY',
        data: [a.y],
        style: {
          stroke: ANNOTATION_COLOR,
          lineDash: [4, 3],
          lineWidth: 1.2,
          strokeOpacity: 0.85,
        },
        animate: false,
      },
    ];
  }
  // point:选点打标签——data 一行 + encode.size 函数式常量——⚠️ 半径必须走 size 通道
  // (style.r 不参与几何计算,G2 用主题默认建路径,实证教训见 LineChart 重启点注释);
  // size 数值需 identity scale,否则被比例尺映射吞掉。
  if (!Number.isFinite(a.x) || !Number.isFinite(a.y)) return [];
  const yv = a.y as number; // Number.isFinite 非类型守卫,显式收窄
  const tagText = (a.label ?? '').trim();
  const dot = (withLabels: boolean): Record<string, unknown> => ({
    type: 'point',
    data: [{ [xField]: xv, [yField]: a.y, tagText }],
    encode: { x: xField, y: yField, size: () => 3 },
    scale: { size: { type: 'identity' } },
    style: {
      fill: color,
      stroke: color,
      lineWidth: 1,
      fillOpacity: 0.75,
    },
    ...(withLabels
      ? {
          labels: [
            {
              text: (d: { tagText?: string }) => d.tagText ?? '',
              position: 'top',
              textAlign: 'center',
              dy: -10,
              fontSize: 11,
              fontWeight: 600,
              fill: color,
              stroke: '#ffffff',
              lineWidth: 3,
              strokeLineJoin: 'round',
            },
          ],
        }
      : {}),
    tooltip: false,
    animate: false,
  });
  // 无标签:单点;有标签但 scale 不可用:降级 labels 贴点(白 halo 压线可读)
  if (!tagText || !scale?.y?.map || !scale?.y?.invert) {
    return [dot(!!tagText)];
  }
  // 有标签 + scale 可用:点 + 引线 + 远端文字三件套(文字远离曲线)
  try {
    const ry = Number(scale.y.map(yv));
    if (!Number.isFinite(ry)) return [dot(true)];
    const ryLeader = Math.max(ry - LEADER_RANGE_DY, LEADER_RANGE_MIN);
    const yLeader = Number(scale.y.invert(ryLeader));
    if (!Number.isFinite(yLeader)) return [dot(true)];
    return [
      dot(false),
      {
        // 引线:点 → 正上方远端(端点在数据域内,不撑大坐标域)
        type: 'line',
        data: [
          { [xField]: xv, [yField]: a.y },
          { [xField]: xv, [yField]: yLeader },
        ],
        encode: { x: xField, y: yField },
        style: { stroke: color, lineWidth: 1, strokeOpacity: 0.85 },
        tooltip: false,
        animate: false,
      },
      {
        // 远端文字:引线端点上方(textBaseline bottom + dy 留缝),白 halo
        type: 'text',
        data: [{ [xField]: xv, [yField]: yLeader, tagText }],
        encode: { x: xField, y: yField, text: 'tagText' },
        style: {
          textAlign: 'center',
          textBaseline: 'bottom',
          dy: -6,
          fontSize: 11,
          fontWeight: 600,
          fill: color,
          stroke: '#ffffff',
          lineWidth: 3,
          strokeLineJoin: 'round',
        },
        tooltip: false,
        animate: false,
      },
    ];
  } catch {
    return [dot(true)];
  }
}

/** 批量编译(过滤非法项,展平每条标注的多个 mark) */
export function annotationsToChildren(
  annotations: ChartAnnotation[],
  opts: AnnotationMarkOptions,
): Array<Record<string, unknown>> {
  const out: Array<Record<string, unknown>> = [];
  for (const a of annotations) {
    out.push(...annotationToMark(a, opts));
  }
  return out;
}
