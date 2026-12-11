CREATE TABLE IF NOT EXISTS harbor_profiles (
  project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  provider TEXT NOT NULL,
  region TEXT NOT NULL,
  template TEXT NOT NULL,
  generation TEXT NOT NULL,
  verified_at TEXT,
  PRIMARY KEY(project,provider)
);
CREATE TABLE IF NOT EXISTS harbor_keychain_cleanup (
  project TEXT NOT NULL,
  provider TEXT NOT NULL,
  generation TEXT NOT NULL,
  PRIMARY KEY(project,provider,generation)
);
CREATE TABLE IF NOT EXISTS harbor_project_cleanup (
  project TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS harbor_runs (
  project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  id TEXT NOT NULL,
  request TEXT NOT NULL,
  name TEXT NOT NULL,
  spec TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  error TEXT,
  cleanup_pending INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(project,id),
  UNIQUE(project,request)
);
CREATE INDEX IF NOT EXISTS harbor_runs_project_created ON harbor_runs(project,created_at DESC);
CREATE TABLE IF NOT EXISTS harbor_bindings (
  project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  provider TEXT NOT NULL,
  generation TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  PRIMARY KEY(project,provider,generation,fingerprint)
);
