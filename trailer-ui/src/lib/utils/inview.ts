/**
 * Svelte `use:inview` action — renders children only when element is visible.
 * Frees GPU memory for off-screen G2 charts.
 *
 * Usage: `<div use:inview> <Chart /> </div>`
 */
export function inview(node: HTMLElement) {
  let visible = true;

  // jsdom(测试环境)/旧 WebView 没有 IntersectionObserver:降级为常可见,
  // 不 observe——组件挂载不能因环境缺 API 抛未捕获异常而中断
  // (同 LineChart 挂载处对 ResizeObserver 的缺失兜底)
  if (typeof IntersectionObserver === 'undefined') {
    return {};
  }

  const observer = new IntersectionObserver(
    ([entry]) => {
      if (entry.isIntersecting && !visible) {
        visible = true;
        node.style.visibility = 'visible';
      } else if (!entry.isIntersecting && visible) {
        visible = false;
        node.style.visibility = 'hidden';
      }
    },
    { rootMargin: '200px 0px 200px 0px' }
  );

  observer.observe(node);

  return {
    destroy() {
      observer.disconnect();
    },
  };
}
