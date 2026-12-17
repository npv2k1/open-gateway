import { useEditorGuard } from '../../hooks/useEditorGuard';
import { useForm } from 'react-hook-form';
import { zodResolver } from '@hookform/resolvers/zod';
import { z } from 'zod';
import { Button, Dialog, Field, Input, Textarea } from '../../shared/ui';
import { parseBulkKeys } from '../../lib/parseBulkKeys';

export const poolSchema = z.object({
  name: z.string().trim().min(1, 'Pool name is required.'),
  keys: z
    .string()
    .transform((text) => parseBulkKeys(text))
    .refine((keys) => keys.length > 0, 'Enter at least one API key.'),
});

export function CreatePoolDialog({
  open,
  onOpenChange,
  onCreate,
}: {
  open: boolean;
  onOpenChange: (value: boolean) => void;
  onCreate: (pool: z.output<typeof poolSchema>) => boolean;
}) {
  const {
    register,
    watch,
    handleSubmit,
    reset,
    setError,
    formState: { errors },
  } = useForm({
    resolver: zodResolver(poolSchema),
    defaultValues: { name: '', keys: '' },
  });
  const count = parseBulkKeys(watch('keys')).length;
  const { requestClose, discardDialog } = useEditorGuard(open, watch());
  const cancel = () => requestClose(close);
  function close() {
    reset();
    onOpenChange(false);
  }
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => (next ? onOpenChange(true) : cancel())}
      title="Add API Key Pool"
      footer={
        <>
          <Button variant="secondary" onClick={cancel}>
            Cancel
          </Button>
          <Button form="create-key-pool" type="submit">
            Create Pool ({count})
          </Button>
        </>
      }
    >
      {discardDialog}
      <form
        id="create-key-pool"
        className="space-y-3"
        onSubmit={handleSubmit((pool) => {
          if (onCreate(pool)) close();
          else setError('name', { message: 'A pool with this name already exists.' });
        })}
      >
        <Field label="Pool Name" error={errors.name?.message}>
          {(attrs) => <Input {...attrs} {...register('name')} placeholder="openai_pool" />}
        </Field>
        <Field
          label="API Keys"
          hint="One per line, optionally key,weight"
          error={errors.keys?.message}
        >
          {(attrs) => (
            <Textarea
              {...attrs}
              {...register('keys')}
              rows={5}
              spellCheck={false}
              autoComplete="off"
            />
          )}
        </Field>
      </form>
    </Dialog>
  );
}
