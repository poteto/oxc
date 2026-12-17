// @enableClosureFactoryOutlining
// Captured memoized closures that move to factories. Each component renders its
// closures' results and `name`s, which match the uncompiled source.
import {useCallback} from 'react';
import {Stringify} from 'shared-runtime';

// `label` is reassigned before `readA` is created, so the factory reads its final value.
function LetFinalizedBeforeCapture({a, b, flag}) {
  let label = 'init';
  if (flag) {
    label = 'changed';
  }
  const readA = () => [a, label];
  const readB = () => b;
  return (
    <Stringify
      read={() => [readA(), readB()]}
      names={[readA.name, readB.name]}
      shouldInvokeFns={true}
    />
  );
}

// The scope assigns `readA` directly instead of through a temporary.
function ConditionalBinding({a, b}) {
  let readA;
  if (a) {
    readA = () => a;
  } else {
    readA = () => [a, 'none'];
  }
  const readB = () => b;
  return (
    <Stringify
      read={() => [readA(), readB()]}
      names={[readA.name, readB.name]}
      shouldInvokeFns={true}
    />
  );
}

// The inner closure writes its own local, and moves with `makeA`.
function NestedClosure({a, b}) {
  const makeA = () => {
    let n = 0;
    return () => [a, ++n];
  };
  const readB = () => b;
  return <Stringify read={() => [makeA()(), readB()]} shouldInvokeFns={true} />;
}

// Closures captured by an object method, and by another captured closure.
function CapturedByMethodAndClosure({a, b}) {
  const readA = () => a;
  const readTwiceA = () => [readA(), readA()];
  const readB = () => b;
  const both = {
    run() {
      return [readTwiceA(), readB()];
    },
  };
  return <Stringify read={() => both.run()} shouldInvokeFns={true} />;
}

// Hand-written `useCallback`s and a named function expression.
function ManualMemoAndNamedFunction({a, b}) {
  const readA = useCallback(() => a, [a]);
  const readB = function readNamedB() {
    return b;
  };
  return (
    <Stringify
      read={useCallback(() => [readA(), readB()], [readA, readB])}
      names={[readA.name, readB.name]}
      shouldInvokeFns={true}
    />
  );
}

// The factory receives the object itself, so it sees the earlier mutation.
function MutatedBeforeCapture({a, b}) {
  const box = {value: a};
  box.value = a + 1;
  const readA = () => box.value;
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

function Component({a, b, flag}) {
  return (
    <>
      <LetFinalizedBeforeCapture a={a} b={b} flag={flag} />
      <ConditionalBinding a={a} b={b} />
      <NestedClosure a={a} b={b} />
      <CapturedByMethodAndClosure a={a} b={b} />
      <ManualMemoAndNamedFunction a={a} b={b} />
      <MutatedBeforeCapture a={a} b={b} />
    </>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 0, b: 0, flag: false}],
  sequentialRenders: [
    {a: 0, b: 0, flag: false},
    {a: 0, b: 0, flag: false},
    {a: 1, b: 0, flag: false},
    {a: 1, b: 1, flag: true},
    {a: 0, b: 0, flag: false},
  ],
};
