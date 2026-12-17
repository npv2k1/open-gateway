import { Badge } from '../../components/Badges';

export type EmbeddingResult = {
  ok: boolean;
  status: number;
  provider: string | null;
  model: string | null;
  latencyMs: number;
  vectors: number[][];
  raw: string;
};

export function EmbeddingsPanel({
  basePath,
  effectiveModel,
  embedLines,
  setEmbedLines,
  embedDims,
  setEmbedDims,
  embedResult,
  sending,
  runEmbeddingsTest,
}: {
  basePath: string;
  effectiveModel: string;
  embedLines: string;
  setEmbedLines: (v: string) => void;
  embedDims: string;
  setEmbedDims: (v: string) => void;
  embedResult: EmbeddingResult | null;
  sending: boolean;
  runEmbeddingsTest: () => void;
}) {
  const invalid =
    !!embedDims && (!Number.isSafeInteger(Number(embedDims)) || Number(embedDims) < 1);
  return (
    <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
      <div className="flex items-center justify-between">
        <span className="font-semibold">
          POST {basePath}/embeddings — Batch Vectors &amp; Dimensions
        </span>
        {effectiveModel && <Badge tone="blue">{effectiveModel}</Badge>}
      </div>
      <textarea
        rows={4}
        aria-label="Embedding inputs"
        value={embedLines}
        onChange={(e) => setEmbedLines(e.target.value)}
        placeholder="One text input per line…"
        className="w-full px-3 py-2 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
      />
      <div className="flex flex-wrap items-center gap-3">
        <input
          type="number"
          aria-label="Embedding dimensions"
          min={1}
          step={1}
          aria-invalid={invalid}
          value={embedDims}
          onChange={(e) => setEmbedDims(e.target.value)}
          placeholder="Optional dimensions (e.g. 512)"
          className="w-56 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        />
        <button
          type="button"
          onClick={runEmbeddingsTest}
          disabled={sending || !effectiveModel || !embedLines.trim() || invalid}
          className="px-4 py-1.5 rounded-lg bg-[#1155CB] text-white font-medium disabled:opacity-50"
        >
          {sending ? 'Embedding…' : 'Generate Embeddings'}
        </button>
      </div>
      {invalid && (
        <p role="alert" className="text-red-600 dark:text-red-400">
          Use a positive whole number for dimensions, or leave it blank.
        </p>
      )}
      {embedResult && (
        <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-700 space-y-2">
          <div className="flex items-center gap-2 flex-wrap">
            <Badge tone={embedResult.ok ? 'emerald' : 'red'}>HTTP {embedResult.status}</Badge>
            {embedResult.provider && (
              <Badge tone="blue">
                {embedResult.provider}/{embedResult.model}
              </Badge>
            )}
            <Badge tone="neutral">{embedResult.vectors.length} vector(s)</Badge>
            {embedResult.vectors[0] && (
              <Badge tone="purple">{embedResult.vectors[0].length} dims</Badge>
            )}
            <Badge tone="neutral">{embedResult.latencyMs.toFixed(0)} ms</Badge>
          </div>
          {embedResult.vectors.length >= 2 &&
            embedResult.vectors[0].length === embedResult.vectors[1].length && (
              <div className="text-[11px] text-slate-500">
                Cosine similarity (line 1 vs line 2):{' '}
                <span className="font-mono font-semibold text-slate-800 dark:text-slate-200">
                  {cosineSim(embedResult.vectors[0], embedResult.vectors[1]).toFixed(4)}
                </span>
              </div>
            )}
          <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-56">
            {embedResult.raw.slice(0, 4000)}
          </pre>
        </div>
      )}
    </div>
  );
}

function cosineSim(a: number[], b: number[]): number {
  let dot = 0;
  let na = 0;
  let nb = 0;
  for (let i = 0; i < a.length; i++) {
    dot += a[i] * b[i];
    na += a[i] * a[i];
    nb += b[i] * b[i];
  }
  const denom = Math.sqrt(na) * Math.sqrt(nb);
  return denom > 0 ? dot / denom : 0;
}
