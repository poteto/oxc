import React from "react";

const MAX_PERTURB_DEPTH = 4;

function isPlainObject(value: unknown): value is Record<string | symbol, unknown> {
  if (typeof value !== "object" || value === null) return false;
  if (React.isValidElement(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

/**
 * Deterministically perturbs a JS value while preserving its runtime shape and
 * types so single-render fixtures can exercise cache invalidation without
 * breaking property lookups or array indexing.
 */
export function perturbValue(
  value: unknown,
  depth = 0,
  seen = new WeakMap<object, unknown>(),
): unknown {
  if (value === null || value === undefined) return value;
  switch (typeof value) {
    case "number":
      if (Number.isNaN(value)) return 1;
      if (!Number.isFinite(value)) return 0;
      if (Object.is(value, -0)) return 1;
      if (value === -1) return -2;
      return value + 1;
    case "bigint":
      return value === -1n ? -2n : value + 1n;
    case "boolean":
      return !value;
    case "string":
      return value.length === 0 ? "perturbed" : `${value}_1`;
    case "symbol":
    case "function":
      return value;
    case "object": {
      if (depth >= MAX_PERTURB_DEPTH) return value;
      if (seen.has(value)) return seen.get(value);
      if (Array.isArray(value)) {
        const out: Array<unknown> = [];
        seen.set(value, out);
        for (let i = 0; i < value.length; i++) {
          out.push(perturbValue(value[i], depth + 1, seen));
        }
        return out;
      }
      if (value instanceof Date) {
        const next = new Date(value.getTime() + 1000);
        seen.set(value, next);
        return next;
      }
      if (value instanceof Map) {
        const next = new Map<unknown, unknown>();
        seen.set(value, next);
        for (const [k, v] of value.entries()) {
          next.set(k, perturbValue(v, depth + 1, seen));
        }
        return next;
      }
      if (value instanceof Set) {
        const next = new Set<unknown>();
        seen.set(value, next);
        for (const v of value.values()) {
          next.add(perturbValue(v, depth + 1, seen));
        }
        return next;
      }
      if (isPlainObject(value)) {
        const proto = Object.getPrototypeOf(value);
        const out: Record<string | symbol, unknown> = proto === null ? Object.create(null) : {};
        seen.set(value, out);
        for (const key of Object.keys(value)) {
          const desc = Object.getOwnPropertyDescriptor(value, key);
          if (desc === undefined) continue;
          if ("value" in desc) {
            out[key] = perturbValue(desc.value, depth + 1, seen);
          } else {
            Object.defineProperty(out, key, desc);
          }
        }
        return out;
      }
      return value;
    }
  }
}

export function perturbParams(params: ReadonlyArray<unknown>): Array<unknown> {
  return params.map((param) => perturbValue(param));
}

/**
 * Builds the deterministic 4-render perturbation sequence for a single-render
 * fixture's argument tuple:
 * - render 0: initial mount (`p0`)
 * - render 1: unchanged repeat (`p0`) — exercises memo cache hits
 * - render 2: perturbed (`perturb(p0)`) — exercises cache invalidation
 * - render 3: revisit initial (`p0`) — exercises return-to-initial invalidation
 */
export function buildPerturbationSequence(
  initialParams: ReadonlyArray<unknown>,
): Array<Array<unknown>> {
  const base = [...initialParams];
  const perturbed = perturbParams(base);
  return [base, base, perturbed, base];
}

/**
 * React-style shallow equality using `Object.is` on primitives and top-level
 * plain-object / array properties.
 */
export function shallowEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || a === null || typeof b !== "object" || b === null) {
    return false;
  }
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!Object.is(a[i], b[i])) return false;
    }
    return true;
  }
  if (!isPlainObject(a) || !isPlainObject(b)) return false;
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) {
    if (!Object.hasOwn(b, key) || !Object.is(a[key], b[key])) return false;
  }
  return true;
}

export function shallowEqualParams(a: ReadonlyArray<unknown>, b: ReadonlyArray<unknown>): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (!shallowEqual(a[i], b[i])) return false;
  }
  return true;
}
