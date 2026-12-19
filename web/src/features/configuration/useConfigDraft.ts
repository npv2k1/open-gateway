import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { skipToken, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  adoptRotatedMasterToken,
  api,
  CONFIG_CHANGED_EVENT,
  ConfigConflictError,
} from '../../lib/api';
import type { GatewayConfig, CaptureConfig } from '../../types';
import { editDraft, mergeCapture, sameConfig } from './draft';

export function useConfigDraft(path: string | undefined, showToast: (message: string) => void) {
  const client = useQueryClient();
  const initial = useQuery({
    queryKey: ['configuration', path],
    queryFn: path ? ({ signal }) => api.getConfig(path, signal) : skipToken,
    staleTime: Infinity,
    gcTime: 0,
  });
  const [config, setConfig] = useState<GatewayConfig | null>(null);
  const [revision, setRevision] = useState<string | null>(null);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [reviewError, setReviewError] = useState('');
  const [conflict, setConflict] = useState(false);
  const [draft, setDraft] = useState<GatewayConfig | null>(null);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    if (!initial.data || config) return;
    setConfig(initial.data.config);
    setRevision(initial.data.revision);
    setDraft(initial.data.config);
  }, [initial.data, config]);

  // Host connections are saved by the server directly; adopt the new active config
  // and carry its hosts into an unsaved draft so the next save does not conflict.
  const configRef = useRef(config);
  configRef.current = config;
  useEffect(() => {
    if (!path) return;
    const sync = async () => {
      const latest = await api.getConfig(path).catch(() => null);
      if (!latest?.revision) return;
      const base = configRef.current;
      setConfig(latest.config);
      setRevision(latest.revision);
      setDraft((current) =>
        !current || sameConfig(current, base)
          ? latest.config
          : editDraft(current, (d) => {
              d.hosts = latest.config.hosts;
            }),
      );
    };
    window.addEventListener(CONFIG_CHANGED_EVENT, sync);
    return () => window.removeEventListener(CONFIG_CHANGED_EVENT, sync);
  }, [path]);

  const dirty = useMemo(() => !!draft && !sameConfig(draft, config), [draft, config]);
  useEffect(() => {
    if (!dirty) return;
    const onBeforeUnload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = '';
    };
    window.addEventListener('beforeunload', onBeforeUnload);
    return () => window.removeEventListener('beforeunload', onBeforeUnload);
  }, [dirty]);

  const updateDraft = useCallback((update: (d: GatewayConfig) => void) => {
    setDraft((current) => current && editDraft(current, update));
  }, []);

  const reportSaveError = (err: unknown) => {
    setConflict(err instanceof ConfigConflictError);
    setReviewError(
      err instanceof ConfigConflictError
        ? 'The active configuration changed elsewhere. Your draft is preserved. Saving again overwrites those changes with your draft.'
        : err instanceof Error
          ? err.message
          : 'Configuration save failed.',
    );
  };

  // Save applies immediately: the server validates the draft (preview) and the
  // dialog opens only when that fails or the configuration changed elsewhere.
  const saveDraft = async (useLatest = false) => {
    if (!draft || !path || saving) return;
    const saved = draft;
    setReviewOpen(false);
    setReviewError('');
    setConflict(false);
    setSaving(true);
    try {
      let base = revision;
      let before = config;
      if (useLatest || !base) {
        const latest = await api.getConfig(path);
        if (!latest.revision)
          throw new Error('The gateway did not return a configuration revision.');
        if (!base && !useLatest && !sameConfig(latest.config, config)) {
          throw new ConfigConflictError();
        }
        base = latest.revision;
        before = latest.config;
        setConfig(latest.config);
        setRevision(base);
      }
      const preview = await api.previewConfig(path, saved, base);
      const res = await api.saveConfig(path, saved, preview.revision);
      adoptRotatedMasterToken(before, saved);
      setRevision(null);
      setConfig(saved);
      const restarting = res.mode === 'listener_restart';
      showToast(
        restarting
          ? 'Configuration saved — restarting listener on new host/port…'
          : res.message || 'Configuration saved and applied.',
      );
      if (restarting) await new Promise((resolve) => setTimeout(resolve, 800));
      void client.invalidateQueries({ queryKey: ['gateway'] });
      const latest = await initial.refetch();
      if (latest.error || !latest.data) {
        showToast('Saved, but the active configuration could not be refreshed.');
        return;
      }
      const snapshot = latest.data;
      setConfig(snapshot.config);
      setRevision(snapshot.revision);
      setDraft((current) => (current === saved ? snapshot.config : current));
    } catch (err) {
      reportSaveError(err);
      setReviewOpen(true);
    } finally {
      setSaving(false);
    }
  };

  const applyCaptureConfig = async (nextCapture: CaptureConfig) => {
    if (!path) {
      throw new Error('Admin config endpoint is disabled');
    }
    if (!config || !draft || saving || reviewOpen)
      throw new Error('Wait for the configuration save to finish.');
    if (!sameConfig(config.capture, draft.capture)) {
      throw new Error('Save or discard the pending capture edits first.');
    }
    setSaving(true);
    try {
      const latest = await api.getConfig(path);
      if (!latest.revision || !sameConfig(latest.config, config)) {
        throw new Error(
          'Configuration changed on the server. Review your draft or reload before saving capture settings.',
        );
      }
      const updated = { ...latest.config, capture: nextCapture };
      const preview = await api.previewConfig(path, updated, latest.revision);
      await api.saveConfig(path, updated, preview.revision);
      client.setQueryData(['configuration', path], { config: updated, revision: null });
      setRevision(null);
      setConfig(updated);
      setDraft((current) => current && mergeCapture(current, config, nextCapture));
      void client.invalidateQueries({ queryKey: ['gateway'] });
    } finally {
      setSaving(false);
    }
  };

  return {
    draft,
    setDraft,
    updateDraft,
    dirty,
    saving,
    saveDraft,
    reviewOpen,
    setReviewOpen,
    reviewError,
    conflict,
    applyCaptureConfig,
    discard: () => setDraft(config),
    configError: initial.error,
    retryConfig: initial.refetch,
  };
}
