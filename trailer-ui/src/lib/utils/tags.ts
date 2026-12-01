/** Run 标签纯函数(客户端归一化/增删;约束与服务端 normalize_tags 同规则,
 *  客户端宽松静默降级、服务端 400 强制,SDK Python 侧抛 ValueError)。 */

export const TAGS_MAX_PER_RUN = 20;
export const TAGS_MAX_LEN = 64;

/** 归一化:trim、去空串、去重保序、区分大小写;静默丢弃超长项、超量截断。 */
export function normalizeTags(
  raw: Array<string | null | undefined> | null | undefined,
): string[] {
  const out: string[] = [];
  for (const t of raw ?? []) {
    const s = (t ?? '').trim();
    if (!s || s.length > TAGS_MAX_LEN) continue;
    if (!out.includes(s)) out.push(s);
  }
  return out.slice(0, TAGS_MAX_PER_RUN);
}

/** 添加一个标签(去重、忽略空串、满 20 个后 no-op 返回原引用)。 */
export function addTag(tags: string[], tag: string): string[] {
  const s = tag.trim();
  if (!s || tags.includes(s) || tags.length >= TAGS_MAX_PER_RUN) return tags;
  return [...tags, s];
}

/** 移除一个标签(不存在时返回等值新数组)。 */
export function removeTag(tags: string[], tag: string): string[] {
  return tags.filter((t) => t !== tag);
}
