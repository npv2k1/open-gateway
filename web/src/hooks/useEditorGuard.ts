import { useLayoutEffect, useRef } from 'react';
import equal from 'fast-deep-equal';

const leaveEvent = 'open-gateway:before-navigate';

export function allowNavigation() {
  return window.dispatchEvent(new Event(leaveEvent, { cancelable: true }));
}

// Keep the opening values in memory only. Form setters replace changed objects.
export function useEditorGuard(open: boolean, fields: object, busy = false) {
  const initial = useRef<object | null>(null);
  const canDiscard = () =>
    !busy &&
    (equal(initial.current, fields) || window.confirm('Discard unsaved changes in this editor?'));

  useLayoutEffect(() => {
    if (!open) {
      initial.current = null;
      return;
    }
    initial.current ??= fields;
    if (!busy && equal(initial.current, fields)) return;

    const beforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = '';
    };
    const beforeNavigate = (event: Event) => {
      if (!canDiscard()) event.preventDefault();
    };
    window.addEventListener('beforeunload', beforeUnload);
    window.addEventListener(leaveEvent, beforeNavigate);
    return () => {
      window.removeEventListener('beforeunload', beforeUnload);
      window.removeEventListener(leaveEvent, beforeNavigate);
    };
  });
  return canDiscard;
}
