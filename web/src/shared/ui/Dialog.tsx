import type { ReactNode } from 'react';
import * as Radix from '@radix-ui/react-dialog';
import { X } from 'lucide-react';
import { cn } from '../lib/cn';
import { Button } from './Button';

interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  children: ReactNode;
  footer?: ReactNode;
  className?: string;
}

function Panel({
  open,
  onOpenChange,
  title,
  description,
  children,
  footer,
  className,
  drawer,
}: DialogProps & { drawer?: boolean }) {
  return (
    <Radix.Root open={open} onOpenChange={onOpenChange}>
      <Radix.Portal>
        <Radix.Overlay className="fixed inset-0 z-50 bg-slate-950/50 backdrop-blur-sm" />
        <Radix.Content
          {...(!description && { 'aria-describedby': undefined })}
          className={cn(
            'fixed z-50 flex flex-col bg-panel text-panel-text shadow-xl',
            drawer
              ? 'inset-y-0 right-0 w-full max-w-xl'
              : 'left-1/2 top-1/2 max-h-[90dvh] w-[calc(100%-2rem)] max-w-lg -translate-x-1/2 -translate-y-1/2 rounded-xl',
            className,
          )}
        >
          <header className="flex items-start justify-between gap-4 border-b border-divider p-4 sm:p-5">
            <div className="min-w-0 break-words">
              <Radix.Title className="font-semibold">{title}</Radix.Title>
              {description && (
                <Radix.Description className="text-sm text-muted-text">
                  {description}
                </Radix.Description>
              )}
            </div>
            <Radix.Close asChild>
              <Button variant="ghost" size="icon" className="shrink-0" aria-label="Close">
                <X className="size-4" />
              </Button>
            </Radix.Close>
          </header>
          <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-4 sm:p-5">
            {children}
          </div>
          {footer && (
            <footer className="flex flex-wrap justify-end gap-2 border-t border-divider p-3 sm:p-4">
              {footer}
            </footer>
          )}
        </Radix.Content>
      </Radix.Portal>
    </Radix.Root>
  );
}

export function Dialog(props: DialogProps) {
  return <Panel {...props} />;
}

export function Drawer(props: DialogProps) {
  return <Panel {...props} drawer />;
}
