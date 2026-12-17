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
            'fixed z-50 flex flex-col bg-white text-slate-900 shadow-xl dark:bg-gray-900 dark:text-slate-100',
            drawer
              ? 'inset-y-0 right-0 w-full max-w-xl'
              : 'left-1/2 top-1/2 max-h-[90dvh] w-[calc(100%-2rem)] max-w-lg -translate-x-1/2 -translate-y-1/2 rounded-xl',
            className,
          )}
        >
          <header className="flex items-start justify-between gap-4 border-b border-slate-200 p-5 dark:border-slate-800">
            <div>
              <Radix.Title className="font-semibold">{title}</Radix.Title>
              {description && (
                <Radix.Description className="text-sm text-slate-500 dark:text-slate-400">
                  {description}
                </Radix.Description>
              )}
            </div>
            <Radix.Close asChild>
              <Button variant="ghost" size="icon" aria-label="Close">
                <X className="size-4" />
              </Button>
            </Radix.Close>
          </header>
          <div className="flex-1 overflow-y-auto p-5">{children}</div>
          {footer && (
            <footer className="flex justify-end gap-2 border-t border-slate-200 p-4 dark:border-slate-800">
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
