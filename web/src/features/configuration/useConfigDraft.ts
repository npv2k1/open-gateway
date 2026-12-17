import { useCallback, useEffect, useMemo, useState } from 'react';
import { skipToken, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, ConfigConflictError } from '../../lib/api';
import type { GatewayConfig, CaptureConfig, ConfigPreview } from '../../types';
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
  const [review, setReview] = useState<{ draft: GatewayConfig; preview: ConfigPreview } | null>(
    null,
  );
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

  const reportReviewError = (err: unknown) => {
    setReview(null);
    setConflict(err instanceof ConfigConflictError);
    setReviewError(
      err instanceof ConfigConflictError
        ? 'The active configuration changed. Your draft is preserved. Review its changes against the latest configuration before applying.'
        : err instanceof Error
          ? err.message
          : 'Configuration review failed.',
    );
  };

  const previewDraft = async (useLatest = false) => {
    if (!draft || !path || saving) return;
    setReviewOpen(true);
    setReview(null);
    setReviewError('');
    setConflict(false);
    setSaving(true);
    try {
      let base = revision;
      if (useLatest || !base) {
        const latest = await api.getConfig(path);
        if (!latest.revision)
          throw new Error('The gateway did not return a configuration revision.');
        if (!base && !useLatest && !sameConfig(latest.config, config)) {
          throw new ConfigConflictError();
        }
        base = latest.revision;
        setConfig(latest.config);
        setRevision(base);
      }
      const preview = await api.previewConfig(path, draft, base);
      setReview({ draft, preview });
    } catch (err) {
      reportReviewError(err);
    } finally {
      setSaving(false);
    }
  };

  const handleSave = async () => {
    if (!review || draft !== review.draft || !path || saving) return;
    setSaving(true);
    try {
      const res = await api.saveConfig(path, review.draft, review.preview.revision);
      setReviewOpen(false);
      setReview(null);
      setRevision(null);
      setConfig(draft);
      const restarting = res.mode === 'listener_restart';
      showToast(
        restarting
          ? 'Configuration saved — restarting listener on new host/port…'
          : res.message || 'Configuration applied with zero downtime.',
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
      setDraft((current) => (current === draft ? snapshot.config : current));
    } catch (e) {
      reportReviewError(e);
    } finally {
      setSaving(false);
    }
  };

  const applyCaptureConfig = async (nextCapture: CaptureConfig) => {
    if (!path) {
      throw new Error('Admin config endpoint is disabled');
    }
    if (!config || !draft || saving || reviewOpen)
      throw new Error('Wait for configuration review to finish.');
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
    previewDraft,
    handleSave,
    review,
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
