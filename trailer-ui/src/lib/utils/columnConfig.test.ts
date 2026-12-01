import { describe, it, expect, vi, beforeEach } from 'vitest';

describe('columnConfig', () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
  });

  it('loads defaults when no saved config', async () => {
    const { loadColumnConfig } = await import('./columnConfig');
    const cfg = loadColumnConfig('test-project');
    expect(cfg.visible).toContain('name');
    expect(cfg.visible).toContain('state');
    expect(cfg.visible).toContain('tags');
    expect(cfg.order.length).toBe(4);
  });

  it('saves and reloads config', async () => {
    const { loadColumnConfig, saveColumnConfig } = await import('./columnConfig');
    const custom = {
      visible: ['name', 'state'],
      order: ['state', 'name'],
      widths: { name: 300, state: 150 },
    };
    saveColumnConfig('test-project', custom);
    const loaded = loadColumnConfig('test-project');
    // 用户自定义列保持原样
    expect(loaded.order.slice(0, 2)).toEqual(['state', 'name']);
    expect(loaded.visible.slice(0, 2)).toEqual(['name', 'state']);
    expect(loaded.widths.name).toBe(300);
  });

  it('merges missing default columns into legacy saved config (migration)', async () => {
    // 老版本用户:localStorage 里没有 tags 列 → 自动迁出且可见
    localStorage.setItem(
      'trailer-columns-legacy',
      JSON.stringify({
        visible: ['name', 'state', 'created_at'],
        order: ['name', 'state', 'created_at'],
        widths: { name: 200, state: 100, created_at: 180 },
      }),
    );
    const { loadColumnConfig } = await import('./columnConfig');
    const cfg = loadColumnConfig('legacy');
    expect(cfg.order).toContain('tags');
    expect(cfg.visible).toContain('tags');
    // 新列插在 name 之后
    expect(cfg.order[1]).toBe('tags');
    // 既有列顺序不被打乱
    expect(cfg.order.slice(2)).toEqual(['state', 'created_at']);
    expect(cfg.widths.tags).toBeDefined();
  });

  it('respects user hiding a default column (not re-shown)', async () => {
    // 用户显式隐藏过 tags(visible 里没有)→ 合并只补 order,不强制显示
    localStorage.setItem(
      'trailer-columns-hidden',
      JSON.stringify({
        visible: ['name', 'state', 'created_at'],
        order: ['name', 'tags', 'state', 'created_at'],
        widths: {},
      }),
    );
    const { loadColumnConfig } = await import('./columnConfig');
    const cfg = loadColumnConfig('hidden');
    // tags 已在 order → 不属于"缺失列",visible 保持用户选择
    expect(cfg.visible).not.toContain('tags');
  });

  it('returns defaults on corrupted data', async () => {
    localStorage.setItem('trailer-columns-test-project', 'invalid json{{{');
    const { loadColumnConfig } = await import('./columnConfig');
    const cfg = loadColumnConfig('test-project');
    expect(cfg.visible).toContain('name');
  });

  it('reset clears saved config', async () => {
    const { loadColumnConfig, saveColumnConfig, resetColumnConfig } = await import(
      './columnConfig'
    );
    saveColumnConfig('test-project', { visible: ['name'], order: ['name'], widths: {} });
    resetColumnConfig('test-project');
    const cfg = loadColumnConfig('test-project');
    expect(cfg.visible).toContain('state');
  });
});
