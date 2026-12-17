// @enableClosureFactoryOutlining @compilationMode:"infer"
// Components that read `prefix` from an enclosing function. Factories for a
// function declaration are inserted next to it, where `prefix` is in scope. An arrow
// function's factories are appended to the module, so a closure that reads `prefix`
// stays inline there.
import {Stringify} from 'shared-runtime';

function makeDeclaration(prefix) {
  function Labels({a, b}) {
    const readA = () => [prefix, a];
    const readB = () => b;
    return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
  }
  return Labels;
}

function makeArrow(prefix) {
  const Labels = ({a, b}) => {
    const readA = () => [prefix, a];
    const readB = () => b;
    return <Stringify read={() => [readA(), readB()]} shouldInvokeFns={true} />;
  };
  return Labels;
}

const DeclarationLabels = makeDeclaration('declaration');
const ArrowLabels = makeArrow('arrow');

function Component({a, b}) {
  return (
    <>
      <DeclarationLabels a={a} b={b} />
      <ArrowLabels a={a} b={b} />
    </>
  );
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
