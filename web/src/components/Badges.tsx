import React from 'react';

export function Badge({
  children,
  tone = 'neutral',
  className = '',
}: {
  children: React.ReactNode;
  tone?: 'neutral' | 'blue' | 'emerald' | 'amber' | 'red' | 'purple' | 'cyan';
  className?: string;
}) {
  const tones: Record<string, string> = {
    neutral:
      'bg-slate-100 text-slate-700 border-slate-200 dark:bg-slate-800 dark:text-slate-300 dark:border-slate-700',
    blue: 'bg-blue-50 text-[#1155CB] border-blue-200 dark:bg-blue-950/60 dark:text-blue-300 dark:border-blue-800/70',
    emerald:
      'bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-950/60 dark:text-emerald-300 dark:border-emerald-800/70',
    amber:
      'bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-950/60 dark:text-amber-300 dark:border-amber-800/70',
    red: 'bg-red-50 text-red-700 border-red-200 dark:bg-red-950/60 dark:text-red-300 dark:border-red-800/70',
    purple:
      'bg-purple-50 text-purple-700 border-purple-200 dark:bg-purple-950/60 dark:text-purple-300 dark:border-purple-800/70',
    cyan: 'bg-cyan-50 text-cyan-700 border-cyan-200 dark:bg-cyan-950/60 dark:text-cyan-300 dark:border-cyan-800/70',
  };
  return (
    <span
      className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium border whitespace-nowrap ${tones[tone]} ${className}`}
    >
      {children}
    </span>
  );
}

export function StatusCodeBadge({ code }: { code: number }) {
  const tone = code >= 500 ? 'red' : code >= 400 ? 'amber' : 'emerald';
  return <Badge tone={tone}>{code}</Badge>;
}

export function FormatBadge({ format }: { format: string }) {
  const map: Record<string, 'emerald' | 'amber' | 'blue' | 'purple' | 'cyan'> = {
    openai: 'emerald',
    responses: 'blue',
    anthropic: 'amber',
    gemini: 'blue',
    gemini_cli: 'blue',
    jev: 'cyan',
    cloudflare_clef: 'amber',
    decision: 'purple',
    openai_embeddings: 'purple',
    jev_systemone: 'cyan',
  };
  return <Badge tone={map[format] || 'neutral'}>{format}</Badge>;
}

export function StrategyBadge({ strategy }: { strategy: string }) {
  const map: Record<string, 'blue' | 'purple' | 'cyan' | 'amber'> = {
    priority: 'blue',
    round_robin: 'cyan',
    weighted: 'purple',
    weight: 'purple',
    random: 'amber',
  };
  return <Badge tone={map[strategy] || 'neutral'}>{strategy}</Badge>;
}
