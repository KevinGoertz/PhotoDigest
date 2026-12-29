import { Database, FolderOpen, Pause, Play, RefreshCw, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api, formatDateShort, formatFileSize, isTauriRuntime } from '../api';
import {
  AppConfig,
  BackgroundScanStatus,
  DirectoryCacheStats,
  DirectorySortOrder,
  PerfLogInfo,
  RepoFileInfo,
  ThemePreference,
} from '../types';

type SettingsTab = 'general' | 'cache' | 'shortcuts' | 'opensource';

interface SettingsModalProps {
  open: boolean;
  config: AppConfig;
  currentFolder: string;
  themePreference: ThemePreference;
  scanStatus: BackgroundScanStatus | null;
  onStartScan: () => void;
  onPauseScan: () => void;
  onClose: () => void;
  onSaveConfig: (next: AppConfig) => Promise<void>;
  onThemeChange: (pref: ThemePreference) => void;
  onCacheRebuilt: () => void;
}

const RESOLUTION_PRESETS = [
  { label: '1280 px', desc: 'Compact / Laptop', value: 1280 },
  { label: '1600 px', desc: '1920×1080 UI default', value: 1600 },
  { label: '1920 px', desc: 'Full HD edge', value: 1920 },
  { label: '2560 px', desc: '1440p / Crisp detail', value: 2560 },
];

const SHORTCUTS = [
  { keys: '1 – 5', action: 'Set EXIF/XMP star rating (1–5) and advance to next photo' },
  { keys: '0', action: 'Clear rating (0 stars) on current photo' },
  { keys: 'Delete', action: 'Stage photo for deletion (Apply Changes moves it to .recycle_bin) and advance' },
  { keys: 'Backspace', action: 'Undo last rating change or undelete from .recycle_bin and jump back' },
  { keys: '← / →', action: 'Move to previous or next photo' },
  { keys: '↑ / ↓', action: 'Navigate rows in Snapshot Grid view' },
  { keys: 'Enter', action: 'Open selected photo in Single-Image Viewer' },
  { keys: 'Esc', action: 'Return to Snapshot Grid view or close modal' },
  { keys: 'G / V', action: 'Switch between Grid and Viewer modes' },
  { keys: 'I', action: 'Toggle EXIF & XMP metadata inspector' },
];

