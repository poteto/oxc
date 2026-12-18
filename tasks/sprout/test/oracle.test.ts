import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import { test } from "node:test";
import { types } from "node:util";

import { doEval } from "../src/evaluator.ts";
import { runSprout } from "../src/index.ts";
import { deepObjectIsEqual, diffValuesObjectIs, formatValueWithObjectIs } from "../src/oracle.ts";
import {
  buildPerturbationSequence,
  perturbParams,
  perturbValue,
  shallowEqualParams,
} from "../src/perturb.ts";
import { findOverInvalidatedRenders, type SproutResult } from "../src/results.ts";
import {
  ensureOxcTransformer,
  evaluatorCode,
  type TransformCodeOptions,
} from "../src/transform.ts";

const repoRoot = resolve(import.meta.dirname, "../../..");

interface CompiledCase {
  path: string;
  source: string;
  code: string | null;
  diagnostics: Array<string>;
}

function compileBatch(
  cases: ReadonlyArray<{ path: string; source: string }>,
): Map<string, CompiledCase> {
  const result = spawnSync(
    "cargo",
    ["run", "--quiet", "-p", "oxc_sprout", "--profile", "coverage"],
    {
      cwd: repoRoot,
      input: cases.map((item) => JSON.stringify(item)).join("\n") + "\n",
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
    },
  );
  if (result.stderr) process.stderr.write(result.stderr);
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`oxc_sprout failed with exit code ${result.status}`);
  }
  const map = new Map<string, CompiledCase>();
  for (const line of result.stdout.trim().split("\n")) {
    const parsed = JSON.parse(line) as CompiledCase;
    map.set(parsed.path, parsed);
  }
  return map;
}

function assertKnownHeadIssue(
  issueId: string,
  result: SproutResult,
  expectedPattern: RegExp,
): void {
  assert.equal(
    result.kind,
    "invalid",
    `Known HEAD issue "${issueId}" unexpectedly passed — promote it to a passing regression test! Output: ${result.value}`,
  );
  assert.match(result.value, expectedPattern);
}

