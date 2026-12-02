import { z } from "zod";
import data from "./catalog.json" with { type: "json" };

const text = z.string().trim().min(1);
const localized = z.object({ en: text, "zh-CN": text });
export const benchmarkIdSchema = z.string().regex(/^[a-z0-9]+(?:-[a-z0-9]+)*$/);
export const capabilitySchema = z.enum([
  "coding", "agents", "reasoning-science", "knowledge-work", "knowledge-reliability",
  "multilingual", "long-context", "instruction-following", "multimodal", "overall",
]);
export const kindSchema = z.enum(["benchmark", "index", "leaderboard"]);
export const statusSchema = z.enum(["current", "baseline"]);

const sourceSchema = z.object({
  kind: z.enum(["website", "paper", "dataset", "leaderboard", "adoption"]),
  name: text,
  url: z.url({ protocol: /^https$/ }).refine((value) => {
    const url = URL.parse(value);
    return url && !url.username && !url.password;
  }),
});

export const benchmarkSchema = z.object({
  id: benchmarkIdSchema,
  name: text,
  aliases: z.array(text),
  maintainer: text,
  capability: capabilitySchema,
  kind: kindSchema,
  status: statusSchema,
  version: text.optional(),
  subset: localized.optional(),
  size: localized.optional(),
  license: localized.optional(),
  availability: z.enum(["public", "partial", "results", "live"]),
  summary: localized,
  task: localized,
  metric: localized,
  usage: localized,
  comparison: localized,
  sources: z.array(sourceSchema).min(1),
});

export const catalogSchema = z.object({
  schemaVersion: z.literal(1),
  researchedOn: z.iso.date(),
  entries: z.array(benchmarkSchema).min(1),
}).refine(({ entries }) => new Set(entries.map(({ id }) => id)).size === entries.length, "Benchmark IDs must be unique");

export const benchmarkCatalog = catalogSchema.parse(data);
