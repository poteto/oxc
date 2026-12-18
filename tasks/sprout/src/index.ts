/**
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

import { doEval, type EvalOptions, type EvaluatorResult } from "./evaluator.ts";
import { compareResults, type CompareOptions, type SproutResult } from "./results.ts";

export { type SproutResult } from "./results.ts";

export interface RunSproutOptions extends EvalOptions, CompareOptions {}

export async function runSprout(
  originalCode: string,
  compiledCode: string,
  options: RunSproutOptions = {},
): Promise<SproutResult> {
  const { assertNoOverInvalidation, ...evalOptions } = options;
  let compiled: EvaluatorResult;
  try {
    (globalThis as any).__SNAP_EVALUATOR_MODE = "forget";
    compiled = await doEval(compiledCode, evalOptions);
  } finally {
    (globalThis as any).__SNAP_EVALUATOR_MODE = undefined;
  }
  // Proxy cache instrumentation only applies to compiled `_c(size)` code.
  const originalEvalOptions: EvalOptions = { ...evalOptions, instrumentCache: false };
  const original = originalCode.includes("@disableNonForgetInSprout")
    ? null
    : await doEval(originalCode, originalEvalOptions);
  return compareResults(original, compiled, { assertNoOverInvalidation });
}
