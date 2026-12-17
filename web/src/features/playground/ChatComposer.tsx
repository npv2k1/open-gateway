import { ImagePlus, Mic, Send, X } from 'lucide-react';
import { Button, Textarea } from '../../shared/ui';

interface Props {
  input: string;
  setInput: (value: string) => void;
  model: string;
  sending: boolean;
  image: string | null;
  audio: string | undefined;
  onImage: (file: File | null) => void;
  onAudio: (file: File | null) => void;
  onSend: () => void;
  blockedReason?: string;
  allowAudio: boolean;
}

export function ChatComposer({
  input,
  setInput,
  model,
  sending,
  image,
  audio,
  onImage,
  onAudio,
  onSend,
  blockedReason,
  allowAudio,
}: Props) {
  const ready = !sending && !blockedReason && !!(input.trim() || image || audio);
  return (
    <div className="space-y-2 border-t border-slate-200 p-3 dark:border-slate-800">
      {(image || audio) && (
        <div className="flex flex-wrap items-center gap-2 text-xs">
          {image && (
            <>
              <img src={image} alt="Attached image" className="size-10 rounded object-cover" />
              <Button
                variant="ghost"
                size="icon"
                aria-label="Remove image"
                onClick={() => onImage(null)}
              >
                <X className="size-4" />
              </Button>
            </>
          )}
          {audio && (
            <>
              <span className="max-w-48 truncate">{audio}</span>
              <Button
                variant="ghost"
                size="icon"
                aria-label="Remove audio"
                onClick={() => onAudio(null)}
              >
                <X className="size-4" />
              </Button>
            </>
          )}
        </div>
      )}
      <Textarea
        rows={2}
        value={input}
        onChange={(e) => setInput(e.target.value)}
        aria-label="Message"
        aria-describedby="chat-hint"
        placeholder={'Message ' + (model || 'selected target') + '…'}
        className="min-h-16 max-h-60 resize-y"
        onKeyDown={(e) => {
          if (
            e.key !== 'Enter' ||
            e.shiftKey ||
            e.nativeEvent.isComposing ||
            e.nativeEvent.keyCode === 229
          )
            return;
          e.preventDefault();
          if (ready) onSend();
        }}
      />
      <div className="flex flex-wrap items-center gap-2">
        {(['image', 'audio'] as const).map((kind) => {
          if (kind === 'audio' && !allowAudio) return null;
          const Icon = kind === 'image' ? ImagePlus : Mic;
          return (
            <label
              key={kind}
              title={'Attach ' + kind}
              className="cursor-pointer rounded-lg border border-slate-300 p-2 focus-within:ring-2 focus-within:ring-blue-500 dark:border-slate-600"
            >
              <Icon className="size-4" />
              <input
                type="file"
                accept={kind + '/*'}
                className="sr-only"
                aria-label={'Attach ' + kind}
                onChange={(e) => {
                  const file = e.currentTarget.files?.[0];
                  if (file) (kind === 'image' ? onImage : onAudio)(file);
                  e.currentTarget.value = '';
                }}
              />
            </label>
          );
        })}
        <span
          id="chat-hint"
          className="order-last w-full text-xs text-slate-500 dark:text-slate-400 sm:order-none sm:w-auto sm:flex-1"
          role="status"
        >
          {blockedReason || 'Enter to send · Shift+Enter for a new line'}
        </span>
        <Button loading={sending} disabled={!ready} onClick={onSend} className="ml-auto">
          {!sending && <Send className="size-4" />}
          {sending ? 'Sending…' : 'Send'}
        </Button>
      </div>
    </div>
  );
}
