import { useId, type ComponentProps, type ReactNode } from 'react';
import { cn } from '../lib/cn';

const control =
  'block w-full rounded-lg border border-slate-300 bg-white px-3 text-sm text-slate-900 dark:border-slate-600 dark:bg-slate-900 dark:text-slate-100 focus-visible:outline-2 focus-visible:outline-blue-500 disabled:opacity-50 aria-invalid:border-red-500 dark:aria-invalid:border-red-400';

export function Input({ className, ...props }: ComponentProps<'input'>) {
  return <input {...props} className={cn(control, 'h-9', className)} />;
}

export function Textarea({ className, ...props }: ComponentProps<'textarea'>) {
  return <textarea {...props} className={cn(control, 'min-h-24 py-2', className)} />;
}

export function Select({ className, ...props }: ComponentProps<'select'>) {
  return <select {...props} className={cn(control, 'h-9', className)} />;
}

interface FieldProps {
  label: ReactNode;
  hint?: string;
  error?: string;
  children: (attrs: {
    id: string;
    'aria-invalid': boolean;
    'aria-describedby'?: string;
  }) => ReactNode;
}

export function Field({ label, hint, error, children }: FieldProps) {
  const id = useId();
  const description = error || hint;
  const descriptionId = description ? id + '-description' : undefined;
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="block text-sm font-medium">
        {label}
      </label>
      {children({ id, 'aria-invalid': !!error, 'aria-describedby': descriptionId })}
      {description && (
        <p
          id={descriptionId}
          role={error ? 'alert' : undefined}
          className={cn(
            'text-xs',
            error ? 'text-red-600 dark:text-red-400' : 'text-slate-500 dark:text-slate-400',
          )}
        >
          {description}
        </p>
      )}
    </div>
  );
}
