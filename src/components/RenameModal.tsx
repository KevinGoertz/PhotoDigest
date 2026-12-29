import { FilePenLine, Folder, FolderTree, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../api';
import { AppConfig, RenameResult } from '../types';

interface RenameModalProps {
  open: boolean;
  config: AppConfig;
  currentFolder: string;
  onClose: () => void;
  onSaveScriptPath: (scriptPath: string) => Promise<void>;
  onRenameComplete: (result: RenameResult) => void;
}

export function RenameModal({
  open,
  config,
  currentFolder,
  onClose,
  onSaveScriptPath,
  onRenameComplete,
}: RenameModalProps) {
  const [scope, setScope] = useState<'folder' | 'library'>('folder');
  const [scriptPath, setScriptPath] = useState(config.pythonRenameScriptPath);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState('');
  const [result, setResult] = useState<RenameResult | null>(null);

  useEffect(() => {
    if (open) {
      setScope('folder');
      setScriptPath(config.pythonRenameScriptPath);
      setError('');
      setResult(null);
    }
  }, [open, config.pythonRenameScriptPath]);

  if (!open) return null;

  const folderLabel = currentFolder ? currentFolder.split('/').join(' / ') : 'Library Root';

  const handleRun = async () => {
    setError('');
    setResult(null);
    const trimmed = scriptPath.trim();
    if (!trimmed) {
      setError('Enter the path to your Python (.py) rename script first.');
      return;
    }

    setRunning(true);
    try {
      if (trimmed !== config.pythonRenameScriptPath.trim()) {
        await onSaveScriptPath(trimmed);
      }
      const res = await api.runBulkRename(scope, scope === 'folder' ? currentFolder : undefined);
      setResult(res);
      onRenameComplete(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Rename failed');
    } finally {
      setRunning(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-[2px] p-4"
      role="dialog"
      aria-modal="true"
      aria-label="Rename Photos"
      onClick={() => {
        if (!running) onClose();
      }}
    >
      <div
        className="w-full max-w-lg rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-5 h-13 flex items-center justify-between border-b border-[var(--border-hairline)]">
          <div className="flex items-center gap-2">
            <FilePenLine className="w-4 h-4 text-[var(--text-muted)]" />
            <h2 className="text-sm font-semibold font-display">Rename Photos</h2>
          </div>
          <button
            type="button"
            disabled={running}
            onClick={onClose}
            className="p-1.5 rounded-md text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-40 transition-colors"
            aria-label="Close rename dialog"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="p-5 space-y-4">
          <div className="space-y-2">
            <span className="block text-xs font-medium text-[var(--text-primary)]">Scope</span>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <button
                type="button"
                onClick={() => setScope('folder')}
                className={`p-3 rounded-md border text-left transition-colors flex items-start gap-2.5 ${
                  scope === 'folder'
                    ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                    : 'border-[var(--border-hairline)] bg-[var(--bg-canvas)] hover:border-[var(--border-strong)]'
                }`}
              >
                <Folder className={`w-4 h-4 mt-0.5 shrink-0 ${scope === 'folder' ? 'text-[var(--accent)]' : 'text-[var(--text-muted)]'}`} />
                <div className="min-w-0">
                  <div className="text-xs font-medium text-[var(--text-primary)]">Current folder</div>
                  <div className="text-[11px] font-mono text-[var(--text-muted)] truncate mt-0.5" title={folderLabel}>
                    {folderLabel}
                  </div>
                </div>
              </button>

              <button
                type="button"
                onClick={() => setScope('library')}
                className={`p-3 rounded-md border text-left transition-colors flex items-start gap-2.5 ${
                  scope === 'library'
                    ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                    : 'border-[var(--border-hairline)] bg-[var(--bg-canvas)] hover:border-[var(--border-strong)]'
                }`}
              >
                <FolderTree className={`w-4 h-4 mt-0.5 shrink-0 ${scope === 'library' ? 'text-[var(--accent)]' : 'text-[var(--text-muted)]'}`} />
                <div className="min-w-0">
                  <div className="text-xs font-medium text-[var(--text-primary)]">Entire library</div>
                  <div className="text-[11px] font-mono text-[var(--text-muted)] truncate mt-0.5" title={config.libraryPath}>
                    {config.libraryPath || 'Library Root'}
                  </div>
                </div>
              </button>
            </div>
          </div>

          <div className="space-y-1.5">
            <label htmlFor="rename-script-path" className="block text-xs font-medium text-[var(--text-primary)]">
              Python Rename Script Path (<span className="font-mono">.py</span>)
            </label>
            <input
              id="rename-script-path"
              type="text"
              placeholder="C:\Scripts\bulk_rename_photos.py"
              value={scriptPath}
              onChange={(e) => setScriptPath(e.target.value)}
              className="w-full px-3 py-2 text-xs font-mono rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] focus:outline-none focus:ring-2 focus:ring-[var(--accent)]"
            />
            <p className="text-[11px] text-[var(--text-muted)] leading-relaxed">
              PhotoDigest runs your script with the target directory path as its argument (no shell),
              then reconciles <span className="font-mono">photodigest.cache</span> to drop old filenames.
              Share your Python script anytime if you&apos;d like it ported directly into PhotoDigest.
            </p>
          </div>

          {error && (
            <div className="px-3 py-2 rounded-md border border-[var(--danger)]/30 bg-[var(--danger-soft)] text-[var(--danger)] text-xs font-mono whitespace-pre-wrap max-h-32 overflow-y-auto">
              {error}
            </div>
          )}

          {result && (
            <div className="px-3 py-2.5 rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] space-y-1.5 text-xs">
              <div className="font-medium text-[var(--text-primary)]">
                Rename finished · reconciled {result.foldersReconciled} folder{result.foldersReconciled === 1 ? '' : 's'}
                {result.rowsPruned > 0 ? ` (${result.rowsPruned} stale cache row${result.rowsPruned === 1 ? '' : 's'} pruned)` : ''}
              </div>
              {result.stdout.trim() && (
                <pre className="text-[11px] font-mono text-[var(--text-secondary)] whitespace-pre-wrap max-h-36 overflow-y-auto">
                  {result.stdout.trim()}
                </pre>
              )}
            </div>
          )}
        </div>

        <div className="px-5 py-3 border-t border-[var(--border-hairline)] bg-[var(--bg-canvas)] flex items-center justify-end gap-2">
          <button
            type="button"
            disabled={running}
            onClick={onClose}
            className="px-3.5 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-50 transition-colors"
          >
            {result ? 'Done' : 'Cancel'}
          </button>
          <button
            type="button"
            disabled={running}
            onClick={() => void handleRun()}
            className="px-3.5 py-1.5 text-xs font-medium rounded-md bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] disabled:opacity-50 transition-colors whitespace-nowrap"
          >
            {running
              ? 'Running script…'
              : scope === 'library'
              ? 'Rename Entire Library'
              : 'Rename Current Folder'}
          </button>
        </div>
      </div>
    </div>
  );
}
