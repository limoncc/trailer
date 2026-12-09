import { describe, it, expect } from 'vitest';
import {
  parseAnnotations,
  annotationsToChildren,
  newAnnotationId,
  darkenHex,
  ANNOTATION_COLOR,
  type ChartAnnotation,
} from './chartAnnotations';

describe('parseAnnotations 容错解析', () => {
  it('非数组返回空数组(null/对象/字符串)', () => {
    expect(parseAnnotations(null)).toEqual([]);
    expect(parseAnnotations(undefined)).toEqual([]);
    expect(parseAnnotations({})).toEqual([]);
    expect(parseAnnotations('lineX')).toEqual([]);
  });

  it('合法三条标注全量解析', () => {
    const raw = [
      { id: 'an_a', kind: 'lineX', x: 100 },
      { id: 'an_b', kind: 'lineY', y: 0.5 },
      { id: 'an_c', kind: 'point', x: 10, y: 0.8 },
    ];
    expect(parseAnnotations(raw)).toEqual([
      { id: 'an_a', kind: 'lineX', x: 100, label: undefined },
      { id: 'an_b', kind: 'lineY', y: 0.5, label: undefined },
      { id: 'an_c', kind: 'point', x: 10, y: 0.8, label: undefined },
    ]);
  });

  it('point 的 label 保留:trim 非空才存,空/纯空白/非字符串丢弃', () => {
    const raw = [
      { id: 'a', kind: 'point', x: 1, y: 2, label: '  spike  ' },
      { id: 'b', kind: 'point', x: 3, y: 4, label: '   ' },
      { id: 'c', kind: 'point', x: 5, y: 6, label: 42 },
    ];
    expect(parseAnnotations(raw)).toEqual([
      { id: 'a', kind: 'point', x: 1, y: 2, label: 'spike' },
      { id: 'b', kind: 'point', x: 3, y: 4, label: undefined },
      { id: 'c', kind: 'point', x: 5, y: 6, label: undefined },
    ]);
  });

  it('parse 保留 series 字段(非空字符串,其余丢弃)', () => {
    const raw = [
      { id: 'a', kind: 'point', x: 1, y: 2, series: 'alpha' },
      { id: 'b', kind: 'point', x: 3, y: 4, series: '' },
      { id: 'c', kind: 'point', x: 5, y: 6, series: 42 },
    ];
    expect(parseAnnotations(raw)).toEqual([
      { id: 'a', kind: 'point', x: 1, y: 2, label: undefined, series: 'alpha' },
      { id: 'b', kind: 'point', x: 3, y: 4, label: undefined, series: undefined },
      { id: 'c', kind: 'point', x: 5, y: 6, label: undefined, series: undefined },
    ]);
  });

  it('kind 白名单外的类型丢弃', () => {
    expect(parseAnnotations([{ id: 'x', kind: 'rangeX', x: 1, x1: 2 }])).toEqual([]);
    expect(parseAnnotations([{ id: 'x', kind: 'text', x: 1 }])).toEqual([]);
  });

  it('按 kind 校验坐标齐备且有限:lineX 缺 x / lineY 缺 y / point 缺任一 / NaN 坐标丢弃', () => {
    expect(parseAnnotations([{ id: 'a', kind: 'lineX' }])).toEqual([]);
    expect(parseAnnotations([{ id: 'b', kind: 'lineY' }])).toEqual([]);
    expect(parseAnnotations([{ id: 'c', kind: 'point', x: 1 }])).toEqual([]);
    expect(parseAnnotations([{ id: 'd', kind: 'point', y: 1 }])).toEqual([]);
    expect(parseAnnotations([{ id: 'e', kind: 'lineX', x: 'NaN?' }])).toEqual([]);
    expect(parseAnnotations([{ id: 'f', kind: 'lineY', y: Infinity }])).toEqual([]);
  });

  it('id 缺失/空串/非字符串丢弃;多余字段剥离', () => {
    expect(parseAnnotations([{ kind: 'lineX', x: 1 }])).toEqual([]);
    expect(parseAnnotations([{ id: '', kind: 'lineX', x: 1 }])).toEqual([]);
    expect(parseAnnotations([{ id: 7, kind: 'lineX', x: 1 }])).toEqual([]);
    const parsed = parseAnnotations([{ id: 'ok', kind: 'lineX', x: 5, color: '#fff', junk: 1 }]);
    expect(parsed).toEqual([{ id: 'ok', kind: 'lineX', x: 5 }]);
  });

  it('混合合法与非法项:只保留合法项(顺序不变)', () => {
    const raw = [
      { id: 'good', kind: 'lineX', x: 3 },
      'junk',
      null,
      { id: 'bad' },
      { id: 'good2', kind: 'point', x: 1, y: 2 },
    ];
    expect(parseAnnotations(raw)).toEqual([
      { id: 'good', kind: 'lineX', x: 3 },
      { id: 'good2', kind: 'point', x: 1, y: 2 },
    ]);
  });
});

