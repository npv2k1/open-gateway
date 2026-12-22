-- 0002_secrets: envelope-encrypted secrets (AES-256-GCM, per-secret DEK wrapped by the KEK).
CREATE SCHEMA IF NOT EXISTS cfg;

CREATE TABLE IF NOT EXISTS cfg.secrets (
    id           uuid        PRIMARY KEY,
    tenant_id    uuid        NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    label        text        NOT NULL DEFAULT '',
    ciphertext   bytea       NOT NULL,
    nonce        bytea       NOT NULL,
    dek_wrapped  bytea       NOT NULL,
    dek_nonce    bytea       NOT NULL,
    kek_id       text        NOT NULL,
    fingerprint  text        NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    rotated_at   timestamptz,
    expires_at   timestamptz,
    created_by   text        NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS secrets_tenant_label_idx ON cfg.secrets (tenant_id, label);
CREATE INDEX IF NOT EXISTS secrets_kek_idx ON cfg.secrets (kek_id);
