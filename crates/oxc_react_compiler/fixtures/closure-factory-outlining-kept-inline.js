// @enableClosureFactoryOutlining
// Captured memoized closures that stay inline, because a factory would read a
// capture before its final value, or because no closure is created at block level.
// Each component still moves `readB` to a factory.
import {Stringify} from 'shared-runtime';

// The closure captures its own binding, which is assigned after it is created.
function SelfReference({a, b}) {
  const count = n => (n > 0 ? count(n - 1) : a);
  const readB = () => b;
  return <Stringify read={() => [count(2), readB()]} shouldInvokeFns={true} />;
}

// `first` captures `readB`, which is declared after it.
function ForwardReference({a, b}) {
  const first = () => [a, readB()];
  const readB = () => b;
  return <Stringify read={() => [first(), readB()]} shouldInvokeFns={true} />;
}

// `label` is reassigned after `readA` is created.
function LetWrittenAfterCapture({a, b}) {
  let label = 'init';
  const readA = () => [a, label];
  label = 'after';
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

// A closure writes `x`.
function WrittenByClosure({a, b}) {
  let x = a;
  const setX = () => {
    x = b;
  };
  setX();
  const readX = () => x;
  const readB = () => b;
  return <Stringify read={() => [readX(), readB()]} shouldInvokeFns={true} />;
}

// Closures created in a loop.
function CreatedInLoop({items, b}) {
  const fns = [];
  for (const x of items) {
    const f = () => x;
    fns.push(() => f());
  }
  const readB = () => b;
  return (
    <Stringify read={() => [fns.map(g => g()), readB()]} shouldInvokeFns={true} />
  );
}

// Object methods and closures selected by a conditional expression are not
// outlined.
function MethodsAndConditional({a, b, flag}) {
  const objA = {
    read() {
      return a;
    },
  };
  const readA = flag ? () => a : () => -a;
  const readB = () => b;
  return (
    <Stringify
      read={() => [objA.read(), readA(), readB()]}
      shouldInvokeFns={true}
    />
  );
}

function Component({a, b, flag, items}) {
  return (
    <>
      <SelfReference a={a} b={b} />
      <ForwardReference a={a} b={b} />
      <LetWrittenAfterCapture a={a} b={b} />
      <WrittenByClosure a={a} b={b} />
      <CreatedInLoop items={items} b={b} />
      <MethodsAndConditional a={a} b={b} flag={flag} />
    </>
  );
}

const items = [1, 2];
export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 0, b: 0, flag: false, items}],
  sequentialRenders: [
    {a: 0, b: 0, flag: false, items},
    {a: 0, b: 0, flag: false, items},
    {a: 1, b: 0, flag: false, items},
    {a: 1, b: 1, flag: true, items},
    {a: 0, b: 0, flag: false, items},
  ],
};