// Inline TSX cases compiled once in a single oxc_sprout batch, followed sequentially
// by ensureOxcTransformer() so Cargo never races on `target/`.
const liveSources = [
  {
    path: "oracle-passing-memo.tsx",
    source: `
      import { Probe } from "shared-runtime";
      function Component({ x, label }: { x: number; label: string }) {
        const box = { doubled: x * 2, label };
        return (
          <div>
            <span>{box.doubled}:{box.label}</span>
            <Probe id="box" value={box} />
          </div>
        );
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ x: 1, label: "a" }],
        sequentialRenders: [
          { x: 1, label: "a" },
          { x: 1, label: "a" },
          { x: 2, label: "b" },
          { x: 1, label: "a" },
        ],
      };
    `,
  },
  {
    path: "oracle-conditional-probe.tsx",
    source: `
      import { Probe } from "shared-runtime";
      function Component({ show, val }: { show: boolean; val: number }) {
        const box = { val };
        return <div>{show ? <Probe id="cond" value={box}>shown:{val}</Probe> : "hidden"}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ show: true, val: 1 }],
        sequentialRenders: [
          { show: true, val: 1 },
          { show: false, val: 1 },
          { show: true, val: 2 },
        ],
      };
    `,
  },
  {
    path: "oracle-interactive-state-and-callbacks.tsx",
    source: `
      import { useEffect, useState } from "react";
      import { CallbackProbe, Probe } from "shared-runtime";
      function Component({ step, prefix }: { step: number; prefix: string }) {
        const [count, setCount] = useState(0);
        const [text, setText] = useState("init");
        useEffect(() => {
          console.log("effect-setup:" + prefix + ":" + count);
          return () => console.log("effect-cleanup:" + prefix + ":" + count);
        }, [prefix, count]);
        const handleClick = () => setCount((c) => c + step);
        const readClosure = (suffix: string) => prefix + ":" + step + ":" + count + ":" + text + ":" + suffix;
        const summary = { count, step, text };
        return (
          <div>
            <button data-testid="inc" onClick={handleClick}>inc</button>
            <input
              data-testid="txt"
              value={text}
              onChange={(e: { target: { value: string } }) => setText(e.target.value)}
            />
            <span data-testid="out">{prefix}:{count}:{text}</span>
            <Probe id="summary" value={summary} />
            <CallbackProbe id="read" fn={readClosure} />
          </div>
        );
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ step: 1, prefix: "p0" }],
        sequentialRenders: [
          { step: 1, prefix: "p0" },
          { step: 1, prefix: "p0" },
          { step: 10, prefix: "p1" },
          { step: 1, prefix: "p0" },
        ],
      };
    `,
  },
  {
    path: "oracle-strict-mode-component.tsx",
    source: `
      import { useEffect, useState } from "react";
      import { Probe } from "shared-runtime";
      function Component({ n }: { n: number }) {
        const [clicks, setClicks] = useState(() => n * 10);
        useEffect(() => {
          console.log("mount-or-update:" + n);
          return () => console.log("cleanup:" + n);
        }, [n]);
        const derived = { n, clicks, total: n + clicks };
        return (
          <div>
            <button data-testid="bump" onClick={() => setClicks((c) => c + 1)}>bump</button>
            <span>{derived.total}</span>
            <Probe id="derived" value={derived} />
          </div>
        );
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ n: 1 }],
        sequentialRenders: [{ n: 1 }, { n: 1 }, { n: 2 }, { n: 1 }],
      };
    `,
  },
  {
    path: "oracle-oxc-ts-jsx-features.tsx",
    source: `
      import type { ReactNode } from "react";
      import { Probe } from "shared-runtime";
      enum Mode {
        Alpha = "A",
        Beta = "B",
      }
      interface ItemProps {
        mode: Mode;
        items: Array<number>;
      }
      function Component(props: ItemProps): ReactNode {
        const { mode, items } = props;
        const spread = { "data-mode": mode as string };
        const rendered = items.map((n, idx) => (
          <li {...spread} key={idx}>
            {mode}:{n * 2}
          </li>
        ));
        return (
          <>
            <ul data-count={items.length}>{rendered}</ul>
            <Probe id="meta" value={{ mode, len: items.length }} />
          </>
        );
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ mode: Mode.Alpha, items: [1, 2] }],
        sequentialRenders: [
          { mode: Mode.Alpha, items: [1, 2] },
          { mode: Mode.Alpha, items: [1, 2] },
          { mode: Mode.Beta, items: [3, 4, 5] },
          { mode: Mode.Alpha, items: [1, 2] },
        ],
      };
    `,
  },
  {
    path: "oracle-new-regexp-control.tsx",
    source: `
      function Component({ str }: { str: string }) {
        const re = new RegExp("(\\\\d+)", "g");
        const m = re.exec(str);
        return <div>{m ? m[1] : "none"}:{re.lastIndex}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ str: "12" }],
        sequentialRenders: [{ str: "12" }, { str: "12" }, { str: "34" }, { str: "12" }],
      };
    `,
  },
  {
    path: "known-issue-regexp-global-exec.tsx",
    source: `
      function Component({ str }: { str: string }) {
        const re = /(\\d+)/g;
        const m = re.exec(str);
        return <div>{m ? m[1] : "none"}:{re.lastIndex}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ str: "12" }],
        sequentialRenders: [{ str: "12" }, { str: "12" }, { str: "34" }, { str: "12" }],
      };
    `,
  },
  {
    path: "known-issue-regexp-sticky.tsx",
    source: `
      function Component({ str }: { str: string }) {
        const re = /foo/y;
        return <div>{String(re.test(str))}:{re.lastIndex}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ str: "foo" }],
        sequentialRenders: [{ str: "foo" }, { str: "foo!" }, { str: "foo" }],
      };
    `,
  },
  {
    path: "known-issue-regexp-closure.tsx",
    source: `
      import { CallbackProbe } from "shared-runtime";
      function Component({ str }: { str: string }) {
        const re = /foo/g;
        const check = () => re.test(str);
        return <div>ready<CallbackProbe id="check" fn={check} /></div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ str: "foo" }],
        sequentialRenders: [{ str: "foo" }, { str: "foo" }],
      };
    `,
  },
  {
    path: "known-issue-neg-zero-probe.tsx",
    source: `
      import { Probe } from "shared-runtime";
      function Component({ x }: { x: number }) {
        const box = { val: x };
        return (
          <div>
            {String(x)}
            <Probe id="box" value={box} />
          </div>
        );
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ x: 0 }],
        sequentialRenders: [{ x: 0 }, { x: -0 }, { x: 0 }, { x: -0 }],
      };
    `,
  },
  {
    path: "known-issue-nan-overinvalidation.tsx",
    source: `
      function Component({ x, label }: { x: number; label: string }) {
        const box = { x, label };
        return <div>{String(box.x)}:{box.label}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ x: NaN, label: "a" }],
        sequentialRenders: [
          { x: NaN, label: "a" },
          { x: NaN, label: "a" },
          { x: NaN, label: "a" },
        ],
      };
    `,
  },
  {
    path: "known-issue-sentinel-collision.tsx",
    source: `
      import { Probe } from "shared-runtime";
      function Component({ x }: { x: unknown }) {
        const box = { val: x };
        return (
          <div>
            {typeof box}:{String(box.val)}
            <Probe id="box" value={box} />
          </div>
        );
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ x: Symbol.for("react.memo_cache_sentinel") }],
        sequentialRenders: [
          { x: Symbol.for("react.memo_cache_sentinel") },
          { x: "hello" },
          { x: Symbol.for("react.memo_cache_sentinel") },
        ],
      };
    `,
  },
  {
    path: "known-issue-phi-signed-zero.tsx",
    source: `
      function Component({ neg }: { neg: boolean }) {
        const z = neg ? -0 : 0;
        return <div>{String(1 / z)}:{String(Object.is(z, -0))}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ neg: false }],
        sequentialRenders: [{ neg: false }, { neg: true }, { neg: false }],
      };
    `,
  },
  {
    path: "known-issue-labeled-break-from-switch.tsx",
    source: `
      function Component({ nums }: { nums: Array<number> }) {
        const out: Array<number> = [];
        let i = 0;
        loop: while (i < nums.length) {
          const n = nums[i++]!;
          switch (n) {
            case 0:
              break loop;
            case 1:
              out.push(10);
              break;
            default:
              out.push(n);
          }
          out.push(99);
        }
        return <div>{out.join(",")}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ nums: [1, 0, 2] }],
        sequentialRenders: [{ nums: [1, 0, 2] }, { nums: [2, 1] }, { nums: [0, 1] }],
      };
    `,
  },
  {
    path: "known-issue-shadowed-symbol.tsx",
    source: `
      const Symbol = { for: (_s: string) => "FAKE_SENTINEL" };
      function Component({ a }: { a: number }) {
        const staticEl = <span>static</span>;
        return <div>{staticEl}|{Symbol.for("x")}|{a}</div>;
      }
      export const FIXTURE_ENTRYPOINT = {
        fn: Component,
        params: [{ a: 1 }],
        sequentialRenders: [{ a: 1 }, { a: 2 }, { a: 1 }],
      };
    `,
  },
] as const;

