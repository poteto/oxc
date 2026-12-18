/**
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

import type { EvaluatorResult } from "./evaluator.ts";
import { diffOracleSteps } from "./oracle.ts";

export type SproutResult = { kind: "success"; value: string } | { kind: "invalid"; value: string };

export interface CompareOptions {
  /** Reject compiled results that perform cache writes on shallowly-equal unchanged re-renders. */
  assertNoOverInvalidation?: boolean;
}

function stringify(result: EvaluatorResult): string {
  return `(kind: ${result.kind}) ${result.value}${result.logs.length > 0 ? `\nlogs: [${result.logs.toString()}]` : ""}`;
}

export function findOverInvalidatedRenders(
  result: EvaluatorResult,
): Array<{ renderIndex: number; writes: number; slotsAllocated: number }> {
  const { cacheMetrics, renderParamsUnchanged } = result;
  if (cacheMetrics === undefined || renderParamsUnchanged === undefined) {
    return [];
  }
  const overInvalidated: Array<{ renderIndex: number; writes: number; slotsAllocated: number }> =
    [];
  const count = Math.min(cacheMetrics.renders.length, renderParamsUnchanged.length);
  for (let i = 1; i < count; i++) {
    const metrics = cacheMetrics.renders[i]!;
    if (renderParamsUnchanged[i] && metrics.writes > 0) {
      overInvalidated.push({
        renderIndex: i,
        writes: metrics.writes,
        slotsAllocated: metrics.slotsAllocated,
      });
    }
  }
  return overInvalidated;
}

export function compareResults(
  original: EvaluatorResult | null,
  compiled: EvaluatorResult,
  options: CompareOptions = {},
): SproutResult {
  if (compiled.kind === "UnexpectedError") {
    return { kind: "invalid", value: "Unexpected error in compiled runner\n" + compiled.value };
  }
  if (original?.kind === "UnexpectedError") {
    return { kind: "invalid", value: "Unexpected error in original runner\n" + original.value };
  }
  if (
    original !== null
    && (original.kind !== compiled.kind
      || original.value !== compiled.value
      || original.logs.length !== compiled.logs.length
      || original.logs.some((value, index) => value !== compiled.logs[index]))
  ) {
    return {
      kind: "invalid",
      value: `Found differences in evaluator results\nOriginal (expected):\n${stringify(original)}\nCompiled:\n${stringify(compiled)}`,
    };
  }
  if (original?.steps !== undefined && compiled.steps !== undefined) {
    const stepDiff = diffOracleSteps(original.steps, compiled.steps);
    if (stepDiff !== null) {
      return {
        kind: "invalid",
        value: `Found differences in multi-render oracle trace\n${stepDiff}`,
      };
    }
  }
  if (options.assertNoOverInvalidation) {
    const overInvalidated = findOverInvalidatedRenders(compiled);
    if (overInvalidated.length > 0) {
      const detail = overInvalidated
        .map((entry) => `render[${entry.renderIndex}]: ${entry.writes} cache writes`)
        .join(", ");
      return {
        kind: "invalid",
        value: `Detected memo cache over-invalidation on unchanged shallowly-equal re-renders: ${detail}`,
      };
    }
  }
  return { kind: "success", value: stringify(compiled) };
}
