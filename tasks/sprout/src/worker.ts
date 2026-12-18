import { parentPort } from "node:worker_threads";
import { doEval, type EvalOptions } from "./evaluator.ts";
import { evaluatorCode, type TransformCodeOptions } from "./transform.ts";

export type Fixture = { path: string; source: string; code: string | null; diagnostics: string[] };

export interface WorkerRequest {
  fixture: Fixture;
  compiled: boolean;
  evalOptions?: EvalOptions;
  transformOptions?: TransformCodeOptions;
}

parentPort!.on(
  "message",
  async ({ fixture, compiled, evalOptions, transformOptions }: WorkerRequest) => {
    try {
      const source = compiled ? fixture.code : fixture.source;
      if (source === null) throw new Error(fixture.diagnostics.join("\n"));
      (globalThis as any).__SNAP_EVALUATOR_MODE = compiled ? "forget" : undefined;
      const lowered = evaluatorCode(source, fixture.path, transformOptions);
      const result = await doEval(lowered, {
        ...evalOptions,
        instrumentCache: compiled ? evalOptions?.instrumentCache : false,
      });
      // Strip raw `steps` before structured-clone postMessage since Probe values
      // may hold non-cloneable symbols or functions.
      const { steps: _steps, ...cloneable } = result;
      parentPort!.postMessage(cloneable);
    } catch (error) {
      parentPort!.postMessage({ kind: "UnexpectedError", value: String(error), logs: [] });
    } finally {
      (globalThis as any).__SNAP_EVALUATOR_MODE = undefined;
    }
  },
);
