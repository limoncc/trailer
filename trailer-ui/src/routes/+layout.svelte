<script lang="ts">
  import { browser } from '$app/environment';
  import { onMount } from 'svelte';
  import '../app.css';
  import Button from '$lib/components/ui/Button.svelte';
  import { api } from '$lib/utils/api';
  import { applyCustomTheme, loadCustomTheme, saveCustomTheme, loadThemeState, applyThemeState, themeStateFromJson } from '$lib/theme-builder/color';
  import {
    CORE_THEMES, NEW_LIGHT_THEMES, NEW_DARK_THEMES, THEME_SWATCHES, isDarkTheme, migrateThemeName, themeLabel,
  } from '$lib/theme-builder/themePresets';
  import {
    Check, Compass, FileText, LayoutGrid, Microscope, Moon, Sun, Trash2, Upload, Zap, Leaf,
    FlaskConical, Palette,
  } from 'lucide-svelte';
  import * as Sidebar from '$lib/components/ui/sidebar/index.js';
  import { sidebarState } from '$lib/sidebar-state.svelte';
  import { IsMobile } from '$lib/hooks/is-mobile.svelte';
  import { initAuthFetch } from '$lib/utils/authFetch';
  import { isShareView } from '$lib/utils/shareView';
  import { fetchServerVersion, UI_VERSION, type ServerVersion } from '$lib/utils/version';
  import { createAuthReadyPromise, signalAuthReady, authReady } from '$lib/utils/auth';
  import { refreshInterval } from '$lib/refresh.svelte';
  import { getProjects, getOwners, getUser, setProjects, setOwners, setUser, getLatestRun, setLatestRun, pickLatestRun, getRunsById, setRunsById, runIdFromPath } from '$lib/projectsStore.svelte';
  import { page } from '$app/state';

  let { children } = $props();

  // 尽早 patch 全局 fetch 注入 Bearer token —— 刷新页面时子组件 onMount 的请求
  // 会先于父组件 $effect 执行,若不提前 patch 会因无 token 而 401
  if (browser) initAuthFetch();

  let projects = $derived(getProjects());
  let owners = $derived(getOwners());
  let user = $derived(getUser());
  let latestRun = $derived(getLatestRun());
  // 折叠态入口:用户正在浏览的 run 优先,否则回退最近的 run;不在列表的 run 只知 id
  const activeRun = $derived.by(() => {
    const urlId = runIdFromPath(page.url.pathname);
    if (!urlId) return latestRun;
    return getRunsById().get(urlId) ?? { id: urlId, name: urlId, project: '', created_at: 0 };
  });
  const activeRunLabel = $derived(
    activeRun ? (activeRun.project ? `${activeRun.project} / ${activeRun.name}` : activeRun.name) : '',
  );
  // PROJECTS 侧边栏:搜索 + 分页
  const PROJECTS_PER_PAGE = 20;
  let projectSearch = $state('');
  let projectPage = $state(1);
  const filteredProjects = $derived(
    projects.filter((p) => p.toLowerCase().includes(projectSearch.trim().toLowerCase())),
  );
  const projectTotalPages = $derived(Math.max(1, Math.ceil(filteredProjects.length / PROJECTS_PER_PAGE)));
  const pagedProjects = $derived(
    filteredProjects.slice((projectPage - 1) * PROJECTS_PER_PAGE, projectPage * PROJECTS_PER_PAGE),
  );
  function onProjectSearch(e: Event) {
    projectSearch = (e.currentTarget as HTMLInputElement).value;
    projectPage = 1;
  }
  // 主题初始化:旧名(editorial/red…)先迁移再应用,保证老用户不落回未定义态
  let theme = $state<string>(typeof localStorage !== 'undefined' ? migrateThemeName(localStorage.getItem('trailer_theme')) : 'light');
  /** 主题面板开关(16 个预设,点选代替循环切换) */
  let themePanelOpen = $state(false);
  /** 面板分组:固定四主题 + 染色明底 + 染色暗底 */
  const PANEL_GROUPS = [
    { label: 'Core', themes: [...CORE_THEMES] },
    { label: 'Tinted light', themes: [...NEW_LIGHT_THEMES] },
    { label: 'Tinted dark', themes: [...NEW_DARK_THEMES] },
  ] as const;

  const isMobile = new IsMobile();

  /** 主导航(数据驱动);adminOnly 项仅管理员可见。图标 + 文字,折叠态由 MenuButton 收成图标。 */
  const NAV_ITEMS = [
    { href: '/explore', label: 'Explore', icon: Compass, adminOnly: false },
    { href: '/reports', label: 'Reports', icon: FileText, adminOnly: false },
    { href: '/dashboard', label: 'Dashboard', icon: LayoutGrid, adminOnly: true },
    { href: '/shares', label: 'Shared Links', icon: Upload, adminOnly: false },
    { href: '/theme-builder', label: 'Theme Builder', icon: Palette, adminOnly: false },
  ] as const;
  const visibleNav = $derived(NAV_ITEMS.filter((i) => !i.adminOnly || user?.role === 'admin'));

  function clearInlineTheme() {
    const el = document.documentElement;
    for (const k of [...['background','foreground','card','card-foreground','popover','popover-foreground','primary','primary-foreground','secondary','secondary-foreground','muted','muted-foreground','accent','accent-foreground','destructive','border','input','ring','radius']]) {
      el.style.removeProperty(`--${k}`);
    }
  }

  /** 把主题偏好应用到 <html>:custom → 内联变量;预置 → data-theme */
  function applyThemePreference(t: { name: string; isDark?: boolean; vars?: Record<string, string> }) {
    theme = t.name;
    localStorage.setItem('trailer_theme', t.name);
    clearInlineTheme();
    if (t.name === 'custom' && t.vars) {
      applyCustomTheme({ vars: t.vars, isDark: !!t.isDark });
    } else {
      document.documentElement.setAttribute('data-theme', t.name);
      document.documentElement.classList.toggle('dark', t.isDark ?? isDarkTheme(t.name));
    }
  }

  /** 持久化当前主题到后端(按用户,跨设备保持) */
  async function persistTheme(name: string, isDark: boolean, vars?: Record<string, string>) {
    try {
      await api('/api/v1/users/me/theme', {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ theme: JSON.stringify({ name, isDark, vars }) }),
      });
    } catch { /* 未登录/失败忽略 */ }
  }

  /** 登录后拉取用户后端主题并应用 */
  async function loadUserTheme() {
    await authReady();
    try {
      const resp = await api('/api/v1/users/me/theme');
      if (!resp.ok) return;
      const data = await resp.json();
      const t = JSON.parse(data.theme || '{}');
      // custom:后端存的是完整 ThemeState(themeStateToJson 带 name 字段)→ 全量恢复
      // (含字体/图表色板/菜单;旧路径只恢复 vars+isDark 会丢这些维度)
      if (t && t.name === 'custom') {
        const ts = themeStateFromJson(data.theme);
        theme = 'custom';
        localStorage.setItem('trailer_theme', 'custom');
        applyThemeState(ts);
        return;
      }
      if (t && t.name) {
        // 旧预设名(editorial/red…)迁移后应用;isDark 按新主题名单推导
        applyThemePreference({ ...t, name: migrateThemeName(t.name) });
      }
    } catch { /* ignore */ }
  }

  /** 面板点选预设主题:应用 + 持久化 + 关面板 */
  function selectTheme(name: string) {
    const isDark = isDarkTheme(name);
    applyThemePreference({ name, isDark });
    persistTheme(name, isDark);
    themePanelOpen = false;
  }

  // Apply on init (localStorage for fast paint, then backend per-user theme)
  $effect(() => {
    const stored = migrateThemeName(localStorage.getItem('trailer_theme'));
    theme = stored;
    if (stored === 'custom') {
      // 优先恢复完整 ThemeState(含预设名/字体/chart/menu),旧数据回退到 CustomTheme
      const ts = loadThemeState();
      if (ts) { applyThemeState(ts); return; }
      const ct = loadCustomTheme();
      if (ct) { applyCustomTheme(ct); return; }
      theme = 'light';
    }
    document.documentElement.setAttribute('data-theme', stored);
    document.documentElement.classList.toggle('dark', isDarkTheme(stored));
  });

  onMount(() => {
    loadUserTheme();
    // 单一版本号:显示服务端二进制版本;/api/v1 不可达时兜底为构建期注入的 Cargo 版本
    fetchServerVersion().then((v) => (appVersion = v ?? { name: 'trailer', version: UI_VERSION }));
  });
  let sidebarWidth = $state(224);
  let dragging = $state(false);
  let confirmDelete = $state<string | null>(null);
  let deleteError = $state('');
  let appVersion = $state<ServerVersion | null>(null);
  let showVersionInfo = $state(false);

  /** 当前用户对该项目是否有管理权(admin 或项目 owner)。 */
  function canManage(project: string): boolean {
    return user?.role === 'admin' || owners.get(project) === user?.id;
  }

  async function deleteProject() {
    const name = confirmDelete;
    if (!name) return;
    try {
      const resp = await fetch(`/api/v1/projects/${encodeURIComponent(name)}/delete`, { method: 'POST' });
      if (resp.ok) {
        confirmDelete = null;
        deleteError = '';
        await loadProjects();
      } else {
        const err = await resp.json();
        deleteError = err.error || 'Failed to delete project';
      }
    } catch {
      deleteError = 'Network error';
    }
  }

  function loadUser() {
    const stored = localStorage.getItem('trailer_user');
    if (stored) {
      try { setUser(JSON.parse(stored)); signalAuthReady(); return; } catch {}
    }
    // Skip if user explicitly signed out
    if (localStorage.getItem('trailer_signed_out')) { signalAuthReady(); return; }
    // Auto-login with default admin credentials (local mode)
    fetch('/api/v1/auth/login', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ username: 'admin', password: 'admin' }),
    }).then(r => r.ok ? r.json() : null).then(d => {
      if (d) {
        localStorage.setItem('trailer_token', d.token);
        localStorage.setItem('trailer_user', JSON.stringify(d.user));
        localStorage.removeItem('trailer_signed_out');
        setUser(d.user);
      }
      signalAuthReady();
    }).catch(() => { signalAuthReady(); });
  }

  function logout() {
    localStorage.removeItem('trailer_token');
    localStorage.removeItem('trailer_user');
    localStorage.setItem('trailer_signed_out', '1');
    setUser(null);
    window.location.href = '/login';
  }

  async function loadProjects() {
    // 分享链接匿名访客:runs 列表接口仅登录可用(必 401),跳过避免控制台 401 噪音
    if (isShareView() && !localStorage.getItem('trailer_token')) return;
    try {
      // 侧边栏仅需 project/owner_id/run_id/name/created_at,fields=lite 省略 config/env/summary
      const resp = await fetch('/api/v1/runs?limit=1000&fields=lite');
      if (resp.ok) {
        const runs = await resp.json();
        const projSet = new Set<string>();
        const ownersMap = new Map<string, number | null>();
        const liteRuns = [];
        const byId = new Map();
        for (const r of runs) {
          projSet.add(r.project);
          if (!ownersMap.has(r.project)) ownersMap.set(r.project, r.owner_id ?? null);
          const lite = { id: r.run_id, name: r.name, project: r.project, created_at: r.created_at };
          liteRuns.push(lite);
          byId.set(lite.id, lite);
        }
        setProjects([...projSet]);
        setOwners(ownersMap);
        setLatestRun(pickLatestRun(liteRuns));
        setRunsById(byId);
      }
    } catch (_) {}
  }

  function restoreWidth() {
    try {
      const saved = localStorage.getItem('trailer-sidebar-width');
      if (saved) sidebarWidth = parseInt(saved, 10);
    } catch { /* ignore */ }
  }

  function startDrag(e: PointerEvent) {
    e.preventDefault();
    const startX = e.clientX;
    const startW = sidebarWidth;
    const handle = e.currentTarget as HTMLElement;

    function onMove(ev: MouseEvent) {
      const w = Math.max(160, Math.min(500, startW + (ev.clientX - startX)));
      sidebarWidth = w;
    }

    function onUp() {
      dragging = false;
      try { localStorage.setItem('trailer-sidebar-width', String(sidebarWidth)); } catch {}
      document.removeEventListener('pointermove', onMove);
      document.removeEventListener('pointerup', onUp);
    }

    dragging = true;
    handle.setPointerCapture(e.pointerId);
    document.addEventListener('pointermove', onMove);
    document.addEventListener('pointerup', onUp);
  }

  $effect(() => { createAuthReadyPromise(); loadUser(); });
  $effect(() => { authReady().then(() => loadProjects()); });
  $effect(() => { restoreWidth(); });