const compiledCases = compileBatch(liveSources);
ensureOxcTransformer();

function getCompiled(path: string): { source: string; code: string } {
  const entry = compiledCases.get(path);
  assert.ok(entry !== undefined, `Missing compiled case ${path}`);
  assert.ok(entry.code !== null, `Compilation failed for ${path}: ${entry.diagnostics.join("\n")}`);
  return { source: entry.source, code: entry.code };
}

// ============================================================================
// 1. Multi-render prop perturbation unit & end-to-end tests
// ============================================================================

void test("perturbValue deterministically perturbs primitives, collections, cycles, and preserves shapes", () => {
  assert.equal(perturbValue(0), 1);
  assert.equal(perturbValue(-0), 1);
  assert.equal(perturbValue(-1), -2);
  assert.equal(perturbValue(41), 42);
  assert.equal(perturbValue(NaN), 1);
  assert.equal(perturbValue(Infinity), 0);
  assert.equal(perturbValue(5n), 6n);
  assert.equal(perturbValue(-1n), -2n);
  assert.equal(perturbValue(true), false);
  assert.equal(perturbValue(false), true);
  assert.equal(perturbValue(""), "perturbed");
  assert.equal(perturbValue("abc"), "abc_1");
  assert.equal(perturbValue(null), null);
  assert.equal(perturbValue(undefined), undefined);

  const sym = Symbol("keep");
  assert.equal(perturbValue(sym), sym);

  const fn = () => 1;
  assert.equal(perturbValue(fn), fn);

  const arr = [1, "x", true];
  const nextArr = perturbValue(arr) as Array<unknown>;
  assert.deepEqual(nextArr, [2, "x_1", false]);
  assert.notEqual(nextArr, arr);

  const nullProto = Object.assign(Object.create(null), { a: 1, b: "k" });
  const nextNullProto = perturbValue(nullProto) as Record<string, unknown>;
  assert.equal(Object.getPrototypeOf(nextNullProto), null);
  assert.equal(nextNullProto.a, 2);
  assert.equal(nextNullProto.b, "k_1");

  const map = new Map([["k", 10]]);
  const nextMap = perturbValue(map) as Map<string, number>;
  assert.equal(nextMap.get("k"), 11);

  const set = new Set([1, 2]);
  assert.deepEqual(Array.from(perturbValue(set) as Set<number>), [2, 3]);

  const date = new Date(5000);
  assert.equal((perturbValue(date) as Date).getTime(), 6000);

  class Custom {
    id = 7;
  }
  const custom = new Custom();
  assert.equal(perturbValue(custom), custom);

  const cyclic: Record<string, unknown> = { count: 1 };
  cyclic.self = cyclic;
  const perturbedCyclic = perturbValue(cyclic) as Record<string, unknown>;
  assert.equal(perturbedCyclic.count, 2);
  assert.equal(perturbedCyclic.self, perturbedCyclic);
});

void test("buildPerturbationSequence and shallowEqualParams preserve tuple arity and Object.is semantics", () => {
  const seq = buildPerturbationSequence([{ a: 1 }, "tag"]);
  assert.equal(seq.length, 4);
  assert.equal(shallowEqualParams(seq[0]!, seq[1]!), true);
  assert.equal(shallowEqualParams(seq[1]!, seq[2]!), false);
  assert.equal(shallowEqualParams(seq[0]!, seq[3]!), true);
  assert.deepEqual(perturbParams([{ a: 1 }, "tag"]), [{ a: 2 }, "tag_1"]);

  assert.equal(shallowEqualParams([{ x: NaN }], [{ x: NaN }]), true);
  assert.equal(shallowEqualParams([{ x: 0 }], [{ x: -0 }]), false);
});

void test("perturbation mode catches stale memoization invisible on a single render", async () => {
  const original = `
    function Component(props, suffix) {
      return <div>{props.count * 2}:{suffix}</div>;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ count: 3 }, "v"],
    };
  `;
  // Hand-crafted broken compiled output that caches render 0 behind the sentinel forever.
  const staleCompiled = `
    import { c as _c } from "react/compiler-runtime";
    function Component(props, suffix) {
      const $ = _c(1);
      let t0;
      if ($[0] === Symbol.for("react.memo_cache_sentinel")) {
        t0 = <div>{props.count * 2}:{suffix}</div>;
        $[0] = t0;
      } else {
        t0 = $[0];
      }
      return t0;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ count: 3 }, "v"],
    };
  `;

  // Single-render evaluation misses the stale cache completely.
  const single = await runSprout(
    evaluatorCode(original, "stale.tsx"),
    evaluatorCode(staleCompiled, "stale.tsx"),
  );
  assert.equal(single.kind, "success");

  // 4-render perturbation immediately catches stale memoization on render 2 (perturbed props).
  const perturbed = await runSprout(
    evaluatorCode(original, "stale.tsx"),
    evaluatorCode(staleCompiled, "stale.tsx"),
    { perturb: true },
  );
  assert.equal(perturbed.kind, "invalid");
  assert.match(perturbed.value, /<div>8:v_1<\/div>/);
  assert.match(perturbed.value, /<div>6:v<\/div>/);
});

// ============================================================================
// 2. Deep Object.is probing, <Probe> carry-forward, and interactive callbacks
// ============================================================================

