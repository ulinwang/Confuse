import { readFileSync } from "node:fs";
import path from "node:path";
import { build } from "esbuild";

export async function bundleTranscript(source, shared, destination) {
  let code = readFileSync(source, "utf8");

  function replaceSection(start, end, replacement) {
    const from = code.indexOf(start);
    const to = code.indexOf(end, from + start.length);
    if (from === -1 || to === -1) throw new Error("Upstream transcript source changed at " + start);
    code = code.slice(0, from) + replacement + code.slice(to);
  }

  const module = (entry) => JSON.stringify(path.join(shared, "src", entry));
  replaceSection("import {", "type SessionTranscript", `
import { assembleTranscript } from ${module("server/transcript/transcript.ts")};
import { orderObservations } from ${module("server/transcript/ordering.ts")};
import { type Transcript, type TranscriptObservation as Observation } from ${module("server/transcript/types.ts")};
import { normalizeIO } from ${module("server/normalized-io/parser.ts")};
import { toolCallPart, toolResultOutput, type NormalizedMessage } from ${module("utils/normalized-io")};
import superjson from "superjson";

`);
  replaceSection("/** Load observations in trace tree order", "    const threads =", `
// Rust selects and filters the observations. Use the pinned message parser and
// assembly code to project them into Langfuse's display format.
export function projectTranscript(rows, traceId: string) {
  const asObservation = (row) => ({
    ...row,
    startTime: new Date(row.startTime),
    endTime: row.endTime ? new Date(row.endTime) : null,
  });
  const content = { observations: rows.content.map(asObservation) };
  const cutoff = rows.cutoff;
  const trace = { traceId, fallbackToRootIO: rows.root !== null };
  if (rows.filtered) {
`);
  replaceSection("    return {\n      transcript: threads.length", "  const contentById =", `
    return superjson.serialize({ transcript: threads.length > 0 ? { threads } : null, cutoff });
  }
  const structure = { observations: rows.structure.map(asObservation) };
  const transcriptTypes = new Set(["GENERATION", "TOOL"]);
`);
  const typeCheck = "TRANSCRIPT_OBSERVATION_TYPES.has(o.type)";
  if (!code.includes(typeCheck)) throw new Error("Upstream transcript type filter changed");
  code = code.replace(typeCheck, "transcriptTypes.has(o.type)");
  replaceSection("      const rootWithContent =", "      if (rootWithContent) {", `      const rootWithContent = asObservation(rows.root);\n`);
  replaceSection("  return {\n    transcript: withToolObservationStatus", "\nfunction normalizeFilteredSessionObservation", `
  return superjson.serialize({ transcript: withToolObservationStatus(transcript, contentById), cutoff });
}
`);
  await build({
    stdin: { contents: code, loader: "ts", resolveDir: path.dirname(source) },
    outfile: destination,
    bundle: true,
    minify: true,
    platform: "node",
    format: "cjs",
    target: "node22",
    logLevel: "warning",
  });
}
