import React from "react";

export interface ProbeRecord {
  value: unknown;
  rendered: boolean;
  renderCount: number;
  sameRefAsPrev: boolean | null;
  repr: string;
}

interface MountedProbeState {
  id: string;
  lastValue: unknown;
  renderCount: number;
  renderedInCurrentStep: boolean;
  prevCommittedValue: unknown;
  hasPrevCommittedValue: boolean;
  owner: object;
  mounted: boolean;
}

interface MountedCallbackState {
  id: string;
  fn: (...args: Array<unknown>) => unknown;
  owner: object;
  mounted: boolean;
}

export type OracleAction =
  | { type: "click"; testId?: string; selector?: string; text?: string }
  | { type: "change"; testId?: string; selector?: string; value: string }
  | { type: "invoke"; callbackId: string; args?: Array<unknown> };

export interface ActionSnapshot {
  action: OracleAction;
  kind: "return" | "exception";
  value: unknown;
  htmlAfter: string;
  probesAfter: Record<string, ProbeRecord>;
}

export interface OracleStepSnapshot {
  renderIndex: number;
  html: string;
  probes: Record<string, ProbeRecord>;
  actions: Array<ActionSnapshot>;
}

class OracleRegistry {
  readonly probes = new Map<string, MountedProbeState>();
  readonly callbacks = new Map<string, MountedCallbackState>();
  active = false;

  reset(): void {
    this.probes.clear();
    this.callbacks.clear();
    this.active = false;
  }

  beginCollection(): void {
    this.probes.clear();
    this.callbacks.clear();
    this.active = true;
  }

  beginStep(): void {
    for (const state of this.probes.values()) {
      state.renderedInCurrentStep = false;
    }
  }

  recordProbeRender(id: string, value: unknown, owner: object): void {
    const existing = this.probes.get(id);
    if (existing === undefined) {
      this.probes.set(id, {
        id,
        lastValue: value,
        renderCount: 1,
        renderedInCurrentStep: true,
        prevCommittedValue: undefined,
        hasPrevCommittedValue: false,
        owner,
        mounted: true,
      });
    } else {
      existing.lastValue = value;
      existing.renderCount++;
      existing.renderedInCurrentStep = true;
      existing.owner = owner;
      existing.mounted = true;
    }
  }

  setProbeMounted(id: string, owner: object, mounted: boolean): void {
    const state = this.probes.get(id);
    if (state?.owner === owner) state.mounted = mounted;
  }

  registerCallback(
    id: string,
    fn: (...args: Array<unknown>) => unknown,
    owner: object = this,
  ): void {
    this.callbacks.set(id, { id, fn, owner, mounted: true });
  }

  setCallbackMounted(id: string, owner: object, mounted: boolean): void {
    const state = this.callbacks.get(id);
    if (state?.owner === owner) state.mounted = mounted;
  }

  getCallback(id: string): ((...args: Array<unknown>) => unknown) | undefined {
    const state = this.callbacks.get(id);
    return state?.mounted ? state.fn : undefined;
  }

  /**
   * Captures all currently mounted `<Probe>` values for the completed render
   * step. When React skips re-rendering a memoized `<Probe>` element, its last
   * committed value is carried forward with `rendered: false` and
   * `sameRefAsPrev: true`.
   */
  snapshotProbes(advanceCommitted: boolean): Record<string, ProbeRecord> {
    const snapshot: Record<string, ProbeRecord> = {};
    for (const [id, state] of this.probes.entries()) {
      if (!state.mounted) continue;
      const sameRefAsPrev = state.hasPrevCommittedValue
        ? Object.is(state.prevCommittedValue, state.lastValue)
        : null;
      snapshot[id] = {
        value: state.lastValue,
        repr: formatValueWithObjectIs(state.lastValue),
        rendered: state.renderedInCurrentStep,
        renderCount: state.renderCount,
        sameRefAsPrev,
      };
      if (advanceCommitted) {
        state.prevCommittedValue = state.lastValue;
        state.hasPrevCommittedValue = true;
      }
    }
    return snapshot;
  }
}

