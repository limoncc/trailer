/** Tag chip 颜色:tag 名 FNV-1a hash → hue(0-359)。
 *  底色/文字色由 app.css 的 `.tag-chip` 按 `--tag-h` 与 `.dark` 派生,
 *  16 主题 × 明暗自适应,无需逐主题配色(inline style 只传 hue,
 *  避开 Tailwind 动态类名不生效的陷阱)。 */

/** FNV-1a 32 位 hash(无依赖、跨会话稳定)。 */
export function tagHue(tag: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < tag.length; i++) {
    h ^= tag.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0) % 360;
}

/** tag → inline style 字符串(Svelte `style={...}` 直接绑定)。 */
export function tagChipStyle(tag: string): string {
  return `--tag-h: ${tagHue(tag)};`;
}