</script>

<svelte:head>
  <title>Trailer</title>
</svelte:head>

<!-- Esc 关闭主题面板 -->
<svelte:window onkeydown={(e) => { if (e.key === 'Escape') themePanelOpen = false; }} />

<Sidebar.Provider
  open={sidebarState.open}
  onOpenChange={(v) => sidebarState.setOpen(v)}
  class={dragging ? 'sidebar-dragging' : ''}
  style={`--sidebar-width: ${sidebarWidth}px`}
>
  <Sidebar.Root collapsible="icon">
    <Sidebar.Header class="border-b border-border">
      <div class="flex items-center justify-between gap-1 group-data-[collapsible=icon]:justify-center">
        <a href="/" class="flex min-w-0 items-center gap-2 overflow-hidden" title="Trailer">
          <Microscope class="size-5 shrink-0" />
          <span class="group-data-[collapsible=icon]:hidden">
            <span class="block text-lg font-bold leading-tight">Trailer</span>
            <span class="block text-xs text-muted-foreground">Experiment Tracking</span>
          </span>
        </a>
        <div class="relative flex shrink-0 items-center gap-0.5 group-data-[collapsible=icon]:hidden">
          <Button
            variant="ghost"
            size="icon"
            onclick={() => (themePanelOpen = !themePanelOpen)}
            title={themeLabel(theme)}
            aria-haspopup="dialog"
            aria-expanded={themePanelOpen}
          >
            {#if theme === 'light'}<Sun class="size-4" />
            {:else if theme === 'dark'}<Moon class="size-4" />
            {:else if theme === 'cyber'}<Zap class="size-4" />
            {:else if theme === 'nature'}<Leaf class="size-4" />
            {:else}<Palette class="size-4" />{/if}
          </Button>
          <Sidebar.Trigger class="size-8" />
          <!-- 主题面板:遮罩点击关闭;面板按 Core / Tinted light / Tinted dark 分组 -->
          {#if themePanelOpen}
            <div class="fixed inset-0 z-40" role="presentation" onclick={() => (themePanelOpen = false)}></div>
            <div
              class="absolute right-0 top-full z-50 mt-1 w-56 rounded-lg border border-border bg-card p-2 shadow-xl"
              role="dialog"
              aria-label="Theme"
            >
              {#each PANEL_GROUPS as group}
                <div class="mb-1.5 last:mb-0">
                  <div class="px-1 pb-1 text-[10px] font-semibold uppercase text-muted-foreground">{group.label}</div>
                  <div class="grid grid-cols-2 gap-0.5">
                    {#each group.themes as t (t)}
                      <button
                        type="button"
                        onclick={() => selectTheme(t)}
                        aria-pressed={theme === t}
                        class="flex items-center gap-1.5 rounded-md px-1.5 py-1 text-xs transition-colors {theme === t ? 'bg-accent font-medium text-accent-foreground' : 'hover:bg-accent/60'}"
                      >
                        <span
                          class="size-3.5 shrink-0 rounded-full border border-border"
                          style="background: linear-gradient(135deg, {THEME_SWATCHES[t].bg} 55%, {THEME_SWATCHES[t].primary} 45%);"
                        ></span>
                        <span class="truncate">{themeLabel(t)}</span>
                        {#if theme === t}<Check class="ml-auto size-3 shrink-0" />{/if}
                      </button>
                    {/each}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>
      </div>
      <!-- 折叠态:居中的展开按钮(主题按钮让位) -->
      <div class="hidden justify-center group-data-[collapsible=icon]:flex">
        <Sidebar.Trigger class="size-8" />
      </div>
    </Sidebar.Header>

    <Sidebar.Content>
      <!-- Projects:折叠态整体隐藏(48px 下项目名无意义) -->
      <Sidebar.Group class="group-data-[collapsible=icon]:hidden">
        <Sidebar.GroupLabel>Projects</Sidebar.GroupLabel>
        <Sidebar.GroupContent>
          {#if projects.length > 0}
            <div class="px-2 pb-1">
              <Sidebar.Input
                placeholder="Search projects..."
                value={projectSearch}
                oninput={onProjectSearch}
              />
            </div>
          {/if}
          {#if projects.length > 0}
            <Sidebar.Menu>
              {#each pagedProjects as p}
                <Sidebar.MenuItem>
                  <div class="flex items-center gap-0 group">
                    <Sidebar.MenuButton class="flex-1 px-2" tabindex={-1}>
                      {#snippet child({ props })}
                        <a {...props} href="/?project={p}">
                          <FlaskConical />
                          <span>{p}</span>
                        </a>
                      {/snippet}
                    </Sidebar.MenuButton>
                    {#if canManage(p)}
                      <button
                        onclick={() => { confirmDelete = p; deleteError = ''; }}
                        class="p-1.5 rounded text-muted-foreground opacity-0 group-hover:opacity-100 hover:text-destructive hover:bg-destructive/10 transition-all shrink-0"
                        title="Delete project"
                      >
                        <Trash2 class="size-3" />
                      </button>
                    {/if}
                  </div>
                </Sidebar.MenuItem>
              {:else}
                <p class="text-xs text-muted-foreground px-2 py-2">No projects found</p>
              {/each}
            </Sidebar.Menu>
            {#if projectTotalPages > 1}
              <div class="flex items-center justify-between px-2 pt-2 text-[11px]">
                <button
                  onclick={() => (projectPage = Math.max(1, projectPage - 1))}
                  disabled={projectPage <= 1}
                  class="px-1.5 py-0.5 border border-border rounded-md hover:bg-accent/50 disabled:opacity-40 disabled:hover:bg-transparent"
                >← Prev</button>
                <span class="text-muted-foreground">{projectPage} / {projectTotalPages}</span>
                <button
                  onclick={() => (projectPage = Math.min(projectTotalPages, projectPage + 1))}
                  disabled={projectPage >= projectTotalPages}
                  class="px-1.5 py-0.5 border border-border rounded-md hover:bg-accent/50 disabled:opacity-40 disabled:hover:bg-transparent"
                >Next →</button>
              </div>
            {/if}
          {:else}
            <p class="text-xs text-muted-foreground px-2 py-4">{isShareView() ? 'Sign in to browse projects' : 'Loading projects...'}</p>
          {/if}
        </Sidebar.GroupContent>
      </Sidebar.Group>

      <!-- 折叠态:当前/最近 run 快捷入口(展开态由完整 Projects 列表覆盖;无 run 不显示) -->
      <Sidebar.Group class="hidden group-data-[collapsible=icon]:block">
        <Sidebar.GroupContent>
          <Sidebar.Menu>
            {#if activeRun}
              <Sidebar.MenuItem>
                <Sidebar.MenuButton tooltipContent={activeRunLabel}>
                  {#snippet child({ props })}
                    <a {...props} href={`/run/${activeRun.id}`}>
                      <FlaskConical />
                      <span>{activeRun.name}</span>
                    </a>
                  {/snippet}
                </Sidebar.MenuButton>
              </Sidebar.MenuItem>
            {/if}
          </Sidebar.Menu>
        </Sidebar.GroupContent>
      </Sidebar.Group>

      <!-- 主导航 -->
      <Sidebar.Group>
        <Sidebar.GroupContent>
          <Sidebar.Menu>
            {#each visibleNav as item}
              <Sidebar.MenuItem>
                <Sidebar.MenuButton tooltipContent={item.label}>
                  {#snippet child({ props })}
                    <a {...props} href={item.href}>
                      <item.icon />
                      <span>{item.label}</span>
                    </a>
                  {/snippet}
                </Sidebar.MenuButton>
              </Sidebar.MenuItem>
            {/each}
          </Sidebar.Menu>
        </Sidebar.GroupContent>
      </Sidebar.Group>
    </Sidebar.Content>

    <Sidebar.Footer>
      <!-- Refresh interval:折叠态隐藏 -->
      <div class="group-data-[collapsible=icon]:hidden border-t border-border px-1 py-2 flex items-center justify-between text-xs text-muted-foreground">
        <span class="flex items-center gap-1.5">
          <svg class="size-3" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M21 12a9 9 0 1 1-9-9"/><path d="M21 3v6h-6"/></svg>
          Auto-refresh
        </span>
        <select
          class="text-[10px] bg-transparent border border-border rounded px-1 py-0.5 text-foreground"
          bind:value={$refreshInterval}
        >
          <option value={0}>Off</option>
          <option value={5}>5s</option>
          <option value={10}>10s</option>
          <option value={30}>30s</option>
          <option value={60}>60s</option>
        </select>
      </div>

      <!-- User section:折叠态只剩头像 + tooltip -->
      <div class="border-t border-border pt-2 flex items-center gap-2 text-xs">
        {#if user}
          <Sidebar.MenuButton
            class="flex-1 group-data-[collapsible=icon]:p-0! group-data-[collapsible=icon]:justify-center"
            tooltipContent={user.username}
          >
            {#snippet child({ props })}
              <a {...props} href="/profile">
                <span class="size-6 rounded-full bg-primary text-primary-foreground flex items-center justify-center text-[10px] font-bold shrink-0">
                  {user.username[0].toUpperCase()}
                </span>
                <span class="flex-1 min-w-0 text-left group-data-[collapsible=icon]:hidden">
                  <span class="block font-medium text-foreground truncate">{user.username}</span>
                  <span class="block text-muted-foreground text-[10px]">{user.role}</span>
                </span>
              </a>
            {/snippet}
          </Sidebar.MenuButton>
          <button onclick={logout} class="text-[10px] text-muted-foreground hover:text-foreground shrink-0 px-1 underline group-data-[collapsible=icon]:hidden">Sign out</button>
        {:else}
          <a href="/login" class="block w-full px-3 py-2 text-xs text-muted-foreground hover:text-foreground">
            Sign in
          </a>
        {/if}
      </div>

      <!-- Copyright:折叠态隐藏 -->
      <div class="border-t border-border px-2 py-2 text-center text-[10px] text-muted-foreground group-data-[collapsible=icon]:hidden">
        {#if appVersion}
          <button onclick={() => showVersionInfo = true} title="About Trailer"
            class="font-mono underline decoration-dotted underline-offset-2 hover:text-foreground cursor-pointer">v{appVersion.version}</button>{' '}
        {/if}
        © {new Date().getFullYear()} Trailer · <a href="mailto:limoncc@icloud.com" class="underline hover:text-foreground">limoncc@icloud.com</a>
      </div>
    </Sidebar.Footer>

    <Sidebar.Rail />
  </Sidebar.Root>

  <!-- 拖拽把手:仅展开态 + 桌面端(折叠时宽度由 --sidebar-width-icon 接管)。
       z-30 需压过 Sidebar.Rail 的 z-20——rail 的贴边热区恰好覆盖把手位置 -->
  {#if !isMobile.current && sidebarState.open}
    <div
      class="z-30 w-1 shrink-0 cursor-col-resize hover:bg-ring/50 transition-colors bg-transparent"
      style="touch-action:none"
      role="presentation"
      onpointerdown={startDrag}
    ></div>
  {/if}

  <!-- 移动端(<768px)侧栏抽屉默认收起,悬浮按钮打开 -->
  {#if isMobile.current}
    <div class="fixed top-2 left-2 z-30">
      <Sidebar.Trigger />
    </div>
  {/if}

  <main class="h-svh flex-1 min-w-0 overflow-auto">
    {@render children()}
  </main>

  {#if confirmDelete}
    <div class="fixed inset-0 bg-black/30 z-40" role="presentation" onclick={() => confirmDelete = null} onkeydown={(e) => { if (e.key === 'Escape') confirmDelete = null; }}></div>
    <div class="fixed top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 z-50 bg-card border border-border rounded-xl shadow-xl p-6 w-80">
      <h3 class="text-sm font-semibold mb-2">Delete Project</h3>
      {#if deleteError}
        <p class="text-xs text-destructive mb-3">{deleteError}</p>
      {:else}
        <p class="text-xs text-foreground mb-4">Delete project <strong>"{confirmDelete}"</strong> and all its runs?</p>
      {/if}
      <div class="flex gap-2 justify-end">
        <button onclick={() => confirmDelete = null} class="px-3 py-1 text-xs border border-border rounded-md">Cancel</button>
        <button onclick={deleteProject} disabled={!!deleteError}
          class="px-3 py-1 text-xs bg-destructive text-destructive-foreground rounded-md disabled:opacity-30">Delete</button>
      </div>
    </div>
  {/if}

  {#if showVersionInfo && appVersion}
    <div class="fixed inset-0 bg-black/30 z-40" role="presentation" onclick={() => showVersionInfo = false} onkeydown={(e) => { if (e.key === 'Escape') showVersionInfo = false; }}></div>
    <div class="fixed top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 z-50 bg-card border border-border rounded-xl shadow-xl p-6 w-80">
      <h3 class="text-sm font-semibold mb-3">About Trailer</h3>
      <div class="space-y-1.5 text-xs">
        <div class="flex justify-between"><span class="text-muted-foreground">Service</span><span class="font-mono">{appVersion.name}</span></div>
        <div class="flex justify-between"><span class="text-muted-foreground">Version</span><span class="font-mono">v{appVersion.version}</span></div>
      </div>
      <div class="flex justify-end mt-4">
        <button onclick={() => showVersionInfo = false} class="px-3 py-1 text-xs border border-border rounded-md">Close</button>
      </div>
    </div>
  {/if}
</Sidebar.Provider>
