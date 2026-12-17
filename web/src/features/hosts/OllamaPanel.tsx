import { useEffect, useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api } from '../../lib/api';
import { Button, Dialog, Input, Select, SelectItem } from '../../shared/ui';
import type { GatewayConfig, HostMetrics } from '../../types';
import { editDraft } from '../configuration/draft';
import {
  addModelRoute, compatible, embeddingOnly, memoryFit, readPull,
  type LocalModel, type ModelInfo, type PullProgress,
} from './ollama';

interface HostProps {
  name: string;
  draft: GatewayConfig;
  update: (change: (d: GatewayConfig) => void) => void;
}

function size(bytes?: number) {
  return bytes == null ? null : (bytes / 2 ** 30).toFixed(2) + ' GiB';
}

function RouteForm({ name, draft, update, model, info, done }: HostProps & {
  model: string;
  info: ModelInfo;
  done: (id: string) => void;
}) {
  const choices = Object.entries(draft.gateways ?? {}).filter(([, g]) => compatible(g, info));
  const [gateway, setGateway] = useState(choices[0]?.[0] ?? '');
  const [id, setId] = useState(('ollama-' + name + '-' + model).replace(/[^a-zA-Z0-9._-]/g, '-'));
  const [error, setError] = useState('');
  if (!choices.length) return <p>Create or enable a compatible chat or embedding gateway first.</p>;
  return (
    <form className="space-y-3" onSubmit={(event) => {
      event.preventDefault();
      const change = (d: GatewayConfig) => addModelRoute(d, gateway, name, model, info, id);
      try {
        editDraft(draft, change);
        update(change);
        done(id);
      } catch (err) {
        setError(err instanceof Error ? err.message : 'Could not create the route.');
      }
    }}>
      <p>Route <strong>{model}</strong> through {name}. Review and apply the draft to activate it.</p>
      <label className="block">Gateway
        <Select aria-label="Gateway" value={gateway} onValueChange={setGateway}>
          {choices.map(([key, group]) => <SelectItem key={key} value={key}>{key} · {group.kind}</SelectItem>)}
        </Select>
      </label>
      <label className="block">Provider and combo name
        <Input required value={id} onChange={(e) => setId(e.target.value)} />
      </label>
      {error && <p role="alert">{error}</p>}
      <Button type="submit">Add provider + combo to draft</Button>
    </form>
  );
}

type Action = 'Details' | 'Create provider + combo' | 'Unload' | 'Delete';

function PullStatus({ model, progress }: { model: string; progress: PullProgress }) {
  const { status, error, total, completed, digest } = progress;
  return (
    <div className="space-y-1 break-words">
      <p role={error ? 'alert' : 'status'}>
        <strong>{model}</strong> · {error || status} {digest?.slice(0, 19)}
      </p>
      {!error && status !== 'success' && (
        <>
          <progress className="w-full" aria-label="Layer download" max={total || 1}
            value={total ? completed ?? 0 : undefined} />
          {!!total && <span>{size(completed ?? 0)} / {size(total)}</span>}
        </>
      )}
    </div>
  );
}