export function SettingsModal({
  open,
  config,
  currentFolder,
  themePreference,
  scanStatus,
  onStartScan,
  onPauseScan,
  onClose,
  onSaveConfig,
  onThemeChange,
  onCacheRebuilt,
}: SettingsModalProps) {
  const [tab, setTab] = useState<SettingsTab>('general');
  const [draft, setDraft] = useState<AppConfig>(config);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [cacheStats, setCacheStats] = useState<DirectoryCacheStats[]>([]);
  const [cacheLoading, setCacheLoading] = useState(false);
  const [rebuilding, setRebuilding] = useState(false);
  const [repoFiles, setRepoFiles] = useState<RepoFileInfo[]>([]);
  const [activeRepoFile, setActiveRepoFile] = useState<string>('LICENSE');
  const [perfLogInfo, setPerfLogInfo] = useState<PerfLogInfo | null>(null);
  const [clearingLog, setClearingLog] = useState(false);

  useEffect(() => {
    if (open) {
      setDraft(config);
      setError('');
    }
  }, [open, config]);

  useEffect(() => {
    if (!open) return;
    if (tab === 'general' && isTauriRuntime()) {
      api
        .getPerfLogInfo()
        .then((info) => setPerfLogInfo(info))
        .catch(() => {});
    } else if (tab === 'cache') {
      setCacheLoading(true);
      api
        .getCacheStats(currentFolder)
        .then((res) => setCacheStats(res.stats))
        .catch(() => {})
        .finally(() => setCacheLoading(false));
    } else if (tab === 'opensource' && repoFiles.length === 0) {
      api
        .getRepoInfo()
        .then((res) => setRepoFiles(res.files))
        .catch(() => {});
    }
  }, [open, tab, currentFolder, repoFiles.length]);

  if (!open) return null;

  const handleSave = async () => {
    setSaving(true);
    setError('');
    try {
      await onSaveConfig(draft);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to save configuration');
    } finally {
      setSaving(false);
    }
  };

  const handleRebuild = async (folder?: string) => {
    setRebuilding(true);
    try {
      await api.rebuildCache(folder);
      const res = await api.getCacheStats(folder !== undefined ? folder : undefined);
      setCacheStats(res.stats);
      onCacheRebuilt();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Cache rebuild failed');
    } finally {
      setRebuilding(false);
    }
  };

  const handleScanAllStats = async () => {
    setCacheLoading(true);
    setError('');
    try {
      const res = await api.getCacheStats();
      setCacheStats(res.stats);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to scan folders');
    } finally {
      setCacheLoading(false);
    }
  };

  const selectedRepoEntry = repoFiles.find((f) => f.path === activeRepoFile) ?? repoFiles[0];
  const totalDbBytes = cacheStats.reduce((sum, s) => sum + s.dbSizeBytes, 0);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-[2px] p-4"
      role="dialog"
      aria-modal="true"
      aria-label="PhotoDigest Settings"
      onClick={onClose}
    >
      <div
        className="w-full max-w-3xl max-h-[85vh] flex flex-col rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="px-6 h-14 flex items-center justify-between border-b border-[var(--border-hairline)] shrink-0">
          <h2 className="text-base font-semibold font-display">Settings &amp; Library Tools</h2>
          <button
            type="button"
            onClick={onClose}
            className="p-1.5 rounded-md text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
            aria-label="Close settings"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Tab Bar */}
        <div className="px-6 flex items-center gap-6 border-b border-[var(--border-hairline)] shrink-0 overflow-x-auto">
          {(
            [
              { id: 'general', label: 'General' },
              { id: 'cache', label: 'Disk Cache' },
              { id: 'shortcuts', label: 'Shortcuts' },
              { id: 'opensource', label: 'Open Source & Roadmap' },
            ] as const
          ).map((t) => (
            <button
              key={t.id}
              type="button"
              onClick={() => setTab(t.id)}
              className={`py-3 text-[13px] font-medium border-b-2 transition-colors whitespace-nowrap shrink-0 ${
                tab === t.id
                  ? 'border-[var(--accent)] text-[var(--text-primary)]'
                  : 'border-transparent text-[var(--text-muted)] hover:text-[var(--text-primary)]'
              }`}
            >
              {t.label}
            </button>
          ))}
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-6 space-y-6">
          {error && (
            <div className="px-3.5 py-2.5 rounded-md border border-[var(--danger)]/30 bg-[var(--danger-soft)] text-[var(--danger)] text-xs">
              {error}
            </div>
          )}

          {tab === 'general' && (
            <div className="space-y-6">
              <div className="space-y-1.5">
                <label htmlFor="library-path-input" className="block text-sm font-medium text-[var(--text-primary)]">
                  Photo Library Path
                </label>
                <div className="flex items-center gap-2">
                  <input
                    id="library-path-input"
                    type="text"
                    value={draft.libraryPath}
                    onChange={(e) => setDraft((d) => ({ ...d, libraryPath: e.target.value }))}
                    className="flex-1 min-w-0 px-3 py-2 text-xs font-mono rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] focus:outline-none focus:ring-2 focus:ring-[var(--accent)]"
                  />
                  {isTauriRuntime() && (
                    <button
                      type="button"
                      onClick={async () => {
                        const picked = await api.pickLibraryFolder();
                        if (picked) {
                          setDraft((d) => ({ ...d, libraryPath: picked }));
                        }
                      }}
                      className="inline-flex items-center gap-1.5 px-3 py-2 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap shrink-0"
                    >
                      <FolderOpen className="w-3.5 h-3.5" />
                      Browse…
                    </button>
                  )}
                </div>
                <p className="text-xs text-[var(--text-muted)]">
                  PhotoDigest automatically creates <span className="font-mono">.recycle_bin/</span> at the root and a binary <span className="font-mono">photodigest.cache</span> file inside each folder.
                </p>
              </div>

              <div className="space-y-2">
                <label className="block text-sm font-medium text-[var(--text-primary)]">
                  Viewing Cache Resolution
                </label>
                <div className="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
                  {RESOLUTION_PRESETS.map((preset) => {
                    const active = draft.viewMaxEdge === preset.value;
                    return (
                      <button
                        key={preset.value}
                        type="button"
                        onClick={() => setDraft((d) => ({ ...d, viewMaxEdge: preset.value }))}
                        className={`p-3 rounded-md border text-left transition-colors ${
                          active
                            ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                            : 'border-[var(--border-hairline)] hover:border-[var(--border-strong)] bg-[var(--bg-canvas)]'
                        }`}
                      >
                        <div className={`font-mono text-sm font-medium tabular-nums ${active ? 'text-[var(--accent)]' : 'text-[var(--text-primary)]'}`}>
                          {preset.label}
                        </div>
                        <div className="text-[11px] text-[var(--text-muted)] mt-0.5">{preset.desc}</div>
                      </button>
                    );
                  })}
                </div>
                <div className="flex items-center gap-4 pt-2">
                  <label htmlFor="custom-edge" className="text-xs text-[var(--text-secondary)] whitespace-nowrap">
                    Custom max edge (px):
                  </label>
                  <input
                    id="custom-edge"
                    type="number"
                    min={640}
                    max={3840}
                    step={80}
                    value={draft.viewMaxEdge}
                    onChange={(e) => setDraft((d) => ({ ...d, viewMaxEdge: Number(e.target.value) || 1600 }))}
                    className="w-24 px-2.5 py-1 text-xs font-mono tabular-nums rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)]"
                  />
                  <label htmlFor="thumb-quality" className="text-xs text-[var(--text-secondary)] whitespace-nowrap ml-2">
                    JPEG Quality:
                  </label>
                  <input
                    id="thumb-quality"
                    type="range"
                    min={60}
                    max={96}
                    value={draft.thumbQuality}
                    onChange={(e) => setDraft((d) => ({ ...d, thumbQuality: Number(e.target.value) }))}
                    className="flex-1 accent-[var(--accent)]"
                  />
                  <span className="font-mono text-xs tabular-nums text-[var(--text-primary)] w-8 text-right">
                    {draft.thumbQuality}%
                  </span>
                </div>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-6 pt-2 border-t border-[var(--border-hairline)]">
                <div className="space-y-1.5">
                  <label htmlFor="dir-sort" className="block text-sm font-medium text-[var(--text-primary)]">
                    Directory Sort Order
                  </label>
                  <select
                    id="dir-sort"
                    value={draft.dirSortOrder}
                    onChange={(e) => setDraft((d) => ({ ...d, dirSortOrder: e.target.value as DirectorySortOrder }))}
                    className="w-full px-3 py-2 text-sm rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] focus:outline-none focus:ring-2 focus:ring-[var(--accent)]"
                  >
                    <option value="name-asc">Name (A–Z)</option>
                    <option value="name-desc">Name (Z–A)</option>
                    <option value="date-desc">Date Modified (Newest first)</option>
                    <option value="date-asc">Date Modified (Oldest first)</option>
                  </select>
                </div>

                <div className="space-y-1.5">
                  <span className="block text-sm font-medium text-[var(--text-primary)]">Appearance</span>
                  <div className="flex items-center gap-1 p-1 rounded-md bg-[var(--bg-subtle)] border border-[var(--border-hairline)]">
                    {(['system', 'light', 'dark'] as const).map((mode) => (
                      <button
                        key={mode}
                        type="button"
                        onClick={() => onThemeChange(mode)}
                        className={`flex-1 py-1.5 text-xs font-medium rounded transition-colors capitalize ${
                          themePreference === mode
                            ? 'bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-sm'
                            : 'text-[var(--text-muted)] hover:text-[var(--text-primary)]'
                        }`}
                      >
                        {mode}
                      </button>
                    ))}
                  </div>
                </div>
              </div>

              {isTauriRuntime() && (
                <div className="pt-4 border-t border-[var(--border-hairline)] space-y-2.5">
                  <div className="flex items-center justify-between gap-4">
                    <label htmlFor="perf-log-toggle" className="flex items-center gap-2.5 cursor-pointer select-none">
                      <input
                        id="perf-log-toggle"
                        type="checkbox"
                        checked={Boolean(draft.perfLogEnabled)}
                        onChange={(e) => setDraft((d) => ({ ...d, perfLogEnabled: e.target.checked }))}
                        className="w-4 h-4 rounded accent-[var(--accent)]"
                      />
                      <span className="text-sm font-medium text-[var(--text-primary)]">
                        Enable Performance Diagnostic Log
                      </span>
                    </label>
                    <button
                      type="button"
                      disabled={clearingLog || !perfLogInfo || perfLogInfo.sizeBytes === 0}
                      onClick={async () => {
                        setClearingLog(true);
                        try {
                          await api.clearPerfLog();
                          const nextInfo = await api.getPerfLogInfo();
                          setPerfLogInfo(nextInfo);
                        } catch (err) {
                          setError(err instanceof Error ? err.message : 'Failed clearing performance log');
                        } finally {
                          setClearingLog(false);
                        }
                      }}
                      className="px-2.5 py-1 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-40 transition-colors whitespace-nowrap"
                    >
                      {clearingLog ? 'Clearing…' : 'Clear Log'}
                    </button>
                  </div>
                  <p className="text-xs text-[var(--text-muted)]">
                    Disabled by default. Records folder open, tree expansion, image read, and background scan timings (rotates automatically at 5 MB).
                    {perfLogInfo?.path && (
                      <>
                        {' '}Log file:{' '}
                        <span className="font-mono text-[11px] text-[var(--text-secondary)] break-all">
                          {perfLogInfo.path}
                        </span>
                        {perfLogInfo.sizeBytes > 0 && (
                          <span className="font-mono tabular-nums"> ({formatFileSize(perfLogInfo.sizeBytes)})</span>
                        )}
                      </>
                    )}
                  </p>
                </div>
              )}
            </div>
          )}

          {tab === 'cache' && (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-4 pb-3 border-b border-[var(--border-hairline)]">
                <div>
                  <div className="text-sm font-medium text-[var(--text-primary)] flex items-center gap-2">
                    <Database className="w-4 h-4 text-[var(--text-muted)]" />
                    Per-Directory Binary Cache (<span className="font-mono text-xs">photodigest.cache</span>)
                  </div>
                  <p className="text-xs text-[var(--text-muted)] mt-0.5 tabular-nums">
                    Active folder runs entirely in memory · {formatFileSize(totalDbBytes)} shown · target {config.viewMaxEdge}px preview
                  </p>
                </div>

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={cacheLoading || rebuilding}
                    onClick={handleScanAllStats}
                    className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-50 transition-colors whitespace-nowrap"
                  >
                    Scan All Folders
                  </button>
                  <button
                    type="button"
                    disabled={rebuilding}
                    onClick={() => handleRebuild(currentFolder)}
                    className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-50 transition-colors whitespace-nowrap"
                  >
                    <RefreshCw className={`w-3.5 h-3.5 ${rebuilding ? 'animate-spin' : ''}`} />
                    Rebuild Current
                  </button>
                  <button
                    type="button"
                    disabled={rebuilding}
                    onClick={() => handleRebuild(undefined)}
                    className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-md bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] disabled:opacity-50 transition-colors whitespace-nowrap"
                  >
                    Rebuild All
                  </button>
                </div>
              </div>

              {isTauriRuntime() && scanStatus && (
                <div className="p-3 rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] space-y-2">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="text-xs text-[var(--text-primary)] font-medium">
                      {scanStatus.state === 'complete'
                        ? 'Background Library Scan — Complete (100% cached)'
                        : scanStatus.state === 'paused'
                        ? 'Background Library Scan — Paused'
                        : scanStatus.state === 'scanning'
                        ? 'Background Library Scan — Running'
                        : 'Background Library Scan'}
                    </div>
                    <div className="flex items-center gap-2">
                      <span className="font-mono text-[11px] tabular-nums text-[var(--text-muted)]">
                        {scanStatus.totalFiles > 0
                          ? `${scanStatus.cachedFiles}/${scanStatus.totalFiles} files · ${scanStatus.percent.toFixed(1)}%`
                          : scanStatus.state === 'complete'
                          ? '0 files'
                          : 'Discovering folders…'}
                      </span>
                      {scanStatus.state === 'scanning' ? (
                        <button
                          type="button"
                          onClick={onPauseScan}
                          className="inline-flex items-center gap-1 px-2.5 py-1 text-[11px] font-medium rounded border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap"
                        >
                          <Pause className="w-3 h-3" />
                          Pause
                        </button>
                      ) : scanStatus.state === 'complete' ? (
                        <button
                          type="button"
                          onClick={onStartScan}
                          className="inline-flex items-center gap-1 px-2.5 py-1 text-[11px] font-medium rounded border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap"
                        >
                          <RefreshCw className="w-3 h-3" />
                          Re-check
                        </button>
                      ) : (
                        <button
                          type="button"
                          onClick={onStartScan}
                          className="inline-flex items-center gap-1 px-2.5 py-1 text-[11px] font-medium rounded bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] transition-colors whitespace-nowrap"
                        >
                          <Play className="w-3 h-3" />
                          {scanStatus.state === 'paused' ? 'Resume' : 'Start Scan'}
                        </button>
                      )}
                    </div>
                  </div>
                  <div className="h-1.5 w-full rounded-full bg-[var(--bg-subtle)] overflow-hidden">
                    <div
                      className="h-full bg-[var(--accent)] transition-all duration-300"
                      style={{ width: `${Math.min(100, Math.max(0, scanStatus.percent))}%` }}
                    />
                  </div>
                  <div className="text-[11px] text-[var(--text-muted)] font-mono truncate">
                    {scanStatus.state === 'scanning' && scanStatus.currentFolder
                      ? `Priority queue: ${scanStatus.currentFolder}${scanStatus.currentFile ? ` / ${scanStatus.currentFile}` : ''}`
                      : `Scans near current photo → current folder → closest folders, then stops at 100%`}
                  </div>
                </div>
              )}

              {cacheLoading ? (
                <div className="py-8 text-center text-xs text-[var(--text-muted)]">Scanning directory databases…</div>
              ) : (
                <div className="overflow-x-auto border border-[var(--border-hairline)] rounded-md">
                  <table className="w-full text-left text-xs">
                    <thead className="bg-[var(--bg-subtle)] text-[var(--text-secondary)] border-b border-[var(--border-hairline)]">
                      <tr>
                        <th className="py-2 px-3 font-medium">Folder</th>
                        <th className="py-2 px-3 font-medium text-right">Indexed</th>
                        <th className="py-2 px-3 font-medium text-right">Preview Edge</th>
                        <th className="py-2 px-3 font-medium text-right">DB Size</th>
                        <th className="py-2 px-3 font-medium text-right">Synced</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-hairline)] font-mono">
                      {cacheStats.map((row) => (
                        <tr key={row.folder} className="hover:bg-[var(--bg-canvas)]">
                          <td className="py-2 px-3 text-[var(--text-primary)]">{row.folder}</td>
                          <td className="py-2 px-3 text-right tabular-nums text-[var(--text-secondary)]">
                            {row.indexedCount}/{row.diskPhotoCount}
                            {row.staleCount > 0 ? ` (${row.staleCount} stale)` : ''}
                          </td>
                          <td className="py-2 px-3 text-right tabular-nums text-[var(--text-secondary)]">
                            {row.cacheMaxEdge ? `${row.cacheMaxEdge}px` : '—'}
                          </td>
                          <td className="py-2 px-3 text-right tabular-nums text-[var(--text-secondary)]">
                            {row.dbExists ? formatFileSize(row.dbSizeBytes) : 'missing'}
                          </td>
                          <td className="py-2 px-3 text-right text-[var(--text-muted)]">
                            {row.lastSyncedAt ? formatDateShort(row.lastSyncedAt) : '—'}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          )}

          {tab === 'shortcuts' && (
            <div className="divide-y divide-[var(--border-hairline)] border border-[var(--border-hairline)] rounded-md">
              {SHORTCUTS.map((s) => (
                <div key={s.keys} className="px-4 py-2.5 flex items-center justify-between gap-4 text-sm">
                  <span className="text-[var(--text-secondary)]">{s.action}</span>
                  <kbd className="px-2 py-1 text-xs font-mono rounded bg-[var(--bg-subtle)] text-[var(--text-primary)] border border-[var(--border-hairline)] whitespace-nowrap shrink-0">
                    {s.keys}
                  </kbd>
                </div>
              ))}
            </div>
          )}

          {tab === 'opensource' && (
            <div className="space-y-6">
              <div className="space-y-1.5">
                <label htmlFor="python-script" className="block text-sm font-medium text-[var(--text-primary)]">
                  External Python Bulk Rename Script (Planned Hook)
                </label>
                <input
                  id="python-script"
                  type="text"
                  placeholder="C:\Scripts\bulk_rename_photos.py"
                  value={draft.pythonRenameScriptPath}
                  onChange={(e) => setDraft((d) => ({ ...d, pythonRenameScriptPath: e.target.value }))}
                  className="w-full px-3 py-2 text-xs font-mono rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] focus:outline-none focus:ring-2 focus:ring-[var(--accent)]"
                />
                <p className="text-xs text-[var(--text-muted)]">
                  In the native Windows Tauri 2 build, PhotoDigest stores this path to launch your existing bulk rename script against the active folder and automatically reconcile <span className="font-mono">photodigest.cache</span> afterward.
                </p>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-3 gap-4 pt-3 border-t border-[var(--border-hairline)] text-xs">
                <div className="space-y-1">
                  <div className="font-semibold text-[var(--text-primary)]">Desktop Target</div>
                  <p className="text-[var(--text-secondary)] leading-relaxed">
                    Tauri 2 (Rust + React/WebView2) produces a compact installable Windows <span className="font-mono">.msi</span> / <span className="font-mono">.exe</span> (~10 MB) sharing this exact UI.
                  </p>
                </div>
                <div className="space-y-1">
                  <div className="font-semibold text-[var(--text-primary)]">Archive Mirroring</div>
                  <p className="text-[var(--text-secondary)] leading-relaxed">
                    Planned incremental backup engine skipping <span className="font-mono">.recycle_bin/</span> with optional <span className="font-mono">photodigest.cache</span> exclusion.
                  </p>
                </div>
                <div className="space-y-1">
                  <div className="font-semibold text-[var(--text-primary)]">Slideshow Transcode</div>
                  <p className="text-[var(--text-secondary)] leading-relaxed">
                    Planned batch exporter reusing the parallel resize &amp; orientation pipeline for rated subsets (e.g., 4★+).
                  </p>
                </div>
              </div>

              {repoFiles.length > 0 && (
                <div className="space-y-2 pt-3 border-t border-[var(--border-hairline)]">
                  <div className="text-xs font-semibold text-[var(--text-secondary)]">
                    Included GitHub &amp; GPLv2 Repository Files
                  </div>
                  <div className="flex flex-wrap gap-1.5">
                    {repoFiles.map((f) => (
                      <button
                        key={f.path}
                        type="button"
                        onClick={() => setActiveRepoFile(f.path)}
                        className={`px-2.5 py-1 text-[11px] font-mono rounded border transition-colors ${
                          activeRepoFile === f.path
                            ? 'border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent)]'
                            : 'border-[var(--border-hairline)] text-[var(--text-secondary)] hover:bg-[var(--bg-subtle)]'
                        }`}
                      >
                        {f.path}
                      </button>
                    ))}
                  </div>
                  {selectedRepoEntry && (
                    <div className="rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] p-3">
                      <div className="text-[11px] text-[var(--text-muted)] mb-2">{selectedRepoEntry.description}</div>
                      <pre className="text-[11px] font-mono text-[var(--text-secondary)] overflow-x-auto whitespace-pre-wrap max-h-36">
                        {selectedRepoEntry.preview}
                      </pre>
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-6 py-3.5 border-t border-[var(--border-hairline)] flex items-center justify-end gap-2.5 bg-[var(--bg-canvas)] shrink-0">
          <button
            type="button"
            onClick={onClose}
            className="px-4 py-2 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            Cancel
          </button>
          <button
            type="button"
            disabled={saving}
            onClick={handleSave}
            className="px-4 py-2 text-xs font-medium rounded-md bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] disabled:opacity-50 transition-colors"
          >
            {saving ? 'Saving…' : 'Save Settings'}
          </button>
        </div>
      </div>
    </div>
  );
}
