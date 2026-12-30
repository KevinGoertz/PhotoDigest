import { ChevronDown, ChevronRight, Database, Folder, FolderOpen, Loader2, Trash2 } from 'lucide-react';
import { DirectoryNode, DirectorySortOrder } from '../types';

interface DirectoryTreeProps {
  root: DirectoryNode | null;
  selectedFolder: string;
  isRecycleBinSelected: boolean;
  recycleBinCount: number;
  expandedPaths: Set<string>;
  loadingPaths: Set<string>;
  sortOrder: DirectorySortOrder;
  onToggleExpand: (node: DirectoryNode) => void;
  onSelectFolder: (folderPath: string) => void;
  onSelectRecycleBin: () => void;
  onSortOrderChange: (sort: DirectorySortOrder) => void;
}

export function DirectoryTree({
  root,
  selectedFolder,
  isRecycleBinSelected,
  recycleBinCount,
  expandedPaths,
  loadingPaths,
  sortOrder,
  onToggleExpand,
  onSelectFolder,
  onSelectRecycleBin,
  onSortOrderChange,
}: DirectoryTreeProps) {
  const renderNode = (node: DirectoryNode, depth: number) => {
    const canExpand = node.hasChildren ?? node.children.length > 0;
    const isExpanded = expandedPaths.has(node.path);
    const isLoadingChildren = loadingPaths.has(node.path);
    const isSelected = !isRecycleBinSelected && selectedFolder === node.path;

    return (
      <div key={node.path || '__root'}>
        <div
          style={{ paddingLeft: `${5 + depth * 14}px` }}
          className={`group flex items-center gap-1.5 pr-3 h-8 text-[13px] rounded-md cursor-pointer transition-colors duration-100 select-none border-l-[3px] ${
            isSelected
              ? 'border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent)] font-bold ring-1 ring-inset ring-[var(--accent)]/25'
              : 'border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--text-primary)]'
          }`}
          onClick={() => onSelectFolder(node.path)}
          role="treeitem"
          aria-selected={isSelected}
          aria-expanded={canExpand ? isExpanded : undefined}
        >
          <button
            type="button"
            tabIndex={-1}
            onClick={(e) => {
              e.stopPropagation();
              if (canExpand) onToggleExpand(node);
            }}
            className={`w-4 h-4 flex items-center justify-center shrink-0 rounded hover:bg-black/5 dark:hover:bg-white/10 ${
              canExpand ? 'opacity-80' : 'opacity-0 pointer-events-none'
            }`}
            aria-label={isExpanded ? `Collapse ${node.name}` : `Expand ${node.name}`}
          >
            {isLoadingChildren ? (
              <Loader2 className="w-3 h-3 animate-spin" />
            ) : isExpanded ? (
              <ChevronDown className="w-3.5 h-3.5" />
            ) : (
              <ChevronRight className="w-3.5 h-3.5" />
            )}
          </button>

          {isExpanded && canExpand ? (
            <FolderOpen
              className={`w-4 h-4 shrink-0 ${isSelected ? 'text-[var(--accent)]' : 'text-[var(--text-muted)]'}`}
              strokeWidth={isSelected ? 2.25 : 1.75}
            />
          ) : (
            <Folder
              className={`w-4 h-4 shrink-0 ${isSelected ? 'text-[var(--accent)]' : 'text-[var(--text-muted)]'}`}
              strokeWidth={isSelected ? 2.25 : 1.75}
            />
          )}

          <span className="truncate flex-1" title={node.name}>
            {node.path === '' ? 'Library Root' : node.name}
          </span>

          {node.hasCacheDb && node.photoCount > 0 && (
            <Database
              className="w-3 h-3 shrink-0 opacity-45"
              aria-label="photodigest.cache ready"
            />
          )}

          <span
            className={`font-mono text-[11px] tabular-nums shrink-0 ${
              isSelected ? 'text-[var(--accent)] font-bold' : 'text-[var(--text-muted)]'
            }`}
          >
            {node.photoCount}
          </span>
        </div>

        {isExpanded && node.children.length > 0 && (
          <div role="group">{node.children.map((child) => renderNode(child, depth + 1))}</div>
        )}
      </div>
    );
  };

  return (
    <aside
      className="w-64 shrink-0 border-r border-[var(--border-hairline)] bg-[var(--bg-surface)] flex flex-col h-full select-none"
      aria-label="Photo library directories"
    >
      <div className="px-4 h-11 flex items-center justify-between border-b border-[var(--border-hairline)]">
        <span className="text-xs font-semibold tracking-wide text-[var(--text-secondary)]">
          Folders
        </span>
        <select
          aria-label="Sort directories"
          value={sortOrder}
          onChange={(e) => onSortOrderChange(e.target.value as DirectorySortOrder)}
          className="text-[11px] bg-transparent text-[var(--text-muted)] hover:text-[var(--text-primary)] focus:outline-none cursor-pointer"
        >
          <option value="name-asc" className="bg-[var(--bg-surface)] text-[var(--text-primary)]">Name A–Z</option>
          <option value="name-desc" className="bg-[var(--bg-surface)] text-[var(--text-primary)]">Name Z–A</option>
          <option value="date-desc" className="bg-[var(--bg-surface)] text-[var(--text-primary)]">Newest</option>
          <option value="date-asc" className="bg-[var(--bg-surface)] text-[var(--text-primary)]">Oldest</option>
        </select>
      </div>

      <div className="flex-1 overflow-y-auto px-2 py-2" role="tree">
        {root ? (
          renderNode(root, 0)
        ) : (
          <div className="px-3 py-4 space-y-2">
            {[1, 2, 3, 4].map((i) => (
              <div key={i} className="h-6 rounded bg-[var(--bg-subtle)] animate-pulse" />
            ))}
          </div>
        )}
      </div>

      <div className="p-2 border-t border-[var(--border-hairline)]">
        <button
          type="button"
          onClick={onSelectRecycleBin}
          className={`w-full flex items-center gap-2 px-3 h-9 rounded-md text-[13px] transition-colors duration-100 whitespace-nowrap border-l-[3px] ${
            isRecycleBinSelected
              ? 'border-[var(--danger)] bg-[var(--danger-soft)] text-[var(--danger)] font-bold ring-1 ring-inset ring-[var(--danger)]/25'
              : 'border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--text-primary)]'
          }`}
        >
          <Trash2 className="w-4 h-4 shrink-0" strokeWidth={isRecycleBinSelected ? 2.25 : 1.75} />
          <span className="flex-1 text-left truncate">Recycle Bin</span>
          <span className={`font-mono text-[11px] tabular-nums ${isRecycleBinSelected ? 'font-bold' : ''}`}>
            {recycleBinCount}
          </span>
        </button>
      </div>
    </aside>
  );
}
