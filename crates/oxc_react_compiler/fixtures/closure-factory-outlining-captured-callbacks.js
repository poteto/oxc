// @enableClosureFactoryOutlining
// `readA` and `readB` are memoized separately, and the click handler captures both.
// Inline, every cached closure keeps the closure context of the render that created
// it, so alternating `a` and `b` updates retain the props of every earlier render.
// Each captured closure is instead created by a module-level factory that receives
// only that closure's captured bindings.
export function Comp({a, b}) {
  const readA = () => a;
  const readB = () => b;
  return <button onClick={() => [readA(), readB()]} />;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Comp,
  params: [{a: 0, b: 0}],
  sequentialRenders: [
    {a: 0, b: 0},
    {a: 0, b: 0},
    {a: 1, b: 0},
    {a: 1, b: 1},
    {a: 0, b: 0},
  ],
};
