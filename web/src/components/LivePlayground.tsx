import { Select, SelectItem } from '../shared/ui/Select';
import { useCallback, useEffect, useRef, useState } from 'react';
import { Camera, Copy, Mic, MicOff, Monitor, Send } from 'lucide-react';
import { getAuthHeaders } from '../lib/api';
import { GEMINI_LIVE_PATH, LiveClient, type LiveEvent, type LiveProtocol } from '../lib/live/liveClient';
import { captureMic, captureVideo, type VideoMode } from '../lib/live/media';
import { LiveAudioPlayer } from '../lib/live/player';
import { Badge } from './Badges';

const field = 'w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 dark:border-slate-700 dark:bg-slate-900 disabled:opacity-60';
const button = 'inline-flex items-center justify-center gap-1.5 rounded-lg border border-slate-300 px-3 py-1.5 font-medium hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800 disabled:opacity-50';
const primary = 'inline-flex items-center justify-center gap-1.5 rounded-lg bg-[#1155CB] px-3 py-1.5 font-semibold text-white hover:bg-blue-800 disabled:opacity-50';
const voices = ['Puck', 'Charon', 'Kore', 'Fenrir', 'Aoede'];
const closeErrors: Record<number, string> = {
  1008: 'Live setup was rejected. Check the combo and setup options.',
  1011: 'The upstream Live model reported an error.',
  1013: 'All Live session slots are busy. Try again shortly.',
};

type Phase = 'idle' | 'connecting' | 'setup' | 'live' | 'closed';
type Turn = { id: number; you?: string; model?: string };
type EventRow = { name: string; bytes?: number; code?: number };
type Session = {
  client: LiveClient;
  player: LiveAudioPlayer;
  startedAt?: number;
  turn: number;
  mic?: AbortController;
  video?: AbortController;
  stopped: boolean;
};

function releaseSession(session: Session) {
  if (session.stopped) return;
  session.stopped = true;
  session.mic?.abort();
  session.video?.abort();
  session.player.close();
}

function mediaError(device: string, error: unknown) {
  if (error instanceof DOMException && ['NotAllowedError', 'PermissionDeniedError', 'SecurityError'].includes(error.name)) {
    return `${device} permission was denied.`;
  }
  if (error instanceof DOMException && error.name === 'NotFoundError') {
    return `No ${device.toLowerCase()} was found.`;
  }
  return `${device} could not start. Check device availability and browser permissions.`;
}