void test("deepObjectIsEqual distinguishes -0/+0, NaN, sentinel symbols, RegExp.lastIndex, and cycles", () => {
  assert.equal(deepObjectIsEqual(0, -0), false);
  assert.match(diffValuesObjectIs({ v: -0 }, { v: 0 })!, /expected -0, got 0/);
  assert.equal(deepObjectIsEqual(NaN, NaN), true);
  assert.equal(deepObjectIsEqual({ n: NaN }, { n: NaN }), true);

  const sentinel = Symbol.for("react.memo_cache_sentinel");
  assert.equal(deepObjectIsEqual({ val: sentinel }, sentinel), false);
  assert.equal(formatValueWithObjectIs(-0), "-0");

  const re1 = /a/g;
  const re2 = /a/g;
  re2.lastIndex = 3;
  assert.equal(deepObjectIsEqual(re1, re2), false);
  assert.match(diffValuesObjectIs(re1, re2)!, /lastIndex=0.*lastIndex=3/);

  const a: Record<string, unknown> = { x: 1 };
  a.self = a;
  const b: Record<string, unknown> = { x: 1 };
  b.self = b;
  assert.equal(deepObjectIsEqual(a, b), true);
});

void test("<Probe> carries forward memoized values on unchanged renders and drops unmounted probes", async () => {
  const { source, code } = getCompiled("oracle-passing-memo.tsx");
  const orig = await doEval(evaluatorCode(source, "oracle-passing-memo.tsx"), {
    collectProbes: true,
  });
  (globalThis as any).__SNAP_EVALUATOR_MODE = "forget";
  const comp = await doEval(evaluatorCode(code, "oracle-passing-memo.tsx"), {
    collectProbes: true,
    instrumentCache: true,
  });
  (globalThis as any).__SNAP_EVALUATOR_MODE = undefined;

  assert.equal(orig.kind, "ok");
  assert.equal(comp.kind, "ok");
  assert.equal(comp.steps?.length, 4);

  // Render 1 has unchanged props: compiled <Probe> element is memoized so React skips
  // re-rendering Probe, yet its value is carried forward with stable Object.is identity.
  assert.equal(comp.steps![0]!.probes.box!.rendered, true);
  assert.equal(comp.steps![1]!.probes.box!.rendered, false);
  assert.equal(comp.steps![1]!.probes.box!.sameRefAsPrev, true);
  assert.deepEqual(comp.steps![1]!.probes.box!.value, { doubled: 2, label: "a" });
  // Render 2 changes props: Probe re-renders with updated value.
  assert.equal(comp.steps![2]!.probes.box!.rendered, true);
  assert.deepEqual(comp.steps![2]!.probes.box!.value, { doubled: 4, label: "b" });

  const comparison = await runSprout(
    evaluatorCode(source, "oracle-passing-memo.tsx"),
    evaluatorCode(code, "oracle-passing-memo.tsx"),
    { collectProbes: true, instrumentCache: true, assertNoOverInvalidation: true },
  );
  assert.equal(comparison.kind, "success", comparison.value);

  // Conditional probe unmounting: unmounted probe must not be carried forward to render 1.
  const cond = getCompiled("oracle-conditional-probe.tsx");
  const condEval = await doEval(evaluatorCode(cond.code, "oracle-conditional-probe.tsx"), {
    collectProbes: true,
  });
  assert.equal(condEval.kind, "ok");
  assert.ok("cond" in condEval.steps![0]!.probes);
  assert.equal("cond" in condEval.steps![1]!.probes, false);
  assert.ok("cond" in condEval.steps![2]!.probes);
});

void test("interactive DOM events, CallbackProbe invocations, and useEffect traces match across renders", async () => {
  const { source, code } = getCompiled("oracle-interactive-state-and-callbacks.tsx");
  const interactions = [
    [
      { type: "invoke" as const, callbackId: "read", args: ["r0a"] },
      { type: "click" as const, testId: "inc" },
      { type: "invoke" as const, callbackId: "read", args: ["r0b"] },
    ],
    [
      { type: "change" as const, testId: "txt", value: "edited" },
      { type: "invoke" as const, callbackId: "read", args: ["r1"] },
    ],
    [
      { type: "click" as const, testId: "inc" },
      { type: "invoke" as const, callbackId: "read", args: ["r2"] },
    ],
    [
      { type: "click" as const, testId: "inc" },
      { type: "invoke" as const, callbackId: "read", args: ["r3"] },
    ],
  ];

  const comparison = await runSprout(
    evaluatorCode(source, "oracle-interactive-state-and-callbacks.tsx"),
    evaluatorCode(code, "oracle-interactive-state-and-callbacks.tsx"),
    { collectProbes: true, interactions, instrumentCache: true },
  );
  assert.equal(comparison.kind, "success", comparison.value);

  // Verify the compiled trace actually progressed through clicks (+1, +10, +1 = 12) and input edits.
  const traced = await doEval(evaluatorCode(code, "oracle-interactive-state-and-callbacks.tsx"), {
    collectProbes: true,
    interactions,
  });
  assert.equal(traced.steps![0]!.actions[0]!.value, "p0:1:0:init:r0a");
  assert.equal(traced.steps![0]!.actions[2]!.value, "p0:1:1:init:r0b");
  assert.equal(traced.steps![1]!.actions[1]!.value, "p0:1:1:edited:r1");
  assert.equal(traced.steps![2]!.actions[1]!.value, "p1:10:11:edited:r2");
  assert.equal(traced.steps![3]!.actions[1]!.value, "p0:1:12:edited:r3");
});

