#!/usr/bin/env bun
/**
 * Offline Rerank quality evaluation script (NDCG@10 & MRR).
 *
 * Compares no-rerank baseline against configured Open Gateway rerank combos
 * (e.g., decision binary/graded/per_document/batch vs. Jina reranker) and
 * writes a Markdown report table.
 *
 * Usage:
 *   bun scripts/eval-rerank.ts \
 *     --base-url http://127.0.0.1:8080/rerank/v1 \
 *     --api-key "$OPEN_GATEWAY_KEY" \
 *     --combos decision-binary,decision-graded,jina \
 *     --dataset scripts/eval-rerank-sample.jsonl \
 *     --out docs/eval-rerank-decision.md
 */

import { readFileSync, writeFileSync } from 'node:fs';

interface LabeledDoc {
  id: string;
  text: string;
  relevance: number; // >= 0 (e.g. 0 = irrelevant, 1 = weak, 2 = partial, 3 = exact)
}

interface QuerySample {
  id: string;
  query: string;
  documents: LabeledDoc[];
}

interface RankedMetric {
  ndcg: number;
  mrr: number;
}

interface EvalRow {
  name: string;
  queries: number;
  ndcgAt10: number;
  mrr: number;
  p50LatencyMs: number;
  avgDecisionCalls: number;
  totalTokens: number;
}

function parseArgs(argv: string[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      out.help = '1';
      continue;
    }
    if (arg.startsWith('--') && i + 1 < argv.length) {
      out[arg.slice(2)] = argv[++i];
    }
  }
  return out;
}

function dcgAtK(relevances: number[], k: number): number {
  let dcg = 0;
  for (let i = 0; i < Math.min(relevances.length, k); i++) {
    const gain = Math.pow(2, relevances[i]) - 1;
    dcg += gain / Math.log2(i + 2);
  }
  return dcg;
}

function computeQueryMetrics(orderedIndices: number[], docs: LabeledDoc[], k = 10): RankedMetric {
  const rankedRels = orderedIndices.map((idx) => docs[idx]?.relevance ?? 0);
  const idealRels = [...docs].map((d) => d.relevance).sort((a, b) => b - a);
  const idcg = dcgAtK(idealRels, k);
  const ndcg = idcg > 0 ? dcgAtK(rankedRels, k) / idcg : 0;

  let mrr = 0;
  for (let i = 0; i < orderedIndices.length; i++) {
    if ((docs[orderedIndices[i]]?.relevance ?? 0) > 0) {
      mrr = 1 / (i + 1);
      break;
    }
  }
  return { ndcg, mrr };
}

function percentile(values: number[], p: number): number {
  if (values.length === 0) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.floor((sorted.length - 1) * p));
  return sorted[idx];
}

async function evaluateCombo(
  combo: string,
  samples: QuerySample[],
  baseUrl: string,
  apiKey: string,
  k: number,
): Promise<EvalRow> {
  const latencies: number[] = [];
  let sumNdcg = 0;
  let sumMrr = 0;
  let sumDecisionCalls = 0;
  let totalTokens = 0;

  const url = `${baseUrl.replace(/\/+$/, '')}/rerank`;

  for (const sample of samples) {
    const t0 = performance.now();
    const res = await fetch(url, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        ...(apiKey ? { Authorization: `Bearer ${apiKey}` } : {}),
      },
      body: JSON.stringify({
        model: combo,
        query: sample.query,
        documents: sample.documents.map((d) => d.text),
      }),
    });
    const elapsed = performance.now() - t0;
    latencies.push(elapsed);

    if (!res.ok) {
      const bodyTxt = await res.text();
      throw new Error(`Combo '${combo}' failed on query '${sample.id}' (${res.status}): ${bodyTxt}`);
    }

    const headerCalls = Number(res.headers.get('x-open-gateway-decision-calls') || '0');
    if (Number.isFinite(headerCalls)) {
      sumDecisionCalls += headerCalls;
    }

    const data = (await res.json()) as {
      results?: { index: number; relevance_score: number }[];
      usage?: { total_tokens?: number };
    };
    totalTokens += data.usage?.total_tokens ?? 0;

    const ordered = (data.results ?? []).map((r) => r.index);
    const { ndcg, mrr } = computeQueryMetrics(ordered, sample.documents, k);
    sumNdcg += ndcg;
    sumMrr += mrr;
  }

  const n = Math.max(1, samples.length);
  return {
    name: combo,
    queries: samples.length,
    ndcgAt10: sumNdcg / n,
    mrr: sumMrr / n,
    p50LatencyMs: percentile(latencies, 0.5),
    avgDecisionCalls: sumDecisionCalls / n,
    totalTokens,
  };
}

function evaluateBaseline(samples: QuerySample[], k: number): EvalRow {
  let sumNdcg = 0;
  let sumMrr = 0;
  for (const sample of samples) {
    const identityOrder = sample.documents.map((_, i) => i);
    const { ndcg, mrr } = computeQueryMetrics(identityOrder, sample.documents, k);
    sumNdcg += ndcg;
    sumMrr += mrr;
  }
  const n = Math.max(1, samples.length);
  return {
    name: 'baseline (no rerank)',
    queries: samples.length,
    ndcgAt10: sumNdcg / n,
    mrr: sumMrr / n,
    p50LatencyMs: 0,
    avgDecisionCalls: 0,
    totalTokens: 0,
  };
}

function renderMarkdown(rows: EvalRow[], datasetPath: string): string {
  const lines = [
    '# Decision Rerank Quality Evaluation',
    '',
    `- Generated: ${new Date().toISOString()}`,
    `- Dataset: \`${datasetPath}\``,
    '',
    '| Combo | Queries | NDCG@10 | MRR | p50 Latency (ms) | Avg Decision Calls | Total Tokens |',
    '| --- | ---: | ---: | ---: | ---: | ---: | ---: |',
  ];
  for (const r of rows) {
    lines.push(
      `| ${r.name} | ${r.queries} | ${r.ndcgAt10.toFixed(4)} | ${r.mrr.toFixed(4)} | ${r.p50LatencyMs.toFixed(1)} | ${r.avgDecisionCalls.toFixed(1)} | ${r.totalTokens} |`,
    );
  }
  lines.push('');
  return lines.join('\n');
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log(
      'Usage: bun scripts/eval-rerank.ts --base-url <url> --api-key <key> --combos c1,c2 [--dataset path] [--out path]',
    );
    return;
  }

  const datasetPath = args.dataset || 'scripts/eval-rerank-sample.jsonl';
  const baseUrl = args['base-url'] || 'http://127.0.0.1:8080/rerank/v1';
  const apiKey = args['api-key'] || process.env.OPEN_GATEWAY_API_KEY || '';
  const combos = (args.combos || 'decision-rerank')
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
  const k = Math.max(1, Number(args['top-k'] || '10') || 10);
  const outPath = args.out || 'docs/eval-rerank-decision.md';

  const rawLines = readFileSync(datasetPath, 'utf8')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);
  const samples: QuerySample[] = rawLines.map((line) => JSON.parse(line) as QuerySample);

  const rows: EvalRow[] = [evaluateBaseline(samples, k)];
  for (const combo of combos) {
    rows.push(await evaluateCombo(combo, samples, baseUrl, apiKey, k));
  }

  const md = renderMarkdown(rows, datasetPath);
  writeFileSync(outPath, md, 'utf8');
  console.log(md);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
