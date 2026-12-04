import { useEffect, useState } from 'react';
import { Modal } from './Drawer';
import { ALL_GATEWAY_KINDS, GATEWAY_KIND_META } from '../lib/gatewayMeta';
import type { GatewayConfig, GatewayGroupConfig, GatewayKind } from '../types';

export function AddGatewayModal({
  open,
  draft,
  onClose,
  onCreate,
}: {
  open: boolean;
  draft: GatewayConfig | null;
  onClose: () => void;
  onCreate: (id: string, group: GatewayGroupConfig) => void;
}) {
  const [kind, setKind] = useState<GatewayKind>('tts');
  const [id, setId] = useState('tts');
  const [path, setPath] = useState('/tts/v1');
  const [pathTouched, setPathTouched] = useState(false);
  const [description, setDescription] = useState('');
  const [isDefault, setIsDefault] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const existingIds = new Set(Object.keys(draft?.gateways || {}));

  const suggestIdForKind = (k: GatewayKind) => {
    if (!existingIds.has(k)) return k;
    let i = 2;
    while (existingIds.has(`${k}-${i}`)) i += 1;
    return `${k}-${i}`;
  };

  useEffect(() => {
    if (!open) return;
    const firstAvailable = ALL_GATEWAY_KINDS.find((k) => !existingIds.has(k)) || 'llm';
    const nextId = suggestIdForKind(firstAvailable);
    setKind(firstAvailable);
    setId(nextId);
    setPath(`/${nextId}/v1`);
    setPathTouched(false);
    setDescription('');
    setIsDefault(!(Object.values(draft?.gateways || {}).some((g) => g.kind === firstAvailable && g.default)));
    setErr(null);
  }, [open]);

  const handleKindChange = (nextKind: GatewayKind) => {
    const nextId = suggestIdForKind(nextKind);
    setKind(nextKind);
    setId(nextId);
    if (!pathTouched) setPath(`/${nextId}/v1`);
    const hasDefault = Object.values(draft?.gateways || {}).some((g) => g.kind === nextKind && g.default);
    setIsDefault(!hasDefault);
    setErr(null);
  };

  const handleIdChange = (raw: string) => {
    const cleaned = raw.toLowerCase().replace(/[^a-z0-9-_]/g, '');
    setId(cleaned);
    if (!pathTouched && cleaned) {
      setPath(`/${cleaned}/v1`);
    }
    setErr(null);
  };

  const submit = () => {
    const trimmedId = id.trim();
    const trimmedPath = path.trim() || `/${trimmedId}/v1`;
    if (!trimmedId || !/^[a-z0-9][a-z0-9-_]{0,47}$/.test(trimmedId)) {
      setErr('ID must start with a letter/digit and contain only lowercase letters, digits, - or _.');
      return;
    }
    if (existingIds.has(trimmedId)) {
      setErr(`Gateway "${trimmedId}" already exists.`);
      return;
    }
    if (!trimmedPath.startsWith('/')) {
      setErr('Path must start with "/".');
      return;
    }
    for (const [otherId, g] of Object.entries(draft?.gateways || {})) {
      const otherPath = (g.path || `/${otherId}/v1`).replace(/\/+$/, '');
      if (otherPath === trimmedPath.replace(/\/+$/, '')) {
        setErr(`Path "${trimmedPath}" is already used by gateway "${otherId}".`);
        return;
      }
    }

    const group: GatewayGroupConfig = {
      kind,
      path: trimmedPath,
      ingress: kind === 'llm' ? ['openai', 'anthropic'] : kind === 'decision' ? ['openai', 'gemini_decision'] : kind === 'rerank' ? ['rerank'] : ['openai'],
      enabled: true,
      default: isDefault,
      description: description.trim() || null,
      providers: {},
      combos: [],
    };
    onCreate(trimmedId, group);
    onClose();
  };

  const meta = GATEWAY_KIND_META[kind];

  return (
    <Modal
      open={open}
      title="Add Gateway Group"
      onClose={onClose}
      footer={
        <>
          <button
            type="button"
            onClick={onClose}
            className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={submit}
            className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            Create Gateway
          </button>
        </>
      }
    >
      <div className="space-y-3.5 text-xs">
        <div>
          <span className="block font-medium text-slate-600 dark:text-slate-300 mb-1.5">
            Gateway Kind
          </span>
          <div className="grid grid-cols-2 gap-1.5">
            {ALL_GATEWAY_KINDS.map((k) => {
              const m = GATEWAY_KIND_META[k];
              const Icon = m.icon;
              const selected = kind === k;
              return (
                <button
                  key={k}
                  type="button"
                  onClick={() => handleKindChange(k)}
                  className={`flex items-center gap-2 px-2.5 py-2 rounded-lg border text-left transition-colors ${
                    selected
                      ? 'border-[#1155CB] bg-blue-50/70 dark:bg-blue-950/40 text-[#1155CB] dark:text-blue-300'
                      : 'border-slate-200 dark:border-slate-700 hover:border-slate-300 dark:hover:border-slate-600'
                  }`}
                >
                  <Icon className="w-3.5 h-3.5 shrink-0" />
                  <span className="font-medium truncate">{m.shortLabel}</span>
                </button>
              );
            })}
          </div>
          <p className="mt-1.5 text-[11px] text-slate-500">
            {meta.description} · Endpoints: {meta.endpoints.join(', ')}
          </p>
        </div>

        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Group ID</span>
            <input
              value={id}
              onChange={(e) => handleIdChange(e.target.value)}
              placeholder="tts"
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Base Path</span>
            <input
              value={path}
              onChange={(e) => {
                setPathTouched(true);
                setPath(e.target.value);
              }}
              placeholder="/tts/v1"
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>

        <label className="block">
          <span className="font-medium text-slate-600 dark:text-slate-300">
            Description (optional)
          </span>
          <input
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="Team / environment notes"
            className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <label className="inline-flex items-center gap-2">
          <input
            type="checkbox"
            checked={isDefault}
            onChange={(e) => setIsDefault(e.target.checked)}
          />
          <span>
            Set as default group for legacy <code className="font-mono">/v1/...</code> aliases
          </span>
        </label>

        {err && <p className="text-red-600 dark:text-red-400">{err}</p>}
      </div>
    </Modal>
  );
}