export const oracleRegistry = new OracleRegistry();

/**
 * Records a JS value during render for deep `Object.is` comparison across
 * uncompiled and compiled lanes, preserving `-0` vs `+0`, `NaN`, symbols,
 * `RegExp.lastIndex`, and object identity.
 */
export function Probe({
  id = "default",
  value,
  children,
}: {
  id?: string;
  value: unknown;
  children?: React.ReactNode;
}): React.ReactElement | null {
  "use no memo";
  const [owner] = React.useState(() => ({}));
  oracleRegistry.recordProbeRender(id, value, owner);
  React.useEffect(() => {
    oracleRegistry.setProbeMounted(id, owner, true);
    return () => oracleRegistry.setProbeMounted(id, owner, false);
  }, [id, owner]);
  if (children !== undefined) {
    return React.createElement(React.Fragment, null, children);
  }
  return null;
}

/**
 * Registers a callback produced during render so the multi-render oracle can
 * invoke it across prop transitions to detect stale closures.
 */
export function CallbackProbe({
  id = "default",
  fn,
}: {
  id?: string;
  fn: (...args: Array<unknown>) => unknown;
}): null {
  "use no memo";
  const [owner] = React.useState(() => ({}));
  oracleRegistry.registerCallback(id, fn, owner);
  React.useEffect(() => {
    oracleRegistry.setCallbackMounted(id, owner, true);
    return () => oracleRegistry.setCallbackMounted(id, owner, false);
  }, [id, owner]);
  return null;
}

export function registerCallback(id: string, fn: (...args: Array<unknown>) => unknown): void {
  oracleRegistry.registerCallback(id, fn);
}

/**
 * Formats a JS value while preserving distinctions lost by `JSON.stringify`,
 * including `-0` vs `+0`, `NaN`, `Infinity`, `Symbol`, `bigint`, and `RegExp.lastIndex`.
 */
export function formatValueWithObjectIs(value: unknown, seen = new Set<object>()): string {
  if (Object.is(value, -0)) return "-0";
  if (value === null) return "null";
  if (value === undefined) return "undefined";
  if (typeof value === "number") return String(value);
  if (typeof value === "bigint") return `${value}n`;
  if (typeof value === "boolean") return String(value);
  if (typeof value === "string") return JSON.stringify(value);
  if (typeof value === "symbol") return value.toString();
  if (typeof value === "function") return "[Function]";
  if (typeof value !== "object") return "undefined";

  if (seen.has(value)) return "[Circular]";
  seen.add(value);
  try {
    if (value instanceof Date) {
      return `Date(${formatValueWithObjectIs(value.getTime())})`;
    }
    if (value instanceof RegExp) {
      return `RegExp(/${value.source}/${value.flags}, lastIndex=${value.lastIndex})`;
    }
    if (Array.isArray(value)) {
      return `[${value.map((item) => formatValueWithObjectIs(item, seen)).join(", ")}]`;
    }
    if (value instanceof Map) {
      const entries = Array.from(value.entries()).map(
        ([k, v]) => `${formatValueWithObjectIs(k, seen)} => ${formatValueWithObjectIs(v, seen)}`,
      );
      return `Map{${entries.join(", ")}}`;
    }
    if (value instanceof Set) {
      const entries = Array.from(value.values()).map((v) => formatValueWithObjectIs(v, seen));
      return `Set{${entries.join(", ")}}`;
    }
    if (React.isValidElement(value)) {
      return `ReactElement(${String(value.type)}, ${formatValueWithObjectIs(value.props, seen)})`;
    }
    const entries = Object.keys(value)
      .sort()
      .map(
        (key) =>
          `${JSON.stringify(key)}: ${formatValueWithObjectIs((value as Record<string, unknown>)[key], seen)}`,
      );
    return `{${entries.join(", ")}}`;
  } finally {
    seen.delete(value);
  }
}

