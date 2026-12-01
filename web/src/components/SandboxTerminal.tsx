import { useEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { sandboxFetch } from '../lib/sandboxes';

export default function SandboxTerminal({ id, onClosed }: { id: string; onClosed: (id: string) => void }) {
  const notifyClosed = useRef(onClosed);
  notifyClosed.current = onClosed;
  const host = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [message, setMessage] = useState('');
  useEffect(() => {
    if (!open || !host.current) return;
    const controller = new AbortController();
    const term = new Terminal({ cursorBlink: true, fontSize: 13, scrollback: 2000, theme: { background: '#101725' } });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host.current);
    fit.fit();
    let terminal = '';
    let pending = Promise.resolve();
    const path = '/' + encodeURIComponent(id) + '/terminals';
    const fail = (e: unknown) => {
      if (controller.signal.aborted) return;
      if (e instanceof Error && e.message === 'sandbox_closed') notifyClosed.current(id);
      setMessage(e instanceof Error ? e.message : 'Terminal connection failed');
      setOpen(false);
      controller.abort();
    };
    const send = (event: object) => {
      if (!terminal || controller.signal.aborted) return;
      const endpoint = path + '/' + terminal;
      pending = pending.then(async () => {
        if (!controller.signal.aborted) await sandboxFetch(endpoint, {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(event), signal: controller.signal,
        });
      }).catch(fail);
    };
    const onData = term.onData(data => {
      const chars = Array.from(data);
      for (let i = 0; i < chars.length; i += 1500)
        send({ type: 'input', data: chars.slice(i, i + 1500).join('') });
    });
    const onResize = term.onResize(({ rows, cols }) => send({ type: 'resize', rows, cols }));
    const observer = new ResizeObserver(() => fit.fit());
    observer.observe(host.current);
    const start = async () => {
      const response = await sandboxFetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ rows: term.rows, cols: term.cols }), signal: controller.signal });
      if (!response.body) throw new Error('Terminal stream unavailable');
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = '';
      let finished = false;
      try {
        while (!controller.signal.aborted) {
          const { done, value } = await reader.read();
          if (done) break;
          buffer += value;
          let end: number;
          while ((end = buffer.indexOf('\n')) !== -1) {
            const frame = JSON.parse(buffer.slice(0, end));
            buffer = buffer.slice(end + 1);
            if (frame.terminal) {
              terminal = frame.terminal;
              setMessage('Connected');
              term.focus();
              send({ type: 'resize', rows: term.rows, cols: term.cols });
            } else if (frame.data) {
              const bytes = Uint8Array.from(atob(frame.data), c => c.charCodeAt(0));
              await new Promise<void>(resolve => term.write(bytes, resolve));
            } else if (frame.body) {
              finished = true;
              terminal = '';
              if (frame.body.error === 'sandbox_closed') notifyClosed.current(id);
              setMessage(frame.body.error || 'Shell exited (' + frame.body.exit_code + ')');
            }
          }
        }
        if (!finished && !controller.signal.aborted) throw new Error('Terminal disconnected');
      } finally { reader.releaseLock(); }
    };
    start().catch(fail);
    return () => {
      controller.abort();
      observer.disconnect();
      onResize.dispose();
      onData.dispose();
      term.dispose();
    };
  }, [id, open]);

  return <div className="space-y-2">
    <div className="flex flex-wrap items-center gap-3">
      <h3 className="font-semibold">Interactive terminal</h3>
      <button className="rounded-lg border px-3 py-1 text-xs" onClick={() => {
        setMessage(open ? 'Disconnected' : 'Connecting…'); setOpen(!open);
      }}>{open ? 'Disconnect terminal' : 'Open terminal'}</button>
      <span role="status" className="text-xs text-slate-500">{message}</span>
    </div>
    {open && <div ref={host} aria-label="Sandbox terminal" className="h-72 min-w-0 overflow-hidden rounded-lg bg-[#101725] p-2" />}
  </div>;
}
