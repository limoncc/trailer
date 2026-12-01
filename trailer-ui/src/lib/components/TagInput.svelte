<script lang="ts">
  /** 标签编辑器(chips 输入 + 建议行 + 保存回调)。
   *  overlay/弹窗由宿主负责(仓库惯例手写 overlay);纯组件可单测。 */
  import { X } from 'lucide-svelte';
  import { normalizeTags, addTag, removeTag, TAGS_MAX_PER_RUN } from '$lib/utils/tags';
  import { tagChipStyle } from '$lib/utils/tagColor';

  interface Props {
    /** 初始标签(编辑已有 run 时传入)。 */
    value?: string[];
    /** 建议标签(来自 GET /api/v1/tags,宿主负责过滤现有项;此处再兜底过滤)。 */
    suggestions?: string[];
    /** 保存回调(参数为归一化后的数组,空数组 = 清除)。 */
    onSave?: (tags: string[]) => void;
    onCancel?: () => void;
    disabled?: boolean;
  }
  let { value = [], suggestions = [], onSave, onCancel, disabled = false }: Props = $props();

  // 弹窗每次打开都重新挂载,只取挂载时刻的快照(有意不随宿主 prop 变化)
  // svelte-ignore state_referenced_locally
  let tags = $state<string[]>($state.snapshot(value));
  let input = $state('');

  const available = $derived(suggestions.filter((s) => !tags.includes(s)).slice(0, 8));
  const atCap = $derived(tags.length >= TAGS_MAX_PER_RUN);

  function commitInput() {
    // 支持一次输入/粘贴多个逗号分隔的标签
    for (const part of input.split(',')) tags = addTag(tags, part);
    input = '';
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' || e.key === ',') {
      e.preventDefault();
      commitInput();
    } else if (e.key === 'Backspace' && input === '' && tags.length > 0) {
      tags = removeTag(tags, tags[tags.length - 1]);
    }
  }

  function save() {
    if (input.trim()) commitInput();
    onSave?.(normalizeTags(tags));
  }
</script>

<div class="border border-border rounded-lg p-3 bg-background" data-testid="tag-input">
  <div class="flex flex-wrap items-center gap-1.5">
    {#each tags as tag (tag)}
      <span class="tag-chip" style={tagChipStyle(tag)}>
        {tag}
        {#if !disabled}
          <button
            type="button"
            class="ml-0.5 opacity-70 hover:opacity-100"
            aria-label={`Remove ${tag}`}
            onclick={() => (tags = removeTag(tags, tag))}
          >
            <X class="size-3" />
          </button>
        {/if}
      </span>
    {/each}
    <input
      class="flex-1 min-w-24 px-2 py-1 text-xs bg-transparent outline-none placeholder:text-muted-foreground"
      placeholder={atCap ? `Max ${TAGS_MAX_PER_RUN} tags` : 'Type a tag, Enter to add'}
      bind:value={input}
      onkeydown={onKeydown}
      disabled={disabled || atCap}
      maxlength={64}
    />
  </div>

  {#if available.length > 0}
    <div class="flex flex-wrap items-center gap-1.5 mt-2 pt-2 border-t border-border/60">
      <span class="text-[10px] text-muted-foreground mr-1">Suggestions:</span>
      {#each available as s (s)}
        <button
          type="button"
          class="px-1.5 py-0.5 rounded border border-dashed border-border text-[10px] text-muted-foreground hover:bg-accent hover:text-foreground"
          onclick={() => (tags = addTag(tags, s))}
        >
          + {s}
        </button>
      {/each}
    </div>
  {/if}

  <div class="flex gap-2 justify-end mt-3">
    <button
      type="button"
      class="px-3 py-1 text-xs border border-border rounded-md hover:bg-accent"
      onclick={() => onCancel?.()}
    >
      Cancel
    </button>
    <button
      type="button"
      class="px-3 py-1 text-xs bg-primary text-primary-foreground rounded-md disabled:opacity-30"
      onclick={save}
      disabled={disabled}
    >
      Save
    </button>
  </div>
</div>