/**
 * Deep structural equality using `Object.is` at every leaf. Returns `null` when
 * equal, or a concise mismatch description naming the diverging path.
 */
export function diffValuesObjectIs(
  expected: unknown,
  actual: unknown,
  path = "value",
  seen = new WeakMap<object, WeakSet<object>>(),
): string | null {
  if (Object.is(expected, actual)) return null;
  if (typeof expected === "function" && typeof actual === "function") {
    return null;
  }
  if (
    typeof expected !== "object"
    || expected === null
    || typeof actual !== "object"
    || actual === null
  ) {
    return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
  }

  let paired = seen.get(expected);
  if (paired?.has(actual)) return null;
  if (paired === undefined) {
    paired = new WeakSet();
    seen.set(expected, paired);
  }
  paired.add(actual);

  if (expected instanceof Date || actual instanceof Date) {
    if (!(expected instanceof Date) || !(actual instanceof Date)) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    return Object.is(expected.getTime(), actual.getTime())
      ? null
      : `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
  }

  if (expected instanceof RegExp || actual instanceof RegExp) {
    if (!(expected instanceof RegExp) || !(actual instanceof RegExp)) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    if (
      expected.source !== actual.source
      || expected.flags !== actual.flags
      || expected.lastIndex !== actual.lastIndex
    ) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    return null;
  }

  if (Array.isArray(expected) || Array.isArray(actual)) {
    if (!Array.isArray(expected) || !Array.isArray(actual)) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    if (expected.length !== actual.length) {
      return `${path}.length: expected ${expected.length}, got ${actual.length}`;
    }
    for (let i = 0; i < expected.length; i++) {
      const diff = diffValuesObjectIs(expected[i], actual[i], `${path}[${i}]`, seen);
      if (diff !== null) return diff;
    }
    return null;
  }

  if (expected instanceof Map || actual instanceof Map) {
    if (!(expected instanceof Map) || !(actual instanceof Map)) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    if (expected.size !== actual.size) {
      return `${path}.size: expected ${expected.size}, got ${actual.size}`;
    }
    const expEntries = Array.from(expected.entries());
    const actEntries = Array.from(actual.entries());
    for (let i = 0; i < expEntries.length; i++) {
      const keyDiff = diffValuesObjectIs(
        expEntries[i]![0],
        actEntries[i]![0],
        `${path}.key[${i}]`,
        seen,
      );
      if (keyDiff !== null) return keyDiff;
      const valDiff = diffValuesObjectIs(
        expEntries[i]![1],
        actEntries[i]![1],
        `${path}.val[${i}]`,
        seen,
      );
      if (valDiff !== null) return valDiff;
    }
    return null;
  }

  if (expected instanceof Set || actual instanceof Set) {
    if (!(expected instanceof Set) || !(actual instanceof Set)) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    if (expected.size !== actual.size) {
      return `${path}.size: expected ${expected.size}, got ${actual.size}`;
    }
    const expVals = Array.from(expected.values());
    const actVals = Array.from(actual.values());
    for (let i = 0; i < expVals.length; i++) {
      const diff = diffValuesObjectIs(expVals[i], actVals[i], `${path}.entry[${i}]`, seen);
      if (diff !== null) return diff;
    }
    return null;
  }

  if (React.isValidElement(expected) || React.isValidElement(actual)) {
    if (!React.isValidElement(expected) || !React.isValidElement(actual)) {
      return `${path}: expected ${formatValueWithObjectIs(expected)}, got ${formatValueWithObjectIs(actual)}`;
    }
    if (expected.type !== actual.type) {
      return `${path}.type: expected ${String(expected.type)}, got ${String(actual.type)}`;
    }
    if (!Object.is(expected.key, actual.key)) {
      return `${path}.key: expected ${formatValueWithObjectIs(expected.key)}, got ${formatValueWithObjectIs(actual.key)}`;
    }
    return diffValuesObjectIs(expected.props, actual.props, `${path}.props`, seen);
  }

  const expObj = expected as Record<string, unknown>;
  const actObj = actual as Record<string, unknown>;
  const keysA = Object.keys(expObj).sort();
  const keysB = Object.keys(actObj).sort();
  if (keysA.length !== keysB.length) {
    return `${path} keys: expected [${keysA.join(", ")}], got [${keysB.join(", ")}]`;
  }
  for (let i = 0; i < keysA.length; i++) {
    if (keysA[i] !== keysB[i]) {
      return `${path} keys: expected [${keysA.join(", ")}], got [${keysB.join(", ")}]`;
    }
    const key = keysA[i]!;
    const diff = diffValuesObjectIs(expObj[key], actObj[key], `${path}.${key}`, seen);
    if (diff !== null) return diff;
  }
  return null;
}

export function deepObjectIsEqual(expected: unknown, actual: unknown): boolean {
  return diffValuesObjectIs(expected, actual) === null;
}

export function diffProbeSnapshots(
  expected: Record<string, ProbeRecord>,
  actual: Record<string, ProbeRecord>,
  prefix: string,
): string | null {
  const keysA = Object.keys(expected).sort();
  const keysB = Object.keys(actual).sort();
  if (keysA.length !== keysB.length || keysA.some((key, index) => key !== keysB[index])) {
    return `${prefix} probe ids: expected [${keysA.join(", ")}], got [${keysB.join(", ")}]`;
  }
  for (const key of keysA) {
    const diff = diffValuesObjectIs(
      expected[key]!.value,
      actual[key]!.value,
      `${prefix} probe[${JSON.stringify(key)}]`,
    );
    if (diff !== null) return diff;
    if (expected[key]!.repr !== actual[key]!.repr) {
      return `${prefix} probe[${JSON.stringify(key)}] at capture time: expected ${expected[key]!.repr}, got ${actual[key]!.repr}`;
    }
  }
  return null;
}

export function diffOracleSteps(
  expectedSteps: ReadonlyArray<OracleStepSnapshot>,
  actualSteps: ReadonlyArray<OracleStepSnapshot>,
): string | null {
  if (expectedSteps.length !== actualSteps.length) {
    return `render step count: expected ${expectedSteps.length}, got ${actualSteps.length}`;
  }
  for (let i = 0; i < expectedSteps.length; i++) {
    const exp = expectedSteps[i]!;
    const act = actualSteps[i]!;
    if (exp.html !== act.html) {
      return `render[${i}] html: expected ${JSON.stringify(exp.html)}, got ${JSON.stringify(act.html)}`;
    }
    const probeDiff = diffProbeSnapshots(exp.probes, act.probes, `render[${i}]`);
    if (probeDiff !== null) return probeDiff;

    if (exp.actions.length !== act.actions.length) {
      return `render[${i}] action count: expected ${exp.actions.length}, got ${act.actions.length}`;
    }
    for (let j = 0; j < exp.actions.length; j++) {
      const expAct = exp.actions[j]!;
      const actAct = act.actions[j]!;
      if (expAct.kind !== actAct.kind) {
        return `render[${i}].action[${j}] kind: expected ${expAct.kind} (${formatValueWithObjectIs(expAct.value)}), got ${actAct.kind} (${formatValueWithObjectIs(actAct.value)})`;
      }
      const valDiff = diffValuesObjectIs(
        expAct.value,
        actAct.value,
        `render[${i}].action[${j}].value`,
      );
      if (valDiff !== null) return valDiff;
      if (expAct.htmlAfter !== actAct.htmlAfter) {
        return `render[${i}].action[${j}] html: expected ${JSON.stringify(expAct.htmlAfter)}, got ${JSON.stringify(actAct.htmlAfter)}`;
      }
      const afterProbeDiff = diffProbeSnapshots(
        expAct.probesAfter,
        actAct.probesAfter,
        `render[${i}].action[${j}]`,
      );
      if (afterProbeDiff !== null) return afterProbeDiff;
    }
  }
  return null;
}
