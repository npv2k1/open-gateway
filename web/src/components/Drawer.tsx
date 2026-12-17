import { lazy, Suspense, type ReactNode } from 'react';

const Dialog = lazy(() => import('../shared/ui/Dialog').then((m) => ({ default: m.Dialog })));
const SharedDrawer = lazy(() => import('../shared/ui/Dialog').then((m) => ({ default: m.Drawer })));

interface PanelProps {
  open: boolean;
  title: string;
  onClose: () => void;
  footer?: ReactNode;
  children: ReactNode;
}

// Preserve the existing callers' close-only API while sharing the accessible primitives.
export function Drawer({
  onClose,
  subtitle,
  width,
  ...props
}: PanelProps & { subtitle?: string; width?: string }) {
  if (!props.open) return null;
  return (
    <Suspense fallback={null}>
      <SharedDrawer
        {...props}
        description={subtitle}
        className={width}
        onOpenChange={(open) => {
          if (!open) onClose();
        }}
      />
    </Suspense>
  );
}

export function Modal({ onClose, ...props }: PanelProps) {
  if (!props.open) return null;
  return (
    <Suspense fallback={null}>
      <Dialog
        {...props}
        onOpenChange={(open) => {
          if (!open) onClose();
        }}
      />
    </Suspense>
  );
}
