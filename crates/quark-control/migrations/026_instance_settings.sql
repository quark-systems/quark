-- Settings for this whole Quark Cloud that its instance admins change in the
-- console. `sign_in` is `open` or `allowlist`: the deployment's
-- QUARK_CONTROL_SIGN_IN only seeds it on first start, so an admin can change
-- it without a redeploy.
CREATE TABLE instance_settings (
    key     TEXT PRIMARY KEY,
    value   TEXT NOT NULL,
    set_by  TEXT REFERENCES users(id) ON DELETE SET NULL,
    set_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