void test("interactive oracle catches a stale closure when HTML alone stays identical", async () => {
  const original = `
    import { CallbackProbe } from "shared-runtime";
    function Component({ tag }) {
      const read = () => "tag=" + tag;
      return <div>static<CallbackProbe id="read" fn={read} /></div>;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ tag: "a" }],
      sequentialRenders: [{ tag: "a" }, { tag: "b" }, { tag: "a" }],
    };
  `;
  const staleClosure = `
    import { c as _c } from "react/compiler-runtime";
    import { CallbackProbe } from "shared-runtime";
    function Component({ tag }) {
      const $ = _c(1);
      let read;
      if ($[0] === Symbol.for("react.memo_cache_sentinel")) {
        read = () => "tag=" + tag;
        $[0] = read;
      } else {
        read = $[0];
      }
      return <div>static<CallbackProbe id="read" fn={read} /></div>;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ tag: "a" }],
      sequentialRenders: [{ tag: "a" }, { tag: "b" }, { tag: "a" }],
    };
  `;

  // Without callback invocation, DOM HTML is identical (`<div>static</div>`).
  const passive = await runSprout(
    evaluatorCode(original, "stale-closure.tsx"),
    evaluatorCode(staleClosure, "stale-closure.tsx"),
  );
  assert.equal(passive.kind, "success");

  // With interactive callback invocation across prop transitions, stale closure is caught on render 1.
  const active = await runSprout(
    evaluatorCode(original, "stale-closure.tsx"),
    evaluatorCode(staleClosure, "stale-closure.tsx"),
    {
      interactions: [
        [{ type: "invoke", callbackId: "read" }],
        [{ type: "invoke", callbackId: "read" }],
        [{ type: "invoke", callbackId: "read" }],
      ],
    },
  );
  assert.equal(active.kind, "invalid");
  assert.match(active.value, /render\[1\]\.action\[0\]\.value.*expected "tag=b", got "tag=a"/);
});

// ============================================================================
// 3. React.StrictMode double-invocation lane tests
// ============================================================================

void test("StrictMode double-invokes renders and mount effects and passes valid compiled components", async () => {
  const { source, code } = getCompiled("oracle-strict-mode-component.tsx");
  const interactions = [
    [{ type: "click" as const, testId: "bump" }],
    [],
    [{ type: "click" as const, testId: "bump" }],
    [],
  ];

  const normalEval = await doEval(evaluatorCode(source, "oracle-strict-mode-component.tsx"), {
    strictMode: false,
  });
  const strictEval = await doEval(evaluatorCode(source, "oracle-strict-mode-component.tsx"), {
    strictMode: true,
  });
  // StrictMode runs mount effect setup -> cleanup -> setup, producing extra lifecycle logs.
  assert.ok(
    strictEval.logs.length > normalEval.logs.length,
    `Expected StrictMode to run extra mount effect cycle: ${JSON.stringify(strictEval.logs)}`,
  );

  const comparison = await runSprout(
    evaluatorCode(source, "oracle-strict-mode-component.tsx"),
    evaluatorCode(code, "oracle-strict-mode-component.tsx"),
    { strictMode: true, collectProbes: true, interactions },
  );
  assert.equal(comparison.kind, "success", comparison.value);
});

void test("StrictMode catches a compiled component that mutates a cached object across double-invocations", async () => {
  const original = `
    function Component({ item }) {
      const list = [];
      list.push(item);
      return <div>{list.join(",")}</div>;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ item: "a" }],
    };
  `;
  // Broken compiled output caches `list` once, then mutates it outside the memo guard.
  const brokenCompiled = `
    import { c as _c } from "react/compiler-runtime";
    function Component({ item }) {
      const $ = _c(1);
      let list;
      if ($[0] === Symbol.for("react.memo_cache_sentinel")) {
        list = [];
        $[0] = list;
      } else {
        list = $[0];
      }
      list.push(item);
      return <div>{list.join(",")}</div>;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ item: "a" }],
    };
  `;

  // Single non-StrictMode render misses the bug.
  const nonStrict = await runSprout(
    evaluatorCode(original, "strict-bug.tsx"),
    evaluatorCode(brokenCompiled, "strict-bug.tsx"),
    { strictMode: false },
  );
  assert.equal(nonStrict.kind, "success");

  // StrictMode double-invokes render on mount, pushing `"a"` twice into the cached array.
  const strict = await runSprout(
    evaluatorCode(original, "strict-bug.tsx"),
    evaluatorCode(brokenCompiled, "strict-bug.tsx"),
    { strictMode: true },
  );
  assert.equal(strict.kind, "invalid");
  assert.match(strict.value, /<div>a,a<\/div>/);
});

// ============================================================================
// 4. Proxy-instrumented c(size) cache write counting tests
// ============================================================================