export function LivePlayground({ wsBase, combos, virtualKey, onVirtualKeyChange }: {
  wsBase: string;
  combos: { id: string }[];
  virtualKey: string;
  onVirtualKeyChange: (key: string) => void;
}) {
  const [selectedCombo, setSelectedCombo] = useState(combos[0]?.id ?? '');
  const combo = combos.some(({ id }) => id === selectedCombo) ? selectedCombo : (combos[0]?.id ?? '');
  const [protocol, setProtocol] = useState<LiveProtocol>('realtime');
  const [voice, setVoice] = useState('');
  const [instruction, setInstruction] = useState('');
  const [phase, setPhase] = useState<Phase>('idle');
  const [closed, setClosed] = useState<{ code: number; reason: string }>();
  const [connectionError, setConnectionError] = useState('');
  const [micError, setMicError] = useState('');
  const [videoError, setVideoError] = useState('');
  const [goAway, setGoAway] = useState('');
  const [mic, setMic] = useState<'off' | 'starting' | 'on'>('off');
  const [level, setLevel] = useState(0);
  const [videoMode, setVideoMode] = useState<VideoMode>();
  const [volume, setVolume] = useState(1);
  const [draft, setDraft] = useState('');
  const [transcript, setTranscript] = useState<Turn[]>([]);
  const [copyStatus, setCopyStatus] = useState('');
  const [events, setEvents] = useState<EventRow[]>([]);
  const [elapsed, setElapsed] = useState(0);
  const [tokens, setTokens] = useState(0);
  const [audioIn, setAudioIn] = useState(0);
  const [audioOut, setAudioOut] = useState(0);
  const sessionRef = useRef<Session | null>(null);
  const previewRef = useRef<HTMLVideoElement>(null);
  const transcriptRef = useRef<HTMLDivElement>(null);
  const live = phase === 'live';
  const active = live || phase === 'connecting' || phase === 'setup';

  const finish = useCallback((session: Session) => {
    releaseSession(session);
    if (session.startedAt !== undefined) setElapsed(performance.now() - session.startedAt);
    setPhase('closed');
    setMic('off');
    setLevel(0);
    setVideoMode(undefined);
  }, []);

  useEffect(() => {
    const disconnectOnUnload = () => {
      const session = sessionRef.current;
      if (!session || session.stopped) return;
      finish(session);
      session.client.close();
    };
    // Only close on page unload: a hidden tab must keep the session alive, e.g. while the
    // user is sharing (and looking at) another tab or window.
    window.addEventListener('pagehide', disconnectOnUnload);
    return () => {
      window.removeEventListener('pagehide', disconnectOnUnload);
      const session = sessionRef.current;
      sessionRef.current = null;
      if (!session || session.stopped) return;
      releaseSession(session);
      session.client.close();
    };
  }, [finish]);

  useEffect(() => {
    if (!live) return;
    const timer = setInterval(() => {
      const startedAt = sessionRef.current?.startedAt;
      if (startedAt !== undefined) setElapsed(performance.now() - startedAt);
    }, 1000);
    return () => clearInterval(timer);
  }, [live]);

  useEffect(() => {
    const panel = transcriptRef.current;
    if (panel) panel.scrollTop = panel.scrollHeight;
  }, [transcript]);

  function addEvent(row: EventRow) {
    setEvents((rows) => [...rows.slice(-199), row]);
  }

  function handleEvent(session: Session, event: LiveEvent) {
    if (sessionRef.current !== session || (session.stopped && event.type !== 'close')) return;
    switch (event.type) {
      case 'setup':
        setPhase('setup');
        break;
      case 'setupComplete':
        session.startedAt ??= performance.now();
        setPhase('live');
        break;
      case 'audio':
        session.player.enqueue(event.pcm);
        setAudioOut((bytes) => bytes + event.pcm.byteLength);
        break;
      case 'interrupted':
        session.player.interrupt();
        break;
      case 'transcript': {
        if (!event.text) break;
        const id = session.turn;
        setTranscript((turns) => {
          const last = turns.at(-1);
          if (last?.id !== id) return [...turns, { id, [event.speaker]: event.text }];
          const text = last[event.speaker] ?? '';
          return [...turns.slice(0, -1), { ...last, [event.speaker]: text + event.text }];
        });
        break;
      }
      case 'turnComplete':
        session.turn++;
        break;
      case 'usage':
        setTokens(event.tokens);
        break;
      case 'goAway':
        setGoAway(event.timeLeft
          ? `The server will close this session in ${event.timeLeft}.`
          : 'The server will close this session soon.');
        break;
      case 'message':
        addEvent(event);
        break;
      case 'error':
        setConnectionError(event.message ?? 'Live WebSocket error. Check the gateway URL, credentials, and network.');
        break;
      case 'close':
        finish(session);
        sessionRef.current = null;
        setClosed({ code: event.code, reason: event.reason });
        addEvent({ name: 'close', code: event.code });
        if (closeErrors[event.code]) setConnectionError(closeErrors[event.code]);
        break;
    }
  }

  function connect() {
    if (!combo || (sessionRef.current && !sessionRef.current.stopped)) return;
    setClosed(undefined);
    setConnectionError('');
    setMicError('');
    setVideoError('');
    setGoAway('');
    setTranscript([]);
    setCopyStatus('');
    setEvents([]);
    setElapsed(0);
    setTokens(0);
    setAudioIn(0);
    setAudioOut(0);
    let player: LiveAudioPlayer | undefined;
    try {
      player = new LiveAudioPlayer(volume);
      const credential = virtualKey.trim()
        || (Object.values(getAuthHeaders())[0] ?? '').replace(/^Bearer\s+/i, '').trim();
      const client = new LiveClient(wsBase, credential, {
        model: combo,
        protocol,
        voice: voice.trim(),
        instruction: instruction.trim(),
      }, (event) => handleEvent(session, event));
      const session: Session = { client, player, turn: 0, stopped: false };
      sessionRef.current = session;
      setPhase('connecting');
      void player.resume().catch(() => {
        if (sessionRef.current === session && !session.stopped) {
          setConnectionError('Browser audio playback could not start.');
        }
      });
    } catch {
      player?.close();
      setPhase('closed');
      setConnectionError('Could not start the Live WebSocket or browser audio.');
    }
  }

  function disconnect() {
    const session = sessionRef.current;
    if (!session) return;
    finish(session);
    session.client.close();
  }

  function stopMic(session: Session, controller: AbortController, endStream = true) {
    if (session.mic !== controller) return;
    session.mic = undefined;
    controller.abort();
    if (endStream) session.client.endAudio();
    setMic('off');
    setLevel(0);
  }

  async function toggleMic() {
    const session = sessionRef.current;
    if (!session || session.stopped) return;
    if (session.mic) {
      stopMic(session, session.mic);
      return;
    }
    const controller = new AbortController();
    session.mic = controller;
    setMicError('');
    setMic('starting');
    try {
      await captureMic(controller.signal, (pcm, rms) => {
        if (controller.signal.aborted) return;
        if (session.client.sendAudio(pcm)) setAudioIn((bytes) => bytes + pcm.byteLength);
        setLevel(rms);
      }, () => stopMic(session, controller), () => {
        if (controller.signal.aborted) return;
        stopMic(session, controller);
        setMicError('Microphone audio processing stopped.');
      }, session.client.sampleRate);
      if (!controller.signal.aborted) setMic('on');
    } catch (error) {
      if (controller.signal.aborted) return;
      stopMic(session, controller, false);
      setMicError(mediaError('Microphone', error));
    }
  }

  function stopVideo(session: Session, controller: AbortController) {
    if (session.video !== controller) return;
    session.video = undefined;
    controller.abort();
    setVideoMode(undefined);
  }

  async function toggleVideo(mode: VideoMode) {
    const session = sessionRef.current;
    const preview = previewRef.current;
    if (!session || session.stopped || !preview) return;
    if (session.video) stopVideo(session, session.video);
    if (videoMode === mode) return;
    const controller = new AbortController();
    session.video = controller;
    setVideoMode(mode);
    setVideoError('');
    const reportError = (error: unknown) => {
      if (controller.signal.aborted) return;
      stopVideo(session, controller);
      setVideoError(mediaError(mode === 'camera' ? 'Camera' : 'Screen share', error));
    };
    try {
      await captureVideo(mode, preview, controller.signal, (jpeg, bytes) => {
        if (session.client.sendVideo(jpeg)) addEvent({ name: 'realtimeInput.video', bytes });
      }, () => stopVideo(session, controller), reportError);
    } catch (error) {
      reportError(error);
    }
  }

  async function copyTranscript() {
    const text = transcript.flatMap(({ you, model }) => [
      ...(you ? [`You: ${you}`] : []),
      ...(model ? [`Model: ${model}`] : []),
    ]).join('\n');
    try {
      await navigator.clipboard.writeText(text);
      setCopyStatus('Copied');
    } catch {
      setCopyStatus('Copy failed');
    }
  }

  const seconds = Math.floor(elapsed / 1000);
  const duration = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold">Live Playground</h3>
          <p className="mt-0.5 break-all font-mono text-[11px] text-slate-500">{wsBase}{protocol === 'realtime' ? `/realtime?model=${encodeURIComponent(combo)}` : GEMINI_LIVE_PATH}</p>
        </div>
        <div className="flex items-center gap-2">
          <span role="status">
            <Badge tone={live ? 'emerald' : active ? 'blue' : 'neutral'}>
              {phase}{closed && ` (${closed.code})`}
            </Badge>
          </span>
          {active
            ? <button className={button} type="button" onClick={disconnect}>Disconnect</button>
            : <button className={primary} type="button" disabled={!combo} onClick={connect}>Connect</button>}
        </div>
        {closed?.reason && <p className="w-full break-words text-slate-500">Close reason: {closed.reason}</p>}
      </div>

      <div className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-4">
        <label className="space-y-1">
          <span>Protocol</span>
          <Select className="w-full" value={protocol} disabled={active} onValueChange={(nextValue) => setProtocol(nextValue as LiveProtocol)}>
            <SelectItem value="realtime">OpenAI Realtime (standard)</SelectItem>
            <SelectItem value="gemini">Gemini native</SelectItem>
          </Select>
        </label>
        <label className="space-y-1">
          <span>Combo</span>
          <Select className="w-full" value={combo} disabled={active} onValueChange={setSelectedCombo}>
            {combos.map(({ id }) => <SelectItem value={id} key={id}>{id}</SelectItem>)}
          </Select>
        </label>
        <label className="space-y-1">
          <span>Voice</span>
          <input className={field} list={protocol === 'gemini' ? 'live-voices' : undefined} value={voice} disabled={active} onChange={(e) => setVoice(e.target.value)} placeholder="Default voice" />
          <datalist id="live-voices">
            {voices.map((name) => <option key={name} value={name} />)}
          </datalist>
        </label>
        <label className="space-y-1">
          <span>Virtual Key Override (optional)</span>
          <input type="password" autoComplete="off" className={field} value={virtualKey} disabled={active} onChange={(e) => onVirtualKeyChange(e.target.value)} placeholder="Uses saved credential if blank" />
        </label>
      </div>
      <details>
        <summary className="cursor-pointer font-medium">System instruction</summary>
        <textarea aria-label="System instruction" rows={3} className={`${field} mt-2`} value={instruction} disabled={active} onChange={(e) => setInstruction(e.target.value)} />
      </details>

      <div className="space-y-2.5 rounded-lg border border-slate-200 p-3 dark:border-slate-800">
        <div className="flex flex-wrap items-center gap-2">
          <button className={button} type="button" disabled={!live} onClick={() => void toggleMic()}>
            {mic === 'off' ? <MicOff size={14} /> : <Mic size={14} />}
            {mic === 'off' ? 'Unmute mic' : mic === 'starting' ? 'Cancel mic request' : 'Mute mic'}
          </button>
          <meter aria-label="Microphone level" className="h-3 w-20" min={0} max={1} value={level} />
          <label className="flex items-center gap-2">
            Volume
            <input type="range" className="w-20" min={0} max={1} step={0.01} value={volume} onChange={(e) => {
              const next = Number(e.target.value);
              setVolume(next);
              const session = sessionRef.current;
              if (session && !session.stopped) session.player.setVolume(next);
            }} />
          </label>
          <button className={button} aria-pressed={videoMode === 'camera'} type="button" disabled={!live || protocol !== 'gemini'} onClick={() => void toggleVideo('camera')}>
            <Camera size={14} /> {videoMode === 'camera' ? 'Stop camera' : 'Camera'}
          </button>
          <button className={button} aria-pressed={videoMode === 'screen'} type="button" disabled={!live || protocol !== 'gemini'} onClick={() => void toggleVideo('screen')}>
            <Monitor size={14} /> {videoMode === 'screen' ? 'Stop sharing' : 'Share screen'}
          </button>
        </div>
        <video ref={previewRef} aria-label="Video capture preview" className={`max-h-36 max-w-full rounded bg-black ${videoMode ? '' : 'hidden'}`} autoPlay muted playsInline />
        {videoMode && <p className="text-amber-700 dark:text-amber-300">Audio + video sessions last up to about 2 minutes without compression.</p>}
        {[connectionError, micError, videoError].filter(Boolean).map((error) => (
          <p role="alert" className="text-red-700 dark:text-red-300" key={error}>{error}</p>
        ))}
        {goAway && <p role="status" className="text-amber-700 dark:text-amber-300">{goAway}</p>}
      </div>

      <div className="space-y-2">
        <div className="flex items-center justify-between gap-2">
          <h4 className="font-semibold">Transcript</h4>
          <div className="flex items-center gap-2">
            <span role="status">{copyStatus}</span>
            <button className={button} type="button" disabled={!transcript.length} onClick={() => void copyTranscript()}><Copy size={14} /> Copy</button>
          </div>
        </div>
        <div ref={transcriptRef} className="h-56 space-y-2 overflow-y-auto rounded-lg border border-slate-200 bg-slate-50 p-3 dark:border-slate-800 dark:bg-slate-900">
          {!transcript.length && <p className="text-slate-500">No transcript yet.</p>}
          {transcript.map((turn) => (
            <div key={turn.id} className="space-y-1.5 border-b border-slate-200 pb-2 last:border-0 dark:border-slate-800">
              {turn.you && <p className="whitespace-pre-wrap break-words"><Badge tone="blue">You</Badge> {turn.you}</p>}
              {turn.model && <p className="whitespace-pre-wrap break-words"><Badge tone="purple">Model</Badge> {turn.model}</p>}
            </div>
          ))}
        </div>
        <form className="flex gap-2" onSubmit={(e) => {
          e.preventDefault();
          const text = draft.trim();
          const session = sessionRef.current;
          if (text && session?.client.sendText(text)) {
            handleEvent(session, { type: 'transcript', speaker: 'you', text: `${text}\n` });
            setDraft('');
          }
        }}>
          <input className={field} aria-label="Message" placeholder="Type a message…" value={draft} disabled={!live} onChange={(e) => setDraft(e.target.value)} />
          <button className={primary} type="submit" disabled={!live || !draft.trim()}><Send size={14} /> Send</button>
        </form>
      </div>

      <dl className="flex flex-wrap gap-x-5 gap-y-1 rounded-lg bg-slate-50 p-2.5 tabular-nums dark:bg-slate-900">
        <div className="flex gap-1.5"><dt>Duration</dt><dd>{duration}</dd></div>
        <div className="flex gap-1.5"><dt>Tokens</dt><dd>{tokens.toLocaleString()}</dd></div>
        <div className="flex gap-1.5"><dt>Audio in</dt><dd>{audioIn.toLocaleString()} B</dd></div>
        <div className="flex gap-1.5"><dt>Audio out</dt><dd>{audioOut.toLocaleString()} B</dd></div>
      </dl>

      <details>
        <summary className="cursor-pointer font-medium">Raw events</summary>
        <div className="mt-2 max-h-40 overflow-y-auto rounded-lg border border-slate-200 p-3 font-mono text-[11px] dark:border-slate-800">
          {events.length ? (
            <ol className="space-y-0.5">
              {events.map(({ name, bytes, code }, index) => (
                <li key={index}>{name}{bytes !== undefined && ` · ${bytes.toLocaleString()} B`}{code !== undefined && ` · ${code}`}</li>
              ))}
            </ol>
          ) : <p className="text-slate-500">No events yet.</p>}
        </div>
      </details>
    </div>
  );
}
