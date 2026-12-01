import { useEffect, useState } from 'react';
import type { GatewayConfig } from '../types';

export function RawConfigPage({
  draft,
  onReplaceDraft,
  onToast,
}: {
  draft: GatewayConfig | null;
  onReplaceDraft: (next: GatewayConfig) => void;
  onToast: (msg: string) => void;
}) {
  const [text, setText] = useState('');

  useEffect(() => {
    setText(draft ? JSON.stringify(draft, null, 2) : '');
  }, [draft]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to edit declarative JSON
        configuration.
      </div>
    );
  }

  const apply = () => {
    try {
      const parsed = JSON.parse(text);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new Error('Top-level value must be a JSON object');
      }
      onReplaceDraft(parsed as GatewayConfig);
      onToast('Applied JSON to draft. Click Review changes to validate and apply.');
    } catch (e) {
      onToast('Invalid JSON: ' + (e as Error).message);
    }
  };

  return (
    <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
      <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex items-center justify-between gap-3">
        <div>
          <h2 className="text-sm font-semibold">Declarative Gateway Config (JSON)</h2>
          <p className="text-xs text-slate-500">
            Same schema accepted by the Admin API (<code className="font-mono">POST /admin/config</code>).
          </p>
        </div>
        <div className="flex gap-2">
          <button
            onClick={() => setText(JSON.stringify(draft, null, 2))}
            className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
          >
            Reset from Draft
          </button>
          <button
            onClick={apply}
            className="px-3.5 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
          >
            Apply to Draft
          </button>
        </div>
      </div>
      <div className="p-4">
        <textarea
          rows={26}
          spellCheck={false}
          value={text}
          onChange={(e) => setText(e.target.value)}
          className="w-full p-3 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-950"
        />
      </div>
    </div>
  );
}