void test("Proxy-instrumented c(size) is opt-in, measures exact per-render writes, and detects over-invalidation", async () => {
  // Verify normal (uninstrumented) c(size) returns the raw array without a Proxy.
  let observedCache: unknown = null;
  (globalThis as any).__captureCacheForTest = (cache: unknown) => {
    observedCache = cache;
  };
  const inspectCacheSource = `
    import { c as _c } from "react/compiler-runtime";
    function Component() {
      const $ = _c(2);
      globalThis.__captureCacheForTest($);
      return <div>ok</div>;
    }
    export const FIXTURE_ENTRYPOINT = { fn: Component, params: [] };
  `;
  try {
    await doEval(evaluatorCode(inspectCacheSource, "raw-cache.tsx"), { instrumentCache: false });
    assert.equal(Array.isArray(observedCache), true);
    assert.equal(types.isProxy(observedCache), false);

    observedCache = null;
    await doEval(evaluatorCode(inspectCacheSource, "proxy-cache.tsx"), { instrumentCache: true });
    assert.equal(types.isProxy(observedCache), true);
  } finally {
    delete (globalThis as any).__captureCacheForTest;
  }

  // Verify live compiled component achieves 0 cache writes on unchanged shallowly-equal render 1,
  // and >0 writes on mount (render 0), changed props (render 2), and revisit (render 3).
  const { code } = getCompiled("oracle-passing-memo.tsx");
  const evalResult = await doEval(evaluatorCode(code, "oracle-passing-memo.tsx"), {
    instrumentCache: true,
  });
  assert.equal(evalResult.kind, "ok");
  assert.ok(evalResult.cacheMetrics !== undefined);
  assert.equal(evalResult.cacheMetrics.renders.length, 4);
  assert.ok(evalResult.cacheMetrics.renders[0]!.writes > 0, "mount must write cache slots");
  assert.equal(
    evalResult.cacheMetrics.renders[1]!.writes,
    0,
    "unchanged render must write 0 slots",
  );
  assert.ok(
    evalResult.cacheMetrics.renders[1]!.reads > 0,
    "unchanged render must read cache slots",
  );
  assert.ok(
    evalResult.cacheMetrics.renders[2]!.writes > 0,
    "changed render must write cache slots",
  );
  assert.ok(
    evalResult.cacheMetrics.renders[3]!.writes > 0,
    "revisit render must write cache slots",
  );
  assert.deepEqual(findOverInvalidatedRenders(evalResult), []);

  // Verify synthetic over-invalidation is rejected without manual <ValidateMemoization>.
  const original = `
    function Component({ x }) {
      return <div>{x}</div>;
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ x: 1 }],
      sequentialRenders: [{ x: 1 }, { x: 1 }],
    };
  `;
  const overInvalidatingCompiled = `
    import { c as _c } from "react/compiler-runtime";
    function Component({ x }) {
      const $ = _c(2);
      // Always writes slots on every render even when x is unchanged.
      $[0] = x;
      $[1] = <div>{x}</div>;
      return $[1];
    }
    export const FIXTURE_ENTRYPOINT = {
      fn: Component,
      params: [{ x: 1 }],
      sequentialRenders: [{ x: 1 }, { x: 1 }],
    };
  `;
  const overResult = await runSprout(
    evaluatorCode(original, "over-invalidate.tsx"),
    evaluatorCode(overInvalidatingCompiled, "over-invalidate.tsx"),
    { instrumentCache: true, assertNoOverInvalidation: true },
  );
  assert.equal(overResult.kind, "invalid");
  assert.match(overResult.value, /over-invalidation.*render\[1\]: 2 cache writes/);
});

// ============================================================================
// 5. oxc_transformer lowering lane tests (automatic & classic JSX + TS)
// ============================================================================

for (const jsxRuntime of ["automatic", "classic"] as const) {
  void test(`oxc_transformer lowering lane (${jsxRuntime} JSX) executes compiled TS/JSX identically to Babel 8`, async () => {
    const { source, code } = getCompiled("oracle-oxc-ts-jsx-features.tsx");
    const oxcOptions: TransformCodeOptions = { lowerer: "oxc", jsxRuntime };
    const oxcLoweredCompiled = evaluatorCode(code, "oracle-oxc-ts-jsx-features.tsx", oxcOptions);

    if (jsxRuntime === "automatic") {
      assert.match(oxcLoweredCompiled, /react\/jsx-runtime/);
    } else {
      assert.match(oxcLoweredCompiled, /createElement/);
    }
    assert.doesNotMatch(oxcLoweredCompiled, /interface ItemProps/);

    const oxcRun = await runSprout(
      evaluatorCode(source, "oracle-oxc-ts-jsx-features.tsx", oxcOptions),
      oxcLoweredCompiled,
      { collectProbes: true, instrumentCache: true, assertNoOverInvalidation: true },
    );
    assert.equal(oxcRun.kind, "success", oxcRun.value);

    // Cross-lowerer equivalence between Babel 8 and oxc_transformer on compiled output.
    const babelCompiled = await doEval(
      evaluatorCode(code, "oracle-oxc-ts-jsx-features.tsx", { lowerer: "babel" }),
      { collectProbes: true },
    );
    const oxcCompiled = await doEval(oxcLoweredCompiled, { collectProbes: true });
    assert.equal(oxcCompiled.kind, "ok");
    assert.equal(oxcCompiled.value, babelCompiled.value);
    assert.deepEqual(oxcCompiled.logs, babelCompiled.logs);
  });
}

void test("oxc_transformer lowering lane supports XML-namespaced JSX and surfaces TypeScript syntax errors", async () => {
  const nsSource = `
    function Component() {
      return <xml:widget protocol:v="1" />;
    }
    export const FIXTURE_ENTRYPOINT = { fn: Component, params: [] };
  `;
  const lowered = evaluatorCode(nsSource, "ns.tsx", { lowerer: "oxc", jsxRuntime: "automatic" });
  const evaluated = await doEval(lowered);
  assert.equal(evaluated.kind, "ok");
  assert.equal(evaluated.value, '<xml:widget protocol:v="1"></xml:widget>');

  assert.throws(
    () => evaluatorCode("export const x: = 1;", "bad.tsx", { lowerer: "oxc" }),
    /oxc_transformer failed/,
  );
});

// ============================================================================
// 6. Live HEAD known-issue baselines (expected-fail) + passing controls
// ============================================================================

void test("passing control: new RegExp(..., 'g') stays mutable and passes multi-render oracle", async () => {
  const { source, code } = getCompiled("oracle-new-regexp-control.tsx");
  const result = await runSprout(
    evaluatorCode(source, "oracle-new-regexp-control.tsx"),
    evaluatorCode(code, "oracle-new-regexp-control.tsx"),
  );
  assert.equal(result.kind, "success", result.value);
});

