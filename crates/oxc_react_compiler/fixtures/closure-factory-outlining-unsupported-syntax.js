// @enableClosureFactoryOutlining @panicThreshold:"none"
// A closure that uses `this`, `arguments`, `new.target`, or direct `eval` depends on
// the function that creates it. React Compiler skips these components, so their
// closures stay inline.
import {Stringify} from 'shared-runtime';

function UsesThis({a, b}) {
  const readA = () => [this === undefined, a];
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

function UsesArguments({a, b}) {
  const readA = () => [arguments.length, a];
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

function UsesNewTarget({a, b}) {
  const readA = () => [new.target === undefined, a];
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

function UsesEval({a, b}) {
  const readA = () => eval('a');
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

function Component({a, b}) {
  return (
    <>
      <UsesThis a={a} b={b} />
      <UsesArguments a={a} b={b} />
      <UsesNewTarget a={a} b={b} />
      <UsesEval a={a} b={b} />
    </>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 0, b: 0}],
  sequentialRenders: [
    {a: 0, b: 0},
    {a: 1, b: 0},
    {a: 1, b: 1},
  ],
};
