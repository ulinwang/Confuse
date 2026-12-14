CREATE TABLE IF NOT EXISTS plugin_packages (
    id TEXT NOT NULL, version TEXT NOT NULL, digest TEXT NOT NULL UNIQUE,
    package BLOB NOT NULL, PRIMARY KEY (id, version)
);
CREATE TABLE IF NOT EXISTS plugin_enablements (
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES plugin_packages(digest) ON DELETE CASCADE,
    generation TEXT NOT NULL, PRIMARY KEY (project,digest)
);
CREATE TABLE IF NOT EXISTS plugin_grants (
    project TEXT NOT NULL, digest TEXT NOT NULL, evaluator TEXT NOT NULL,
    connection TEXT NOT NULL, model TEXT NOT NULL, fingerprint TEXT NOT NULL,
    generation TEXT NOT NULL, PRIMARY KEY (project,digest,evaluator),
    FOREIGN KEY(project,digest) REFERENCES plugin_enablements(project,digest) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS plugin_grants_by_connection ON plugin_grants(project,connection);
