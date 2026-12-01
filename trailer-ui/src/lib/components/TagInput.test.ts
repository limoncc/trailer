import { describe, it, expect, vi } from 'vitest';
import { mount, unmount, tick } from 'svelte';
import TagInput from './TagInput.svelte';

function mountInput(props: Record<string, unknown> = {}) {
  const target = document.createElement('div');
  document.body.appendChild(target);
  const component = mount(TagInput, { target, props });
  return { target, component };
}

function keydown(el: HTMLElement, key: string) {
  el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
}

describe('TagInput', () => {
  it('renders initial tags as chips', async () => {
    const { target, component } = mountInput({ value: ['baseline', 'paper'] });
    await tick();
    const chips = [...target.querySelectorAll('.tag-chip')].map((c) => c.textContent?.trim());
    expect(chips).toEqual(['baseline', 'paper']);
    unmount(component);
    target.remove();
  });

  it('adds a chip on Enter and comma-separated input', async () => {
    const { target, component } = mountInput({});
    await tick();
    const input = target.querySelector('input') as HTMLInputElement;
    input.value = 'alpha';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await tick();
    // Svelte bind:value 已同步;直接派发 keydown
    keydown(input, 'Enter');
    await tick();
    input.value = 'b1, b2';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await tick();
    keydown(input, ',');
    await tick();
    const chips = [...target.querySelectorAll('.tag-chip')].map((c) => c.textContent?.trim());
    expect(chips).toEqual(['alpha', 'b1', 'b2']);
    expect((target.querySelector('input') as HTMLInputElement).value).toBe('');
    unmount(component);
    target.remove();
  });

  it('removes chip via × button and Backspace on empty input', async () => {
    const { target, component } = mountInput({ value: ['a', 'b'] });
    await tick();
    const removeBtn = target.querySelector('button[aria-label="Remove a"]') as HTMLButtonElement;
    removeBtn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await tick();
    expect([...target.querySelectorAll('.tag-chip')].map((c) => c.textContent?.trim())).toEqual([
      'b',
    ]);
    const input = target.querySelector('input') as HTMLInputElement;
    keydown(input, 'Backspace');
    await tick();
    expect(target.querySelectorAll('.tag-chip')).toHaveLength(0);
    unmount(component);
    target.remove();
  });

  it('clicking a suggestion adds the tag', async () => {
    const { target, component } = mountInput({ value: ['a'], suggestions: ['a', 'b', 'c'] });
    await tick();
    const suggestions = [...target.querySelectorAll('button')].filter((b) =>
      b.textContent?.includes('b'),
    );
    suggestions[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await tick();
    const chips = [...target.querySelectorAll('.tag-chip')].map((c) => c.textContent?.trim());
    expect(chips).toEqual(['a', 'b']);
    // 已有项不重复出现在建议里
    expect(target.textContent!).not.toContain('+ a');
    unmount(component);
    target.remove();
  });

  it('Save emits normalized tags; pending input committed', async () => {
    const onSave = vi.fn();
    const { target, component } = mountInput({ value: ['a ', 'a', 'b'], onSave });
    await tick();
    // 待输入框内容在 Save 时先提交
    const input = target.querySelector('input') as HTMLInputElement;
    input.value = 'c';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await tick();
    const saveBtn = [...target.querySelectorAll('button')].find(
      (b) => b.textContent?.trim() === 'Save',
    ) as HTMLButtonElement;
    saveBtn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await tick();
    expect(onSave).toHaveBeenCalledWith(['a', 'b', 'c']);
    unmount(component);
    target.remove();
  });

  it('Cancel calls onCancel without onSave', async () => {
    const onSave = vi.fn();
    const onCancel = vi.fn();
    const { target, component } = mountInput({ value: ['a'], onSave, onCancel });
    await tick();
    const cancelBtn = [...target.querySelectorAll('button')].find(
      (b) => b.textContent?.trim() === 'Cancel',
    ) as HTMLButtonElement;
    cancelBtn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await tick();
    expect(onCancel).toHaveBeenCalled();
    expect(onSave).not.toHaveBeenCalled();
    unmount(component);
    target.remove();
  });
});
