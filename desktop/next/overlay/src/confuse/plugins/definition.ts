export type FieldValue = string | number | boolean;
export type Field = {
  key: string;
  label: string;
  type: "string" | "number" | "boolean" | "enum";
  options?: string[];
  default?: FieldValue;
  required?: boolean;
};
export type Evaluator = {
  id: string;
  name: string;
  description: string;
  mode: "offline" | "model";
  fields: Field[];
  authorization: { connectionId: string; model: string; valid: boolean; generation: string } | null;
};
export type PackageIdentity = { id: string; version: string; digest: string };
export type PluginPackage = PackageIdentity & {
  name: string;
  publisher?: string;
  description?: string;
  apiVersion?: 1;
  unavailable?: boolean;
  enabled: boolean;
  evaluators: Evaluator[];
};
export type Connection = { id: string; name: string; model: string; fingerprint: string };
export type Catalog = {
  packages: PluginPackage[];
  connections: Connection[];
};
export type PluginDefinition = {
  type: "PLUGIN";
  plugin: PackageIdentity & { evaluatorId: string };
  config: Record<string, FieldValue>;
};

export function packageIdentity({ id, version, digest }: PackageIdentity): PackageIdentity {
  return { id, version, digest };
}

export function packageToggle(pkg: PluginPackage) {
  if (pkg.enabled) return "plugins.disable";
  return pkg.unavailable ? null : "plugins.enable";
}

// Never follow a connection ID to a replacement endpoint after a catalog refresh.
export function pendingGrant(selected: Connection | undefined, connections: Connection[]) {
  if (!selected?.fingerprint || !connections.some((item) =>
    item.id === selected.id && item.fingerprint === selected.fingerprint)) return null;
  return { connectionId: selected.id, fingerprint: selected.fingerprint };
}

// This key is transient. A result belongs to one grant, even if the same
// connection and model are reauthorized before a previous request returns.
export function pluginTestAccess(evaluator: Evaluator, connections: Connection[]) {
  if (evaluator.mode === "offline") return "offline";
  const grant = evaluator.authorization;
  if (!grant?.valid || !grant.generation) return undefined;
  const connection = connections.find((item) => item.id === grant.connectionId && item.model === grant.model);
  if (!connection?.fingerprint) return undefined;
  return JSON.stringify([connection.id, connection.model, connection.fingerprint, grant.generation]);
}

export function pluginOptions(packages: PluginPackage[]) {
  return packages.filter((pkg) => !pkg.unavailable).flatMap((pkg) =>
    pkg.evaluators.map((evaluator) => ({
      key: pluginKey({ ...packageIdentity(pkg), evaluatorId: evaluator.id }), pkg, evaluator,
    })));
}

export function pluginDefinition({ plugin, config }: PluginDefinition): PluginDefinition {
  return { type: "PLUGIN", plugin: { ...packageIdentity(plugin), evaluatorId: plugin.evaluatorId }, config };
}

export function pluginKey(ref: PluginDefinition["plugin"]) {
  return JSON.stringify([ref.id, ref.version, ref.digest, ref.evaluatorId]);
}

function validValue(field: Field, value: unknown) {
  if (field.type === "enum") return typeof value === "string" && field.options?.includes(value);
  if (field.type === "number") return Number.isFinite(value);
  return typeof value === field.type && (!field.required || typeof value !== "string" || value.trim() !== "");
}

// Only carry matching fields across an explicit change of the same evaluator's version.
export function selectPlugin(pkg: PluginPackage, evaluator: Evaluator, previous?: PluginDefinition): PluginDefinition {
  const carry = previous?.plugin.id === pkg.id && previous.plugin.evaluatorId === evaluator.id;
  const fields = evaluator.fields.flatMap((field) => {
    const prior = carry && Object.hasOwn(previous.config, field.key) ? previous.config[field.key] : undefined;
    const value = validValue(field, prior) ? prior : field.default;
    return value === undefined ? [] : [[field.key, value]];
  });
  return {
    type: "PLUGIN", plugin: { ...packageIdentity(pkg), evaluatorId: evaluator.id },
    config: Object.fromEntries(fields),
  };
}

export function isConfigured(evaluator: Evaluator, config: PluginDefinition["config"]) {
  return evaluator.fields.every((field) => Object.hasOwn(config, field.key)
    ? validValue(field, config[field.key])
    : !field.required);
}