describe('annotationsToChildren 编译 G2 mark spec', () => {
  const opts = { xField: 'step', yField: 'value' };

  it('lineX:MaybeTupleX 值数组 + 紫色虚线 + 不动画', () => {
    const [mark] = annotationsToChildren([{ id: 'a', kind: 'lineX', x: 42 }], opts);
    expect(mark).toMatchObject({
      type: 'lineX',
      data: [42],
      animate: false,
    });
    const style = (mark as Record<string, unknown>).style as Record<string, unknown>;
    expect(style.stroke).toBe(ANNOTATION_COLOR);
    expect(style.lineDash).toEqual([4, 3]);
  });

  it('lineY:值数组编译,坐标取 y', () => {
    const [mark] = annotationsToChildren([{ id: 'b', kind: 'lineY', y: 0.25 }], opts);
    expect(mark).toMatchObject({ type: 'lineY', data: [0.25], animate: false });
  });

  it('point:数据行(含 tagText) + encode.size 函数常量 + identity size scale(半径不走 style.r)', () => {
    const [mark] = annotationsToChildren([{ id: 'c', kind: 'point', x: 10, y: 0.5 }], opts);
    expect(mark).toMatchObject({
      type: 'point',
      animate: false,
      tooltip: false,
    });
    const data = (mark as Record<string, unknown>).data as Array<Record<string, unknown>>;
    expect(data).toEqual([{ step: 10, value: 0.5, tagText: '' }]);
    // 无 label:不渲染 labels
    expect((mark as Record<string, unknown>).labels).toBeUndefined();
    const encode = (mark as Record<string, unknown>).encode as Record<string, unknown>;
    expect(encode.size).toBeTypeOf('function');
    expect((encode.size as () => number)()).toBe(3);
    const scale = (mark as Record<string, unknown>).scale as Record<string, unknown>;
    expect(scale).toEqual({ size: { type: 'identity' } });
  });

  it('point 带 label:labels text 从 datum.tagText 取(position top)', () => {
    const [mark] = annotationsToChildren(
      [{ id: 'c', kind: 'point', x: 10, y: 0.5, label: ' spike ' }],
      opts,
    );
    const data = (mark as Record<string, unknown>).data as Array<Record<string, unknown>>;
    expect(data).toEqual([{ step: 10, value: 0.5, tagText: 'spike' }]);
    const labels = (mark as Record<string, unknown>).labels as Array<Record<string, unknown>>;
    expect(labels).toHaveLength(1);
    expect(labels[0].position).toBe('top');
    // 居中于点 + 白色 halo(压线可读)
    expect(labels[0].textAlign).toBe('center');
    expect(labels[0].stroke).toBe('#ffffff');
    expect((labels[0].text as (d: { tagText?: string }) => string)({ tagText: 'spike' })).toBe('spike');
  });

  it('point 带标签 + scale:点/引线/远端文字三件套,文字不压线', () => {
    const scale = { y: { map: (v: number) => v, invert: (v: number) => v } };
    const marks = annotationsToChildren([{ id: 'c', kind: 'point', x: 10, y: 0.5, label: 'best' }], { ...opts, scale });
    expect(marks).toHaveLength(3);
    const [dot, leader, text] = marks as Array<Record<string, any>>;
    // 点不再带 labels(文字已外置)
    expect(dot.labels).toBeUndefined();
    // 引线:同 x 两行,y0=点值,y1=0.43(0.5-0.07 引线长度)
    expect(leader.type).toBe('line');
    expect(leader.data).toEqual([
      { step: 10, value: 0.5 },
      { step: 10, value: 0.43 },
    ]);
    // 远端文字:textBaseline bottom + 白 halo
    expect(text.type).toBe('text');
    expect(text.encode).toMatchObject({ text: 'tagText' });
    expect(text.style.textBaseline).toBe('bottom');
    expect(text.style.stroke).toBe('#ffffff');
    expect(text.data).toEqual([{ step: 10, value: 0.43, tagText: 'best' }]);
  });

  it('point 靠近域顶:引线端点夹在最小 range 之上(不越数据域)', () => {
    const scale = { y: { map: (v: number) => v, invert: (v: number) => v } };
    const marks = annotationsToChildren([{ id: 'c', kind: 'point', x: 10, y: 0.05, label: 'top' }], { ...opts, scale });
    const [, leader] = marks as Array<Record<string, any>>;
    expect(leader.data[1].value).toBe(0.03);
  });

  it('point 带标签但 scale 缺 map:降级 labels 贴点(单 mark)', () => {
    const scale = { y: { invert: (v: number) => v } };
    const marks = annotationsToChildren([{ id: 'c', kind: 'point', x: 10, y: 0.5, label: 'x' }], { ...opts, scale: scale as any });
    expect(marks).toHaveLength(1);
    expect(marks[0].labels).toHaveLength(1);
  });

  it('xIsTime:lineX 与 point 的 x 转 Date(ms 启发式 ×1000)', () => {
    const marks = annotationsToChildren(
      [
        { id: 'a', kind: 'lineX', x: 1700000000 }, // 秒级 → ×1000
        { id: 'b', kind: 'point', x: 1700000000000, y: 1 }, // 已是 ms
      ],
      { ...opts, xIsTime: true },
    );
    expect((marks[0].data as unknown[])[0]).toEqual(new Date(1700000000000));
    expect((marks[1].data as Array<Record<string, unknown>>)[0].step).toEqual(
      new Date(1700000000000),
    );
  });

  it('非法标注跳过不进 children(编译层二次防御)', () => {
    const children = annotationsToChildren(
      [
        { id: 'ok', kind: 'lineY', y: 1 },
        { id: 'bad', kind: 'lineX' }, // 缺 x
        { id: 'bad2', kind: 'point', x: 1 }, // 缺 y
      ] as unknown as ChartAnnotation[],
      opts,
    );
    expect(children).toHaveLength(1);
  });

  it('空列表编译为空 children', () => {
    expect(annotationsToChildren([], opts)).toEqual([]);
  });
});