export function OllamaPanel({ name, draft, update, latest, visible }: HostProps & {
  visible: boolean;
  latest: HostMetrics['latest'];
}) {
  const client = useQueryClient();
  const key = ['gateway', 'hosts', name, 'ollama', draft.hosts?.[name]];
  const catalog = useQuery({
    queryKey: [...key, 'tags'],
    queryFn: ({ signal }) => api.ollamaList(name, 'tags', signal),
    enabled: visible, refetchInterval: 30000,
  });
  const running = useQuery({
    queryKey: [...key, 'ps'],
    queryFn: ({ signal }) => api.ollamaList(name, 'ps', signal),
    enabled: visible, refetchInterval: 15000,
  });
  const jobs = useQuery({
    queryKey: [...key, 'pulls'],
    queryFn: ({ signal }) => api.ollamaPulls(name, signal),
    enabled: visible,
    refetchInterval: (query) => query.state.data?.pulls.some(({ progress }) =>
      !progress.error && progress.status !== 'success') ? 2000 : 15000,
  });
  const pending = jobs.data?.pulls.filter(({ progress }) =>
    !progress.error && progress.status !== 'success').length ?? 0;
  const previousPending = useRef(pending);
  const { refetch: reloadCatalog } = catalog;
  useEffect(() => {
    if (previousPending.current > pending) void reloadCatalog();
    previousPending.current = pending;
  }, [pending, reloadCatalog]);
  const [dialog, setDialog] = useState<{ action: Action; model: string } | null>(null);
  const { model = '', action } = dialog ?? {};
  const info = useQuery({
    queryKey: [...key, 'show', model],
    queryFn: ({ signal }) => api.ollamaInfo(name, model, signal),
    enabled: !!dialog && action !== 'Delete',
    retry: false,
  });
  const [tag, setTag] = useState('');
  const [progress, setProgress] = useState<PullProgress | null>(null);
  const [message, setMessage] = useState('');
  const controller = useRef<AbortController | null>(null);
  useEffect(() => () => controller.current?.abort(), []);
  const refresh = () => client.invalidateQueries({ queryKey: key });
  const pull = useMutation({
    mutationFn: async (model: string) => {
      controller.current = new AbortController();
      const response = await api.modelRequest(name, 'pull', model, { signal: controller.current.signal });
      await readPull(response, setProgress);
    },
    onSuccess: () => setTag(''),
    onError: (error) => setMessage(controller.current?.signal.aborted
      ? ''
      : error.message),
    onSettled: refresh,
    retry: false,
  });
  const change = useMutation({
    mutationFn: (op: 'delete' | 'unload') => api.modelRequest(name, op, model, {
      embedding: op === 'unload' ? embeddingOnly(info.data) : undefined,
    }),
    onSuccess: (_, op) => {
      setMessage((op === 'delete' ? 'Deleted ' : 'Unloaded ') + model + '.');
      setDialog(null);
      void refresh();
    },
    retry: false,
  });
  const tags = catalog.data?.models ?? [];
  const loaded = new Map(running.data?.models.map((m) => [m.name, m]));
  const installedNames = new Set(tags.map((m) => m.name));
  const models: LocalModel[] = [...tags, ...Array.from(loaded.values()).filter((m) => !installedNames.has(m.name))];
  const installed = installedNames.has(model);
  return (
    <section className="space-y-4" aria-label="Ollama models">
      <form className="flex flex-wrap items-end gap-2" onSubmit={(e) => {
        e.preventDefault();
        if (pull.isPending || !tag.trim()) return;
        setMessage('');
        setProgress(null);
        pull.mutate(tag.trim());
      }}>
        <label className="min-w-0 flex-1">Model to pull
          <Input placeholder="qwen3:4b" required maxLength={256} disabled={pull.isPending}
            value={tag} onChange={(e) => setTag(e.target.value)} />
        </label>
        <Button type="submit" loading={pull.isPending} disabled={!tag.trim()}>Pull model</Button>
      </form>
      {pull.isPending && (
        <div className="space-y-2">
          <PullStatus model={pull.variables} progress={progress ?? { status: 'Connecting…' }} />
          <Button variant="ghost" size="sm" onClick={() => controller.current?.abort()}>Run in background</Button>
        </div>
      )}
      {jobs.error && <p role="alert">Could not refresh background pulls.</p>}
      {!!jobs.data?.pulls.length && !pull.isPending && <h4 className="font-medium">Recent pulls</h4>}
      {jobs.data?.pulls.map((job) => (
        job.model === pull.variables && pull.isPending ? null :
          <PullStatus key={job.model} {...job} />
      ))}
      {message && !jobs.data?.pulls.some((job) => job.progress.error === message) && (
        <p role="status">{message}</p>
      )}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-semibold">Installed {catalog.data ? tags.length : '—'} · Running {running.data ? loaded.size : '—'}</h3>
        <Button size="sm" variant="secondary" onClick={() => void refresh()}>Refresh</Button>
      </div>
      {latest?.profile.gpu_kind === 'cpu' && <p>CPU inference can be slow. Prefer small or quantized models.</p>}
      <p className="text-xs text-muted-text">Fit estimates compare model file size with total memory. Context, runtime and other workloads need extra space.</p>
      {catalog.isPending && <p>Loading catalog…</p>}
      {catalog.error && <p role="alert">Could not refresh installed models. Check Ollama and try again.</p>}
      {running.error && <p role="alert">Running models unavailable.</p>}
      {catalog.isSuccess && !models.length && <p>No models installed. Pull a model above to get started.</p>}
      {models.map((m) => {
        const active = loaded.get(m.name);
        const local = installedNames.has(m.name);
        const actions: Action[] = ['Details'];
        if (local && !catalog.error) actions.push('Create provider + combo');
        if (active) actions.push('Unload');
        if (local && !catalog.error) actions.push('Delete');
        return (
          <article key={m.name} className="space-y-2 rounded-lg border border-divider p-3">
            <h4 className="break-all font-semibold">{m.name} {active && '· Running'}</h4>
            <p className="text-xs text-muted-text">
              {[size(m.size), m.details?.parameter_size, m.details?.quantization_level,
                active?.size_vram ? size(active.size_vram) + ' in VRAM' : null,
                local && memoryFit(m.size, latest)].filter(Boolean).join(' · ')}
            </p>
            <div className="flex flex-wrap gap-2">
              {actions.map((action) => (
                <Button key={action} size="sm" variant={action === 'Delete' ? 'ghost' : 'secondary'}
                  disabled={pull.isPending && action !== 'Details'}
                  onClick={() => { change.reset(); setMessage(''); setDialog({ model: m.name, action }); }}>
                  {action}
                </Button>
              ))}
            </div>
          </article>
        );
      })}
      <Dialog open={!!dialog} onOpenChange={(open) => { if (!open && !change.isPending) setDialog(null); }}
        title={action ?? 'Model'} description={name + ' · ' + model}>
        {action === 'Delete' ? (
          <div className="space-y-3">
            <p>Delete {model} from {name}? This removes the local model. Any routes using it may fail until it is pulled again.</p>
            <Button variant="danger" disabled={!installed || !!catalog.error} loading={change.isPending}
              onClick={() => change.mutate('delete')}>Delete model</Button>
          </div>
        ) : info.error ? <p role="alert">{info.error.message}</p>
          : !info.data ? <p>Loading details…</p>
          : action === 'Unload' ? (
            <div className="space-y-3">
              <p>Release the memory used by {model}? Its files will stay on {name}.</p>
              <Button loading={change.isPending} onClick={() => change.mutate('unload')}>Unload model</Button>
            </div>
          ) : action === 'Create provider + combo' ? (
            installed && !catalog.error ? <RouteForm {...{ name, draft, update, model }} info={info.data}
              done={(id) => { setDialog(null); setMessage('Added ' + id + ' to the draft. Review and apply to activate it.'); }} />
              : <p>Refresh the catalog to verify this model.</p>
          ) : (
            <div className="space-y-3">
              <p>{info.data.capabilities?.join(' · ')}</p>
              <pre className="whitespace-pre-wrap break-all text-xs">{JSON.stringify(info.data, null, 2)}</pre>
            </div>
          )}
        {change.error && <p role="alert">{change.error.message}</p>}
      </Dialog>
    </section>
  );
}
