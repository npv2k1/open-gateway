import { useState } from 'react';
import { sandboxFetch } from '../lib/sandboxes';

export function SandboxFiles({ id, onClosed }: { id: string; onClosed: (id: string) => void }) {
  const [file, setFile] = useState<File | null>(null);
  const [path, setPath] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  const [error, setError] = useState('');
  async function transfer(upload: boolean) {
    setBusy(true); setMessage(''); setError('');
    try {
      const url = '/' + encodeURIComponent(id) + '/files?path=' + encodeURIComponent(path);
      if (upload && file) {
        if (file.size > 8 * 1024 * 1024) throw new Error('File exceeds 8 MiB');
        const response = await sandboxFetch(url, { method: 'PUT', body: file, headers: { 'Content-Type': 'application/octet-stream' } });
        const result = await response.json();
        setMessage('Uploaded ' + result.bytes + ' bytes.');
      } else {
        const response = await sandboxFetch(url);
        const blob = await response.blob();
        const link = document.createElement('a');
        link.href = URL.createObjectURL(blob);
        link.download = path.split('/').pop() || 'download';
        document.body.appendChild(link); link.click(); link.remove();
        setTimeout(() => URL.revokeObjectURL(link.href), 1000);
        setMessage('Downloaded ' + blob.size + ' bytes.');
      }
    } catch (e) {
      if (e instanceof Error && e.message === 'sandbox_closed') onClosed(id);
      else setError(e instanceof Error ? e.message : 'Transfer failed');
    }
    finally { setBusy(false); }
  }
  const button = 'rounded-lg border px-3 py-1.5 text-xs font-medium disabled:opacity-50';
  return <div className="space-y-2 border-t border-slate-200 pt-3 dark:border-slate-800">
    <h3 className="font-semibold">Sandbox files</h3>
    <label className="block text-sm">Sandbox file path
      <input value={path} onChange={e => setPath(e.target.value)} disabled={busy} placeholder="/home/user/example.txt"
        className="mt-1 block w-full rounded-lg border bg-transparent px-3 py-2 font-mono text-xs" /></label>
    <div className="flex flex-wrap items-center gap-2">
      <input type="file" aria-label="Local file" disabled={busy} className="max-w-full text-xs" onChange={e => {
        const selected = e.target.files?.[0] || null;
        setFile(selected); if (selected && (!path || path === file?.name)) setPath(selected.name);
      }} />
      <button className={button} disabled={busy || !file || !path.trim()} onClick={() => transfer(true)}>Upload file</button>
      <button className={button} disabled={busy || !path.trim()} onClick={() => transfer(false)}>Download file</button>
      <span className="text-xs text-slate-500">8 MiB per file</span>
    </div>
    {error && <p role="alert" className="text-red-600">{error}</p>}
    {message && <p role="status" className="text-xs">{message}</p>}
  </div>;
}
