import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { extname, relative, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { parseArgs } from "node:util";
import { Worker } from "node:worker_threads";

import { exclusion } from "./selection.ts";
import { compareResults, findOverInvalidatedRenders } from "./results.ts";
import {
  ensureOxcTransformer,
  type JsxRuntimeMode,
  type Lowerer,
  type TransformCodeOptions,
} from "./transform.ts";
import type { EvalOptions, EvaluatorResult } from "./evaluator.ts";
import type { Fixture } from "./worker.ts";

const root = resolve(import.meta.dirname, "../../..");
const fixturesRoot = resolve(root, "crates/oxc_react_compiler/fixtures");
const extensions = new Set([".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".mts", ".cts"]);
const { values } = parseArgs({
  options: {
    filter: { type: "string" },
    perturb: { type: "boolean", default: false },
    "strict-mode": { type: "boolean", default: false },
    "check-cache": { type: "boolean", default: false },
    lowerer: { type: "string", default: "babel" },
    "jsx-runtime": { type: "string", default: "automatic" },
  },
});

const lowererArg = values.lowerer;
if (lowererArg !== "babel" && lowererArg !== "oxc" && lowererArg !== "both") {
  throw new Error(`Invalid --lowerer value "${lowererArg}"; expected "babel", "oxc", or "both"`);
}
const jsxRuntimeArg = values["jsx-runtime"];
if (jsxRuntimeArg !== "automatic" && jsxRuntimeArg !== "classic") {
  throw new Error(
    `Invalid --jsx-runtime value "${jsxRuntimeArg}"; expected "automatic" or "classic"`,
  );
}
const lowerers: Array<Lowerer> = lowererArg === "both" ? ["babel", "oxc"] : [lowererArg];
const jsxRuntime: JsxRuntimeMode = jsxRuntimeArg;
const { perturb } = values;
const strictMode = values["strict-mode"];
const checkCache = values["check-cache"];

const startTime = performance.now();
const inputs: Array<{ path: string; source: string }> = [];
const excluded = new Map<string, number>();

for (const entry of readdirSync(fixturesRoot, { recursive: true, withFileTypes: true })) {
  if (!entry.isFile() || !extensions.has(extname(entry.name))) continue;
  const filename = resolve(entry.parentPath, entry.name);
  const path = relative(fixturesRoot, filename).replaceAll("\\", "/");
  if (values.filter && !path.includes(values.filter)) continue;
  const source = readFileSync(filename, "utf8").replaceAll(/\r\n?/g, "\n");
  const reason = exclusion(path, source, { perturb, strictMode, lowerers });
  if (reason !== null) {
    excluded.set(reason, (excluded.get(reason) ?? 0) + 1);
    if (values.filter) process.stdout.write(`EXCLUDED ${path}: ${reason}\n`);
  } else {
    inputs.push({ path, source });
  }
}
inputs.sort((a, b) => a.path.localeCompare(b.path));
if (inputs.length === 0) throw new Error("No runnable fixtures selected");

const compilation = spawnSync(
  "cargo",
  ["run", "--quiet", "-p", "oxc_sprout", "--profile", "coverage"],
  {
    cwd: root,
    input: inputs.map((input) => JSON.stringify(input)).join("\n") + "\n",
    encoding: "utf8",
    maxBuffer: 128 * 1024 * 1024,
  },
);
if (compilation.stderr) process.stderr.write(compilation.stderr);
if (compilation.error) throw compilation.error;
if (compilation.status !== 0) throw new Error("Sprout compilation bridge failed");
const fixtures: Array<Fixture> = compilation.stdout
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line));
if (fixtures.length !== inputs.length) throw new Error("Compilation bridge omitted fixtures");

// Build the native oxc_transform_napi binary once sequentially before spawning workers.
if (lowerers.includes("oxc")) {
  ensureOxcTransformer();
}

const evalOptions: EvalOptions = {
  perturb,
  strictMode,
  instrumentCache: checkCache,
};

let cursor = 0;
let passed = 0;
let failed = 0;
let cacheFixturesWithMemo = 0;
let unchangedRendersTotal = 0;
let unchangedRendersZeroWrites = 0;
let overInvalidatedFixtures = 0;

async function runWorker(): Promise<void> {
  // Each (lowerer, lane) pair gets its own Worker so React's module-level
  // warning deduplication cache and dispatcher globals stay isolated and see
  // fixtures in identical order.
  const laneWorkers = lowerers.map((lowerer) => ({
    lowerer,
    original: new Worker(new URL("./worker.ts", import.meta.url)),
    compiled: new Worker(new URL("./worker.ts", import.meta.url)),
  }));
  function evaluate(
    worker: Worker,
    fixture: Fixture,
    isCompiled: boolean,
    transformOptions: TransformCodeOptions,
  ): Promise<EvaluatorResult> {
    return new Promise((done, reject) => {
      const finish = (result: EvaluatorResult) => {
        clearTimeout(timer);
        worker.removeAllListeners("message");
        worker.removeAllListeners("error");
        done(result);
      };
      const timer = setTimeout(
        () => reject(new Error(`Evaluation timed out: ${fixture.path}`)),
        10_000,
      );
      worker.once("message", finish);
      worker.once("error", (error) => {
        clearTimeout(timer);
        reject(error);
      });
      worker.postMessage({ fixture, compiled: isCompiled, evalOptions, transformOptions });
    });
  }
  try {
    while (cursor < fixtures.length) {
      const fixture = fixtures[cursor++]!;
      const skipOriginal = fixture.source.includes("@disableNonForgetInSprout");
      // oxlint-disable-next-line no-await-in-loop -- Each worker must finish its fixture before accepting another.
      const laneOutcomes = await Promise.all(
        laneWorkers.map(async ({ lowerer, original, compiled }) => {
          const transformOptions: TransformCodeOptions = { lowerer, jsxRuntime };
          const [originalResult, compiledResult] = await Promise.all([
            skipOriginal ? null : evaluate(original, fixture, false, transformOptions),
            evaluate(compiled, fixture, true, transformOptions),
          ]);
          return { lowerer, originalResult, compiledResult };
        }),
      );

      let fixtureOk = true;
      let lastValue = "";
      let firstLaneCompiled: EvaluatorResult | null = null;
      for (const { lowerer, originalResult, compiledResult } of laneOutcomes) {
        const result = compareResults(originalResult, compiledResult);
        if (result.kind !== "success") {
          fixtureOk = false;
          process.stderr.write(`FAIL [${lowerer}] ${fixture.path}\n${result.value}\n\n`);
          break;
        }
        // When running both lowerers, assert cross-lowerer behavioral agreement too.
        if (firstLaneCompiled !== null) {
          const cross = compareResults(firstLaneCompiled, compiledResult);
          if (cross.kind !== "success") {
            fixtureOk = false;
            process.stderr.write(`FAIL [babel vs oxc] ${fixture.path}\n${cross.value}\n\n`);
            break;
          }
        } else {
          firstLaneCompiled = compiledResult;
        }
        lastValue = result.value;

        if (checkCache && lowerer === lowerers[0]) {
          const { cacheMetrics, renderParamsUnchanged } = compiledResult;
          if (cacheMetrics && cacheMetrics.totalCacheCalls > 0) {
            cacheFixturesWithMemo++;
            if (renderParamsUnchanged) {
              const over = findOverInvalidatedRenders(compiledResult);
              const count = Math.min(cacheMetrics.renders.length, renderParamsUnchanged.length);
              for (let i = 1; i < count; i++) {
                if (renderParamsUnchanged[i]) {
                  unchangedRendersTotal++;
                  if (cacheMetrics.renders[i]!.writes === 0) {
                    unchangedRendersZeroWrites++;
                  }
                }
              }
              if (over.length > 0) {
                overInvalidatedFixtures++;
              }
            }
          }
        }
      }
      if (fixtureOk) {
        passed++;
        if (values.filter) process.stdout.write(`PASS ${fixture.path}\n${lastValue}\n`);
      } else {
        failed++;
      }
    }
  } finally {
    await Promise.all(
      laneWorkers.flatMap(({ original, compiled }) => [original.terminate(), compiled.terminate()]),
    );
  }
}

const workerPairs = Math.min(
  perturb || lowerers.includes("oxc") ? 4 : 2,
  availableParallelism(),
  fixtures.length,
);
await Promise.all(Array.from({ length: workerPairs }, runWorker));

const elapsedSec = ((performance.now() - startTime) / 1000).toFixed(2);
const modeTags: Array<string> = [];
if (perturb) modeTags.push("perturb");
if (strictMode) modeTags.push("strict-mode");
if (checkCache) modeTags.push("check-cache");
if (lowererArg !== "babel") modeTags.push(`lowerer=${lowererArg}`);
const modeSuffix = modeTags.length > 0 ? ` [${modeTags.join(", ")}]` : "";

process.stdout.write(
  `Sprout${modeSuffix}: ${passed} passed, ${failed} failed, ${[...excluded.values()].reduce((a, b) => a + b, 0)} excluded (${elapsedSec}s)\n`,
);
if (checkCache) {
  const hitRate =
    unchangedRendersTotal > 0
      ? ((unchangedRendersZeroWrites / unchangedRendersTotal) * 100).toFixed(1)
      : "n/a";
  process.stdout.write(
    `  Cache instrumentation: ${cacheFixturesWithMemo} memoized fixtures, ${unchangedRendersZeroWrites}/${unchangedRendersTotal} unchanged renders with 0 writes (${hitRate}%), ${overInvalidatedFixtures} fixtures with writes on unchanged renders\n`,
  );
}
for (const [reason, count] of [...excluded].sort(([a], [b]) => a.localeCompare(b))) {
  process.stdout.write(`  ${count}: ${reason}\n`);
}
if (failed > 0) process.exitCode = 1;