void test("known HEAD issue (shared upstream): stateful RegExpLiteral /g .exec() leaks lastIndex across renders", async () => {
  const { source, code } = getCompiled("known-issue-regexp-global-exec.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-regexp-global-exec.tsx"),
    evaluatorCode(code, "known-issue-regexp-global-exec.tsx"),
  );
  assertKnownHeadIssue("upstream-regexp-literal-global", result, /<div>none:0<\/div>/);
});

void test("known HEAD issue (shared upstream): stateful RegExpLiteral /y leaks lastIndex across renders", async () => {
  const { source, code } = getCompiled("known-issue-regexp-sticky.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-regexp-sticky.tsx"),
    evaluatorCode(code, "known-issue-regexp-sticky.tsx"),
  );
  assertKnownHeadIssue("upstream-regexp-literal-sticky", result, /<div>false:0<\/div>/);
});

void test("known HEAD issue (shared upstream): stateful RegExpLiteral /g captured in callback leaks lastIndex", async () => {
  const { source, code } = getCompiled("known-issue-regexp-closure.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-regexp-closure.tsx"),
    evaluatorCode(code, "known-issue-regexp-closure.tsx"),
    {
      interactions: [
        [{ type: "invoke", callbackId: "check" }],
        [{ type: "invoke", callbackId: "check" }],
      ],
    },
  );
  assertKnownHeadIssue(
    "upstream-regexp-literal-closure",
    result,
    /render\[1\]\.action\[0\]\.value: expected true, got false/,
  );
});

void test("known HEAD issue (shared upstream): !== memo guard serves stale +0 on -0 transition (caught via <Probe>)", async () => {
  const { source, code } = getCompiled("known-issue-neg-zero-probe.tsx");
  // HTML renders `<div>0</div>` on every render, so HTML-only comparison misses the bug.
  const htmlOnly = await runSprout(
    evaluatorCode(source, "known-issue-neg-zero-probe.tsx"),
    evaluatorCode(code, "known-issue-neg-zero-probe.tsx"),
    { collectProbes: false },
  );
  assert.equal(htmlOnly.kind, "success");

  // Deep Object.is <Probe> catches the stale +0 on render 1.
  const withProbe = await runSprout(
    evaluatorCode(source, "known-issue-neg-zero-probe.tsx"),
    evaluatorCode(code, "known-issue-neg-zero-probe.tsx"),
    { collectProbes: true },
  );
  assertKnownHeadIssue(
    "upstream-strict-inequality-neg-zero",
    withProbe,
    /render\[1\] probe\["box"\]\.val: expected -0, got 0/,
  );
});

void test("known HEAD issue (shared upstream): !== memo guard over-invalidates unchanged NaN props (caught via Proxy cache)", async () => {
  const { source, code } = getCompiled("known-issue-nan-overinvalidation.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-nan-overinvalidation.tsx"),
    evaluatorCode(code, "known-issue-nan-overinvalidation.tsx"),
    { instrumentCache: true, assertNoOverInvalidation: true },
  );
  assertKnownHeadIssue(
    "upstream-strict-inequality-nan-overinvalidation",
    result,
    /over-invalidation.*render\[1\]: \d+ cache writes/,
  );
});

void test("known HEAD issue (shared upstream): Symbol.for('react.memo_cache_sentinel') prop skips mount init", async () => {
  const { source, code } = getCompiled("known-issue-sentinel-collision.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-sentinel-collision.tsx"),
    evaluatorCode(code, "known-issue-sentinel-collision.tsx"),
    { collectProbes: true },
  );
  assertKnownHeadIssue("upstream-sentinel-prop-collision", result, /<div>symbol:undefined<\/div>/);
});

void test("known HEAD issue (Oxc unported #37995): Phi constant propagation collapses +0 and -0", async () => {
  const { source, code } = getCompiled("known-issue-phi-signed-zero.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-phi-signed-zero.tsx"),
    evaluatorCode(code, "known-issue-phi-signed-zero.tsx"),
  );
  assertKnownHeadIssue("oxc-const-prop-phi-signed-zero", result, /<div>-Infinity:true<\/div>/);
});

void test("known HEAD issue (Oxc unported #38546): labeled break from loop inside switch drops loop label", async () => {
  const { source, code } = getCompiled("known-issue-labeled-break-from-switch.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-labeled-break-from-switch.tsx"),
    evaluatorCode(code, "known-issue-labeled-break-from-switch.tsx"),
  );
  assertKnownHeadIssue("oxc-labeled-break-loop-from-switch", result, /<div>10,99,99,2,99<\/div>/);
});

void test("known HEAD issue (Oxc unported #38549): shadowed Symbol silently drops memoized JSX", async () => {
  const { source, code } = getCompiled("known-issue-shadowed-symbol.tsx");
  const result = await runSprout(
    evaluatorCode(source, "known-issue-shadowed-symbol.tsx"),
    evaluatorCode(code, "known-issue-shadowed-symbol.tsx"),
  );
  assertKnownHeadIssue("oxc-shadowed-symbol-sentinel", result, /<div>\|\|1<\/div>/);
});

