// @enableClosureFactoryOutlining
// A closure whose body casts to a type stays inline, so the type reference stays in
// the function that declares it, such as the component's type parameter `T`.
import {Stringify} from 'shared-runtime';

function Pair<T>({a, b}: {a: T; b: T}) {
  const readA = () => a as T;
  const readB = () => b;
  return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
}

function Component({a, b}: {a: number; b: number}) {
  return <Pair a={a} b={b} />;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 0, b: 0}],
  sequentialRenders: [
    {a: 0, b: 0},
    {a: 0, b: 0},
    {a: 1, b: 0},
    {a: 1, b: 1},
    {a: 0, b: 0},
  ],
};
