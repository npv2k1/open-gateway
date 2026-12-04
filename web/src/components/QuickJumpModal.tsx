import React, { useEffect, useMemo, useRef, useState } from 'react';
import { CornerDownLeft, Search, X } from 'lucide-react';
import { isModifiedEvent, type GatewayTab, type NavTab } from '../lib/router';

export interface QuickJumpItem {
  id: string;
  label: string;
  group: string;
  href: string;
  tab: NavTab;
  gatewayId?: string;
  gatewayTab?: GatewayTab;
  query?: Record<string, string>;
  icon: React.ComponentType<{ className?: string }>;
  keywords?: string[];
}

export function QuickJumpModal({
  open,
  items,
  onClose,
  onSelect,
}: {
  open: boolean;
  items: QuickJumpItem[];
  onClose: () => void;
  onSelect: (
    tab: NavTab,
    query?: Record<string, string>,
    opts?: { gatewayId?: string; gatewayTab?: GatewayTab },
  ) => void;
}) {
  const [search, setSearch] = useState('');
  const [cursor, setCursor] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return items;
    return items.filter((item) => {
      const hay = [item.label, item.group, item.href, ...(item.keywords || [])]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  }, [items, search]);

  useEffect(() => {
    if (!open) return;
    setSearch('');
    setCursor(0);
    const t = window.setTimeout(() => inputRef.current?.focus(), 0);
    return () => window.clearTimeout(t);
  }, [open]);

  useEffect(() => {
    if (cursor >= filtered.length) {
      setCursor(Math.max(0, filtered.length - 1));
    }
  }, [filtered.length, cursor]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      } else if (e.key === 'ArrowDown') {
        e.preventDefault();
        setCursor((c) => (filtered.length ? (c + 1) % filtered.length : 0));
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        setCursor((c) => (filtered.length ? (c - 1 + filtered.length) % filtered.length : 0));
      } else if (e.key === 'Enter' && filtered[cursor]) {
        e.preventDefault();
        const chosen = filtered[cursor];
        onSelect(chosen.tab, chosen.query, {
          gatewayId: chosen.gatewayId,
          gatewayTab: chosen.gatewayTab,
        });
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, filtered, cursor, onClose, onSelect]);

  if (!open) return null;

  return (
    <div className="fixed inset-0 z-50 flex items-start justify-center pt-[14vh] p-4">
      <div className="fixed inset-0 bg-slate-950/55 backdrop-blur-[1px]" onClick={onClose} />
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Quick Jump"
        className="relative z-10 w-full max-w-lg rounded-xl bg-white dark:bg-[#111827] shadow-2xl border border-slate-200 dark:border-slate-800 overflow-hidden"
      >
        <div className="flex items-center gap-2.5 px-4 py-3 border-b border-slate-200 dark:border-slate-800">
          <Search className="w-4 h-4 text-slate-400 shrink-0" />
          <input
            ref={inputRef}
            value={search}
            onChange={(e) => {
              setSearch(e.target.value);
              setCursor(0);
            }}
            placeholder="Jump to page…"
            className="flex-1 bg-transparent text-sm text-slate-900 dark:text-slate-100 placeholder:text-slate-400 focus:outline-none"
          />
          <button
            type="button"
            onClick={onClose}
            className="p-1 rounded-md text-slate-400 hover:text-slate-600 dark:hover:bg-slate-800"
            title="Close"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="max-h-80 overflow-y-auto py-1.5">
          {filtered.length ? (
            filtered.map((item, idx) => {
              const Icon = item.icon;
              const selected = idx === cursor;
              return (
                <a
                  key={item.id}
                  href={item.href}
                  onMouseEnter={() => setCursor(idx)}
                  onClick={(e) => {
                    if (isModifiedEvent(e)) return;
                    e.preventDefault();
                    onSelect(item.tab, item.query, {
                      gatewayId: item.gatewayId,
                      gatewayTab: item.gatewayTab,
                    });
                    onClose();
                  }}
                  className={`flex items-center justify-between gap-3 px-4 py-2 text-xs transition-colors ${
                    selected
                      ? 'bg-[#1155CB] text-white'
                      : 'text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-slate-800'
                  }`}
                >
                  <div className="flex items-center gap-2.5 min-w-0">
                    <Icon className="w-4 h-4 shrink-0 opacity-85" />
                    <span className="font-medium truncate">{item.label}</span>
                    <span
                      className={`text-[10px] uppercase tracking-wider px-1.5 py-0.5 rounded ${
                        selected
                          ? 'bg-white/20 text-white'
                          : 'bg-slate-100 dark:bg-slate-800 text-slate-500 dark:text-slate-400'
                      }`}
                    >
                      {item.group}
                    </span>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0 font-mono text-[11px] opacity-75">
                    <span className="hidden sm:inline">{item.href}</span>
                    {selected && <CornerDownLeft className="w-3.5 h-3.5" />}
                  </div>
                </a>
              );
            })
          ) : (
            <div className="px-4 py-8 text-center text-xs text-slate-400">
              No pages match &ldquo;{search}&rdquo;.
            </div>
          )}
        </div>

        <div className="px-4 py-2 border-t border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-[#0F172A] flex items-center justify-between text-[11px] text-slate-400">
          <span>↑↓ select · Enter open · Ctrl+click open in new tab</span>
          <span>Esc close</span>
        </div>
      </div>
    </div>
  );
}
