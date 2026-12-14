/** API 1. Type declarations for editor tooling only. No imports at runtime. */
export type Config = Record<string, string | boolean | number>;
export interface EvaluationContext<Fields extends Config = Config> {
  observation: {
    /** Objects and arrays use the workspace's JSON text representation. */
    input: string | null;
    output: string | null;
    metadata: string | null;
    toolCalls: unknown[];
  };
  experiment: null | {
    itemExpectedOutput: unknown;
    itemMetadata: unknown;
  };
  config: Fields;
}
export type Score = {
  name: string;
  comment?: string;
  configId?: string;
  metadata?: Record<string, unknown>;
} & (
  | { dataType?: "NUMERIC"; value: number }
  | { dataType?: "CATEGORICAL" | "TEXT"; value: string }
  | { dataType: "BOOLEAN"; value: boolean | 0 | 1 }
);
export type Result = { scores: Score[] };
type MaybePromise<T> = T | Promise<T>;
export type Evaluate<C extends Config = Config> = (ctx: EvaluationContext<C>) => MaybePromise<Result>;
export type Prepare<C extends Config = Config> = (ctx: EvaluationContext<C>) => MaybePromise<string>;
export type ScoreResponse<C extends Config = Config> = (ctx: EvaluationContext<C>, text: string) => MaybePromise<Result>;
