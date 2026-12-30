/**
 * SPDX-License-Identifier: GPL-2.0-only
 * PhotoDigest development & preview server (Express + Vite middleware).
 */

import dotenv from 'dotenv';
import express, { Request, Response } from 'express';
import fs from 'fs';
import path from 'path';
import { createServer as createViteServer } from 'vite';
import {
  DirectorySortOrder,
  applyPendingChanges,
  bulkRatePhotos,
  deletePhotoToRecycleBin,
  deleteRecycleBinItemPermanently,
  emptyRecycleBin,
  ensureSampleLibrarySeeded,
  getCacheStats,
  getDirectoryTree,
  getFolderChildren,
  getFolderPhotos,
  getPhotoBinary,
  getRecycleBinImage,
  getRepositoryFileSummary,
  listRecycleBin,
  loadConfig,
  loadUndoStack,
  ratePhoto,
  rebuildCache,
  renamePhoto,
  restoreFromRecycleBin,
  runPythonBulkRename,
  saveConfig,
  undoLastAction,
} from './server/library.ts';

dotenv.config();

const PORT = Number(process.env.PORT || 3000);
const isProduction = process.env.NODE_ENV === 'production';

async function startServer(): Promise<void> {
  await ensureSampleLibrarySeeded();

  const app = express();
  app.use(express.json({ limit: '1mb' }));

  const sendError = (res: Response, err: unknown, status = 400): void => {
    const message = err instanceof Error ? err.message : 'Unexpected server error';
    res.status(status).json({ error: message });
  };

  // Configuration
  app.get('/api/config', (_req: Request, res: Response) => {
    try {
      res.json(loadConfig());
    } catch (err) {
      sendError(res, err, 500);
    }
  });

  app.put('/api/config', (req: Request, res: Response) => {
    try {
      const updated = saveConfig(req.body);
      res.json(updated);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Directory tree
  app.get('/api/tree', (req: Request, res: Response) => {
    try {
      const sortParam = typeof req.query.sort === 'string' ? (req.query.sort as DirectorySortOrder) : undefined;
      res.json(getDirectoryTree(sortParam));
    } catch (err) {
      sendError(res, err, 500);
    }
  });

  app.get('/api/tree/children', (req: Request, res: Response) => {
    try {
      const folder = typeof req.query.folder === 'string' ? req.query.folder : '';
      const sortParam = typeof req.query.sort === 'string' ? (req.query.sort as DirectorySortOrder) : undefined;
      res.json({ children: getFolderChildren(folder, sortParam) });
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Folder photos (auto-syncs per-directory image_cache.db)
  app.get('/api/folder/photos', async (req: Request, res: Response) => {
    try {
      const folder = typeof req.query.folder === 'string' ? req.query.folder : '';
      const rating = typeof req.query.rating === 'string' ? req.query.rating : 'all';
      const data = await getFolderPhotos(folder, rating);
      res.json(data);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Serve cached thumbnail / preview / original bytes
  app.get('/api/photo/image', async (req: Request, res: Response) => {
    try {
      const folder = typeof req.query.folder === 'string' ? req.query.folder : '';
      const file = typeof req.query.file === 'string' ? req.query.file : '';
      const variantParam = typeof req.query.variant === 'string' ? req.query.variant : 'view';
      const variant = variantParam === 'small' || variantParam === 'original' ? variantParam : 'view';
      const { buffer, mimeType } = await getPhotoBinary(folder, file, variant);
      res.setHeader('Content-Type', mimeType);
      res.setHeader('Cache-Control', 'private, max-age=300');
      res.send(buffer);
    } catch (err) {
      sendError(res, err, 404);
    }
  });

  // Rate photo (writes EXIF/XMP + updates image_cache.db + pushes undo)
  app.post('/api/photo/rate', async (req: Request, res: Response) => {
    try {
      const { folder, fileName, rating } = req.body ?? {};
      if (typeof fileName !== 'string' || typeof rating !== 'number') {
        res.status(400).json({ error: 'fileName and numeric rating (0-5) are required' });
        return;
      }
      const result = await ratePhoto(typeof folder === 'string' ? folder : '', fileName, rating);
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Bulk-rate all photos in a directory matching the active rating filter
  app.post('/api/folder/bulk-rate', async (req: Request, res: Response) => {
    try {
      const { folder, ratingFilter, rating } = req.body ?? {};
      if (typeof rating !== 'number' || !Number.isFinite(rating)) {
        res.status(400).json({ error: 'Numeric rating (0-5) is required' });
        return;
      }
      const result = await bulkRatePhotos(
        typeof folder === 'string' ? folder : '',
        typeof ratingFilter === 'string' ? ratingFilter : 'all',
        rating
      );
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Rename single photo (preview mode applies immediately)
  app.post('/api/photo/rename', async (req: Request, res: Response) => {
    try {
      const { folder, fileName, newFileName } = req.body ?? {};
      if (typeof fileName !== 'string' || typeof newFileName !== 'string') {
        res.status(400).json({ error: 'fileName and newFileName are required' });
        return;
      }
      const result = await renamePhoto(typeof folder === 'string' ? folder : '', fileName, newFileName);
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Apply pending changes (in preview mode, ensures folder cache is synced)
  app.post('/api/folder/apply-changes', async (req: Request, res: Response) => {
    try {
      const { folder } = req.body ?? {};
      const result = await applyPendingChanges(typeof folder === 'string' ? folder : '');
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Progress endpoint for Apply Changes countdown parity
  app.get('/api/folder/apply-progress', (_req: Request, res: Response) => {
    res.json({
      active: false,
      done: 0,
      total: 0,
      phase: 'idle',
      startedAtMs: 0,
      etaSeconds: 0,
    });
  });

  // Run configured Python bulk-rename script against current folder or entire library
  app.post('/api/rename', async (req: Request, res: Response) => {
    try {
      const { scope, folder } = req.body ?? {};
      const normScope = scope === 'library' ? 'library' : 'folder';
      const result = await runPythonBulkRename(normScope, typeof folder === 'string' ? folder : '');
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Soft-delete photo into <libraryRoot>/.recycle_bin
  app.post('/api/photo/delete', async (req: Request, res: Response) => {
    try {
      const { folder, fileName } = req.body ?? {};
      if (typeof fileName !== 'string') {
        res.status(400).json({ error: 'fileName is required' });
        return;
      }
      const result = await deletePhotoToRecycleBin(typeof folder === 'string' ? folder : '', fileName);
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Undo last rating or delete action
  app.post('/api/undo', async (_req: Request, res: Response) => {
    try {
      const result = await undoLastAction();
      if (!result) {
        res.json({ empty: true });
        return;
      }
      res.json({ empty: false, ...result, remainingUndo: loadUndoStack().length });
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  app.get('/api/undo/history', (_req: Request, res: Response) => {
    try {
      const stack = loadUndoStack();
      res.json({ count: stack.length, top: stack[stack.length - 1] ?? null });
    } catch (err) {
      sendError(res, err, 500);
    }
  });

  // Recycle bin endpoints
  app.get('/api/recycle-bin', (_req: Request, res: Response) => {
    try {
      res.json({ items: listRecycleBin() });
    } catch (err) {
      sendError(res, err, 500);
    }
  });

  app.get('/api/recycle-bin/image', async (req: Request, res: Response) => {
    try {
      const recycleId = typeof req.query.id === 'string' ? req.query.id : '';
      const { buffer, mimeType } = await getRecycleBinImage(recycleId);
      res.setHeader('Content-Type', mimeType);
      res.setHeader('Cache-Control', 'private, max-age=120');
      res.send(buffer);
    } catch (err) {
      sendError(res, err, 404);
    }
  });

  app.post('/api/recycle-bin/restore', async (req: Request, res: Response) => {
    try {
      const { recycleId } = req.body ?? {};
      if (typeof recycleId !== 'string') {
        res.status(400).json({ error: 'recycleId is required' });
        return;
      }
      const restored = await restoreFromRecycleBin(recycleId);
      res.json(restored);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  app.post('/api/recycle-bin/delete', (req: Request, res: Response) => {
    try {
      const { recycleId } = req.body ?? {};
      if (typeof recycleId !== 'string') {
        res.status(400).json({ error: 'recycleId is required' });
        return;
      }
      deleteRecycleBinItemPermanently(recycleId);
      res.json({ ok: true });
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  app.post('/api/recycle-bin/empty', (_req: Request, res: Response) => {
    try {
      const deletedCount = emptyRecycleBin();
      res.json({ ok: true, deletedCount });
    } catch (err) {
      sendError(res, err, 500);
    }
  });

  // Per-directory image_cache.db management
  app.get('/api/cache/stats', async (req: Request, res: Response) => {
    try {
      const folder = typeof req.query.folder === 'string' ? req.query.folder : undefined;
      const stats = await getCacheStats(folder);
      res.json({ stats });
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  app.post('/api/cache/rebuild', async (req: Request, res: Response) => {
    try {
      const folder = typeof req.body?.folder === 'string' ? req.body.folder : undefined;
      const result = await rebuildCache(folder);
      res.json(result);
    } catch (err) {
      sendError(res, err, 400);
    }
  });

  // Open-source repo summary
  app.get('/api/repo/info', (_req: Request, res: Response) => {
    try {
      res.json({ files: getRepositoryFileSummary() });
    } catch (err) {
      sendError(res, err, 500);
    }
  });

  // Mount Vite middleware in dev or static dist in production
  if (!isProduction) {
    const vite = await createViteServer({
      server: { middlewareMode: true },
      appType: 'spa',
    });
    app.use(vite.middlewares);
  } else {
    const distDir = path.resolve(process.cwd(), 'dist');
    if (fs.existsSync(distDir)) {
      app.use(express.static(distDir));
      app.get('*', (_req: Request, res: Response) => {
        res.sendFile(path.join(distDir, 'index.html'));
      });
    }
  }

  app.listen(PORT, '0.0.0.0', () => {
    console.log(`PhotoDigest server listening on http://localhost:${PORT}`);
  });
}

startServer().catch((err) => {
  console.error('Failed to start PhotoDigest server:', err);
  process.exit(1);
});
