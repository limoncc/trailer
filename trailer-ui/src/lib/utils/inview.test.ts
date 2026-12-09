import { describe, it, expect, vi, afterEach } from 'vitest';
import { inview } from './inview';

// MetricCard use:inview 的回归测试:jsdom(测试环境)/旧 WebView 无 IntersectionObserver,
// 此前直接 new IntersectionObserver 抛未捕获 ReferenceError,全量 vitest 里把
// MetricCard.test.ts 打挂(单跑因异常归因时机不同而偶过)。守卫修复后:
// 缺 API 降级常可见(不 observe),有 API 正常 observe/断开。

describe('inview action', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('无 IntersectionObserver 环境不抛错,降级常可见(不 observe)', () => {
    // jsdom 原生不实现 IO(实测 typeof 'undefined' 且无 own 属性),直接依赖该事实;
    // 不用 stubGlobal(undefined) 模拟——其行为在合跑/单独跑间不稳定(实测 TypeError
    // "not a constructor" 间歇出现)。若未来 jsdom 实现了 IO,此断言会提醒改写。
    expect(typeof globalThis.IntersectionObserver).toBe('undefined');
    const node = document.createElement('div');
    expect(() => inview(node)).not.toThrow();
    // 返回合法 action 对象(Svelte action 允许空对象/undefined)
    const action = inview(node);
    expect(action?.destroy).toBeUndefined();
  });

  it('有 IntersectionObserver 时 observe 节点,destroy 断开', () => {
    const observe = vi.fn();
    const disconnect = vi.fn();
    class FakeIO {
      observe = observe;
      disconnect = disconnect;
      unobserve = vi.fn();
      constructor(_cb: unknown, _opts?: unknown) {}
    }
    vi.stubGlobal('IntersectionObserver', FakeIO);
    const node = document.createElement('div');
    const action = inview(node);
    expect(observe).toHaveBeenCalledWith(node);
    action.destroy?.();
    expect(disconnect).toHaveBeenCalled();
  });
});
