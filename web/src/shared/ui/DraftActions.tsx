import { useState, type ReactNode } from 'react';
import { Trash2 } from 'lucide-react';
import { Button } from './Button';
import { Dialog } from './Dialog';

export function DraftActions({
  error,
  onCancel,
  onSave,
  children,
}: {
  error: string | null;
  onCancel: () => void;
  onSave: () => void;
  children?: ReactNode;
}) {
  return (
    <div className="w-full space-y-2">
      {error && (
        <p role="alert" className="text-sm break-words text-red-600 dark:text-red-400">
          {error}
        </p>
      )}
      <div className="flex flex-wrap justify-end items-center gap-2">
        {children}
        <Button size="sm" variant="secondary" onClick={onCancel}>
          Cancel
        </Button>
        <Button size="sm" onClick={onSave}>
          Save to draft
        </Button>
      </div>
    </div>
  );
}

export function RemoveFromDraft({
  label,
  onRemove,
  warning,
}: {
  label: string;
  onRemove: () => void;
  warning?: string;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button
        size="icon"
        variant="ghost"
        aria-label={'Remove ' + label}
        title={'Remove ' + label}
        className="size-8 text-red-600 dark:text-red-400"
        onClick={() => setOpen(true)}
      >
        <Trash2 className="size-4" />
      </Button>
      <Dialog
        open={open}
        onOpenChange={setOpen}
        title={'Remove ' + label + '?'}
        description="The running gateway will keep its current configuration until you review and apply this draft."
        footer={
          <>
            <Button variant="secondary" onClick={() => setOpen(false)}>
              Cancel
            </Button>
            <Button
              variant="danger"
              onClick={() => {
                setOpen(false);
                onRemove();
              }}
            >
              Remove from draft
            </Button>
          </>
        }
      >
        <p className="text-sm break-words">
          {warning || 'Check any references to this item before applying the draft.'}
        </p>
      </Dialog>
    </>
  );
}
