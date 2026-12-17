import { useLayoutEffect, useRef, useState } from 'react';
import equal from 'fast-deep-equal';
import { Button } from '../shared/ui/Button';
import { Dialog } from '../shared/ui/Dialog';
import { leaveEvent } from '../lib/router';

type Action = () => void;

// Keep the opening values in memory only. Form setters replace changed objects.
export function useEditorGuard(open: boolean, fields: object, busy = false) {
  const initial = useRef<object | null>(null);
  const [pending, setPending] = useState<Action | null>(null);
  const requestClose = (action: Action) => {
    if (busy || pending) return;
    if (equal(initial.current, fields)) action();
    else setPending(() => action);
  };

  useLayoutEffect(() => {
    if (!open) {
      initial.current = null;
      if (pending) setPending(null);
      return;
    }
    initial.current ??= fields;
    if (!busy && equal(initial.current, fields)) return;

    const beforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = '';
    };
    const beforeNavigate = (event: Event) => {
      event.preventDefault();
      requestClose((event as CustomEvent<Action>).detail);
    };
    window.addEventListener('beforeunload', beforeUnload);
    window.addEventListener(leaveEvent, beforeNavigate);
    return () => {
      window.removeEventListener('beforeunload', beforeUnload);
      window.removeEventListener(leaveEvent, beforeNavigate);
    };
  });

  const keepEditing = () => setPending(null);
  const discardDialog = open && pending && (
    <Dialog
      open
      onOpenChange={keepEditing}
      title="Discard unsaved changes?"
      footer={
        <>
          <Button variant="secondary" onClick={keepEditing}>
            Keep editing
          </Button>
          <Button
            variant="danger"
            disabled={busy}
            onClick={() => {
              setPending(null);
              pending();
            }}
          >
            Discard
          </Button>
        </>
      }
    >
      <p className="text-sm">Changes in this editor will be lost.</p>
    </Dialog>
  );
  return { requestClose, discardDialog };
}
