/** Column configuration — visibility, order, and widths persisted in localStorage. */

const STORAGE_PREFIX = 'trailer-columns';

export interface ColumnConfig {
  visible: string[];
  order: string[];
  widths: Record<string, number>;
}

const DEFAULTS: ColumnConfig = {
  visible: ['name', 'tags', 'state', 'created_at'],
  order: ['name', 'tags', 'state', 'created_at'],
  widths: { name: 200, tags: 160, state: 100, created_at: 180 },
};

/** 旧配置缺新默认列时合并进 DEFAULTS(新列插在 name 之后,否则老 localStorage
 *  配置原样返回、新列永远不可见)。已有配置不重排、不改宽。 */
export function mergeWithDefaults(parsed: Partial<ColumnConfig>): ColumnConfig {
  let order = [...(parsed.order ?? [])];
  let visible = [...(parsed.visible ?? [])];
  for (const col of DEFAULTS.order) {
    if (order.includes(col)) continue;
    const nameIdx = order.indexOf('name');
    if (nameIdx === -1) {
      order.push(col);
    } else {
      order.splice(nameIdx + 1, 0, col);
    }
    visible.push(col);
  }
  if (order.length === 0) order = [...DEFAULTS.order];
  if (visible.length === 0) visible = [...DEFAULTS.visible];
  const widths = { ...DEFAULTS.widths, ...parsed.widths };
  return { visible, order, widths };
}

export function loadColumnConfig(key: string): ColumnConfig {
  try {
    const raw = localStorage.getItem(`${STORAGE_PREFIX}-${key}`);
    if (!raw) return { ...DEFAULTS, widths: { ...DEFAULTS.widths } };
    return mergeWithDefaults(JSON.parse(raw) as Partial<ColumnConfig>);
  } catch {
    return { ...DEFAULTS, widths: { ...DEFAULTS.widths } };
  }
}

export function saveColumnConfig(key: string, config: ColumnConfig): void {
  try {
    localStorage.setItem(`${STORAGE_PREFIX}-${key}`, JSON.stringify(config));
  } catch {
    // localStorage full or unavailable — silently fail
  }
}

export function resetColumnConfig(key: string): void {
  try {
    localStorage.removeItem(`${STORAGE_PREFIX}-${key}`);
  } catch {
    // ignore
  }
}
