import { describe, it, expect, vi } from 'vitest';
import {
  EMPTY_BOARDS_DATA,
  collectBoardMetrics,
  collectBoardsNeed,
  diffBoardsNeed,
  fetchBoardsData,
  type BoardsData,
} from './boardsData';
import type { DashWidget } from '$lib/utils/dashboard';

function jsonResp(payload: unknown): Response {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

describe('boardsData demand-driven fetching & incremental merge', () => {
  it('makes 0 network requests for a line + info only board', async () => {
    const widgets: DashWidget[] = [
      { id: 'w1', type: 'line', w: 18, h: 6, metrics: [{ key: 'loss', context: 'train' }] },
      {
        id: 'w2',
        type: 'info',
        w: 18,
        h: 4,
        items: [
          { src: 'status' },
          { src: 'metric', key: 'acc', context: 'val' },
        ],
      },
    ];
    const need = collectBoardsNeed(widgets);
    const fx = vi.fn();
    const res = await fetchBoardsData('run-1', EMPTY_BOARDS_DATA, need, {
      fetchImpl: fx as unknown as typeof fetch,
    });
    expect(fx).not.toHaveBeenCalled();
    expect(res).toBe(EMPTY_BOARDS_DATA);

    // collectBoardMetrics captures both line metrics and info metric tiles
    expect(collectBoardMetrics(widgets)).toEqual([
      { key: 'loss', context: 'train' },
      { key: 'acc', context: 'val' },
    ]);
  });

  it('fetches only requested figure kinds and specific tableId without loading full table list', async () => {
    const widgets: DashWidget[] = [
      { id: 'w1', type: 'pca', w: 12, h: 6, name: 'emb' },
      { id: 'w2', type: 'table', w: 12, h: 6, tableId: 7 },
    ];
    const need = collectBoardsNeed(widgets);
    const urls: string[] = [];
    const fx = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      urls.push(url);
      if (url.includes('/figures')) {
        return jsonResp([{ run_id: 'r1', step: 10, name: 'emb', kind: 'pca', body: '{}' }]);
      }
      if (url.endsWith('/tables/7')) {
        return jsonResp({
          id: 7,
          run_id: 'r1',
          step: 10,
          name: 'eval',
          columns: ['a'],
          data: [[1]],
          row_count: 1,
        });
      }
      return jsonResp([]);
    });

    const data = await fetchBoardsData('r1', EMPTY_BOARDS_DATA, need, {
      fetchImpl: fx as unknown as typeof fetch,
    });
    expect(urls.sort()).toEqual([
      '/api/v1/runs/r1/figures?kinds=pca',
      '/api/v1/runs/r1/tables/7',
    ]);
    expect(data.figures).toHaveLength(1);
    expect(data.tables).toHaveLength(1);
    expect(data.tables[0].data).toEqual([[1]]);
  });

  it('uses per-kind after_step on incremental polls and preserves existing full table data when tableList merges', async () => {
    const prev: BoardsData = {
      histograms: [
        {
          run_id: 'r1',
          key: 'w',
          context: 'l1',
          step: 10,
          wall_time: 1,
          bucket_limits: [0, 1],
          bucket_counts: [1, 2],
          min: 0,
          max: 1,
          num: 3,
          sum: 1,
          sum_squares: 1,
        },
      ],
      figures: [
        { run_id: 'r1', step: 10, name: 'p', kind: 'pca', body: 'p10' },
        { run_id: 'r1', step: 5, name: 'i', kind: 'png', body: 'i5' },
      ],
      texts: [{ run_id: 'r1', step: 3, name: 'log', body: 'hi' }],
      tables: [{ id: 7, run_id: 'r1', step: 10, name: 'eval', columns: ['a'], data: [[1]], row_count: 1 }],
      media: [{ id: 2, run_id: 'r1', step: 4, name: 'm', kind: 'image', ext: 'png', size: 10 }],
    };

    const urls: string[] = [];
    const fx = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      urls.push(url);
      if (url.includes('/histograms')) {
        return jsonResp([{ ...prev.histograms[0], step: 20 }]);
      }
      if (url.includes('kinds=pca')) {
        return jsonResp([{ run_id: 'r1', step: 20, name: 'p', kind: 'pca', body: 'p20' }]);
      }
      if (url.includes('kinds=png')) {
        return jsonResp([{ run_id: 'r1', step: 8, name: 'i', kind: 'png', body: 'i8' }]);
      }
      if (url.includes('/texts')) {
        return jsonResp([{ run_id: 'r1', step: 6, name: 'log', body: 'new' }]);
      }
      if (url.includes('/tables?include_data=false')) {
        return jsonResp([
          { id: 7, run_id: 'r1', step: 10, name: 'eval', columns: ['a'], data: [], row_count: 1 },
          { id: 8, run_id: 'r1', step: 20, name: 'eval2', columns: ['b'], data: [], row_count: 2 },
        ]);
      }
      if (url.includes('/media')) {
        return jsonResp([{ id: 3, run_id: 'r1', step: 9, name: 'm2', kind: 'image', ext: 'png', size: 20 }]);
      }
      return jsonResp([]);
    });

    const next = await fetchBoardsData(
      'r1',
      prev,
      { histograms: true, figureKinds: ['pca', 'png'], texts: true, tableList: true, media: true },
      { incremental: true, fetchImpl: fx as unknown as typeof fetch },
    );

    expect(urls).toContain('/api/v1/runs/r1/histograms?after_step=10');
    expect(urls).toContain('/api/v1/runs/r1/figures?kinds=pca&after_step=10');
    expect(urls).toContain('/api/v1/runs/r1/figures?kinds=png&after_step=5');
    expect(urls).toContain('/api/v1/runs/r1/texts?after_step=3');
    expect(urls).toContain('/api/v1/runs/r1/tables?include_data=false&after_step=10');
    expect(urls).toContain('/api/v1/runs/r1/media?after_step=4');

    expect(next.histograms.map((h) => h.step)).toEqual([10, 20]);
    expect(next.figures.map((f) => `${f.kind}:${f.step}`)).toEqual(['png:5', 'png:8', 'pca:10', 'pca:20']);
    expect(next.texts.map((t) => t.step)).toEqual([3, 6]);
    // id=7 keeps its full data [[1]], id=8 added as metadata
    expect(next.tables.find((t) => t.id === 7)?.data).toEqual([[1]]);
    expect(next.tables.find((t) => t.id === 8)?.row_count).toBe(2);
    expect(next.media.map((m) => m.id)).toEqual([2, 3]);
  });

  it('computes diffBoardsNeed accurately when switching boards', () => {
    const loaded = { histograms: true, figureKinds: ['pca'], tableIds: [7] };
    const target = { histograms: true, figureKinds: ['pca', 'landscape'], texts: true, tableIds: [7, 9] };
    expect(diffBoardsNeed(target, loaded)).toEqual({
      histograms: false,
      figureKinds: ['landscape'],
      texts: true,
      tableList: false,
      tableIds: [9],
      media: false,
    });
  });
});
