import type { ComponentProps, ReactNode } from 'react';
import { Badge } from '../../components/Badges';
import { cn } from '../lib/cn';
import { Button } from './Button';

const tones = {
  healthy: 'emerald',
  degraded: 'amber',
  cooldown: 'amber',
  unhealthy: 'red',
  disabled: 'neutral',
  unknown: 'neutral',
} as const;

export function StatusBadge({
  status,
  children,
}: {
  status: keyof typeof tones;
  children?: ReactNode;
}) {
  return <Badge tone={tones[status]}>{children ?? status}</Badge>;
}

export function Skeleton({ className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      aria-hidden
      {...props}
      className={cn(
        'h-4 rounded bg-slate-200 dark:bg-slate-800 motion-safe:animate-pulse',
        className,
      )}
    />
  );
}

export function EmptyState({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="space-y-2 p-8 text-center text-sm">
      <p className="font-medium">{title}</p>
      {children}
    </div>
  );
}

export function ErrorState({ message, onRetry }: { message: string; onRetry?: () => void }) {
  return (
    <div
      role="alert"
      className="space-y-2 rounded-lg bg-red-50 p-4 text-sm text-red-800 dark:bg-red-950/40 dark:text-red-300"
    >
      <p>{message}</p>
      {onRetry && (
        <Button variant="secondary" size="sm" onClick={onRetry}>
          Retry
        </Button>
      )}
    </div>
  );
}