void test("StrictMode preserves mounted <Probe> and <CallbackProbe> across double-invoked effects", async () => {
  const header = `import { c as _c } from "react/compiler-runtime";\nimport { Probe, CallbackProbe } from "shared-runtime";\n`;
  const orig =
    header
    + `function Component({ x }) { const box = { d: x * 2 }; return <div>hi<Probe id="box" value={box} /></div>; }`;
  const good =
    header
    + `function Component({ x }) { const $ = _c(2); let t0; if ($[0] !== x) { const box = { d: x * 2 }; t0 = <div>hi<Probe id="box" value={box} /></div>; $[0] = x; $[1] = t0; } else { t0 = $[1]; } return t0; }`;
  const twoRenders = `\nexport const FIXTURE_ENTRYPOINT = { fn: Component, params: [{ x: 1 }], sequentialRenders: [{ x: 1 }, { x: 1 }] };`;
  const oneRender = `\nexport const FIXTURE_ENTRYPOINT = { fn: Component, params: [{ x: 1 }], sequentialRenders: [{ x: 1 }] };`;

  const checkMode = async (strictMode: boolean) => {
    const passRes = await runSprout(
      evaluatorCode(orig + twoRenders, "strict-probe-pass.tsx"),
      evaluatorCode(good + twoRenders, "strict-probe-pass.tsx"),
      { strictMode, collectProbes: true },
    );
    assert.equal(passRes.kind, "success", `strict=${strictMode}: ${JSON.stringify(passRes)}`);

    const badRes = await runSprout(
      evaluatorCode(orig + oneRender, "strict-probe-fail.tsx"),
      evaluatorCode(good.replace("d: x * 2", "d: 'WRONG'") + oneRender, "strict-probe-fail.tsx"),
      { strictMode, collectProbes: true },
    );
    assert.equal(
      badRes.kind,
      "invalid",
      `strict=${strictMode}: expected wrong mount probe to fail`,
    );

    const cbSrc =
      header
      + `function Component({ x }) { return <div>hi<CallbackProbe id="r" fn={() => x} /></div>; }`
      + oneRender;
    const cbRes = await runSprout(
      evaluatorCode(cbSrc, "strict-cb-probe.tsx"),
      evaluatorCode(cbSrc, "strict-cb-probe.tsx"),
      {
        strictMode,
        interactions: [[{ type: "invoke", callbackId: "r" }]],
      },
    );
    assert.equal(cbRes.kind, "success", `strict=${strictMode}: ${JSON.stringify(cbRes)}`);
  };

  await checkMode(false);
  await checkMode(true);
});

void test("moving a <Probe> id across component instances stays mounted and catches wrong values", async () => {
  const header = `import { Probe } from "shared-runtime";\n`;
  const moved =
    header
    + `function Component({ a }) { return a ? <p><Probe id="v" value={1} /></p> : <b><Probe id="v" value={2} /></b>; }\n`
    + `export const FIXTURE_ENTRYPOINT = { fn: Component, params: [{ a: true }], sequentialRenders: [{ a: true }, { a: false }] };`;

  const okRes = await runSprout(
    evaluatorCode(moved, "moved-probe-ok.tsx"),
    evaluatorCode(moved, "moved-probe-ok.tsx"),
    { collectProbes: true },
  );
  assert.equal(okRes.kind, "success");

  const badRes = await runSprout(
    evaluatorCode(moved, "moved-probe-bad.tsx"),
    evaluatorCode(moved.replace("value={2}", "value={999}"), "moved-probe-bad.tsx"),
    { collectProbes: true },
  );
  assert.equal(badRes.kind, "invalid");
  assert.match(badRes.value, /probe\["v"\]/);
});

void test("<Probe> catches capture-time drift on mutated cached RegExp.lastIndex and cached arrays", async () => {
  const header = `import { c as _c } from "react/compiler-runtime";\nimport { Probe } from "shared-runtime";\n`;
  const threeStr = `\nexport const FIXTURE_ENTRYPOINT = { fn: Component, params: [{ str: "foo" }], sequentialRenders: [{ str: "foo" }, { str: "foo" }, { str: "foo" }] };`;

  // Cached `/foo/g` regex has lastIndex 3, 0, 3 across renders vs original's 3, 3, 3.
  const reOrig =
    header
    + `function Component({ str }) { const re = /foo/g; re.test(str); return <div>hi<Probe id="re" value={re} /></div>; }`
    + threeStr;
  const reCached =
    header
    + `function Component({ str }) { const $ = _c(1); let re; if ($[0] === Symbol.for("react.memo_cache_sentinel")) { re = /foo/g; $[0] = re; } else { re = $[0]; } re.test(str); return <div>hi<Probe id="re" value={re} /></div>; }`
    + threeStr;
  const reRes = await runSprout(
    evaluatorCode(reOrig, "cached-regex-probe.tsx"),
    evaluatorCode(reCached, "cached-regex-probe.tsx"),
    { collectProbes: true },
  );
  assert.equal(reRes.kind, "invalid");
  assert.match(reRes.value, /at capture time/);

  // Cached array mutated across renders (`["foo"]`, `[]`, `["foo"]` vs `["foo"]`, `["foo"]`, `["foo"]`)
  // has identical final reference contents after render 2, so capture-time repr must catch render 1.
  const arrOrig =
    header
    + `function Component({ str }) { const arr = [str]; return <div>hi<Probe id="arr" value={arr} /></div>; }`
    + threeStr;
  const arrCached =
    header
    + `function Component({ str }) { const $ = _c(1); let arr; if ($[0] === Symbol.for("react.memo_cache_sentinel")) { arr = []; $[0] = arr; } else { arr = $[0]; } if (arr.length === 0) { arr.push(str); } else { arr.length = 0; } return <div>hi<Probe id="arr" value={arr} /></div>; }`
    + threeStr;
  const arrRes = await runSprout(
    evaluatorCode(arrOrig, "cached-array-probe.tsx"),
    evaluatorCode(arrCached, "cached-array-probe.tsx"),
    { collectProbes: true },
  );
  assert.equal(arrRes.kind, "invalid");
  assert.match(arrRes.value, /render\[1\].*at capture time/);
});
