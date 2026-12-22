-- 0001_cfg: config resources, revisions and append-only audit log.
-- Owned by the config store (src/pg/config_store.rs), see docs/pg-migration-contract.md.
CREATE SCHEMA IF NOT EXISTS cfg;

-- One row per configuration entity. `spec` never holds a plaintext secret,
-- only `secret://<uuid>` references.
CREATE TABLE IF NOT EXISTS cfg.resources (
    tenant_id   uuid        NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    kind        text        NOT NULL,
    name        text        NOT NULL,
    parent      text,
    spec        jsonb       NOT NULL,
    enabled     boolean     NOT NULL DEFAULT true,
    position    integer     NOT NULL DEFAULT 0,
    version     bigint      NOT NULL DEFAULT 1,
    updated_at  timestamptz NOT NULL DEFAULT now(),
    updated_by  text        NOT NULL DEFAULT 'system',
    deleted_at  timestamptz,
    PRIMARY KEY (tenant_id, kind, name)
);

CREATE INDEX IF NOT EXISTS resources_kind_idx ON cfg.resources (tenant_id, kind) WHERE deleted_at IS NULL;

-- Global revision counter. Data-plane nodes only compare `rev`.
-- `snapshot` is a `json` column (not jsonb) so key order, which is meaningful for
-- provider/host lists, survives a round trip.
CREATE TABLE IF NOT EXISTS cfg.revisions (
    rev         bigserial   PRIMARY KEY,
    created_at  timestamptz NOT NULL DEFAULT now(),
    actor       text        NOT NULL,
    reason      text,
    changes     jsonb       NOT NULL,
    snapshot    json        NOT NULL,
    checksum    text        NOT NULL
);

CREATE TABLE IF NOT EXISTS cfg.audit_log (
    id          bigserial   PRIMARY KEY,
    at          timestamptz NOT NULL DEFAULT now(),
    actor       text        NOT NULL,
    actor_ip    inet,
    action      text        NOT NULL,
    target_kind text,
    target_name text,
    rev         bigint,
    detail      jsonb
);

CREATE OR REPLACE FUNCTION cfg.audit_log_append_only() RETURNS trigger AS $$
BEGIN
    RAISE EXCEPTION 'cfg.audit_log is append-only';
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS audit_log_no_update ON cfg.audit_log;
CREATE TRIGGER audit_log_no_update
    BEFORE UPDATE OR DELETE ON cfg.audit_log
    FOR EACH ROW EXECUTE FUNCTION cfg.audit_log_append_only();