describe('newAnnotationId', () => {
  it('an_ 前缀且不重复', () => {
    const a = newAnnotationId();
    const b = newAnnotationId();
    expect(a).toMatch(/^an_[0-9a-f]{4,}$/);
    expect(a).not.toBe(b);
  });
});

describe('darkenHex', () => {
  it('#rrggbb 每通道 ×0.72 并 clamp', () => {
    expect(darkenHex('#ffffff')).toBe('#b8b8b8'); // 255*0.72=183.6→184
    expect(darkenHex('#123456')).toBe('#0d253e');
    expect(darkenHex('#3b82f6')).toBe('#2a5eb1'); // 59*0.72=42.48→42=0x2a;130*0.72=93.6→94=0x5e
  });

  it('#rgb 展开后加深', () => {
    expect(darkenHex('#f00')).toBe('#b80000');
  });

  it('非 hex 原样返回(主题变量/命名色)', () => {
    expect(darkenHex('red')).toBe('red');
    expect(darkenHex('var(--x)')).toBe('var(--x)');
  });
});

describe('标注系列色(colorOf + darkenHex)', () => {
  const opts = { xField: 'step', yField: 'value' };

  it('colorOf 提供系列色:点/引线/文字统一加深,白 halo 不变', () => {
    const scale = { y: { map: (v: number) => v, invert: (v: number) => v } };
    const marks = annotationsToChildren(
      [{ id: 'c', kind: 'point', x: 10, y: 0.5, label: 'best', series: 'alpha' }],
      { ...opts, scale, colorOf: () => '#3b82f6' },
    );
    const [dot, leader, text] = marks as Array<Record<string, any>>;
    expect(dot.style.fill).toBe(darkenHex('#3b82f6'));
    expect(dot.style.stroke).toBe(darkenHex('#3b82f6'));
    expect(leader.style.stroke).toBe(darkenHex('#3b82f6'));
    expect(text.style.fill).toBe(darkenHex('#3b82f6'));
    expect(text.style.stroke).toBe('#ffffff');
  });

  it('无 colorOf:兜底 ANNOTATION_COLOR 加深', () => {
    const [dot] = annotationsToChildren([{ id: 'c', kind: 'point', x: 10, y: 0.5 }], opts) as Array<Record<string, any>>;
    expect(dot.style.fill).toBe(darkenHex(ANNOTATION_COLOR));
  });
});
