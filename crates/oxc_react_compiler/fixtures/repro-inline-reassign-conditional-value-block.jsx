// @compilationMode:"infer"
const join = (...x) => x.join('|');

function Component({a, b}) {
  let last = null;
  const label = a ? join((last = 'done'), (b -= 1)) : 'none';
  return <div>{label} {last} {b}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 1, b: 2}],
  sequentialRenders: [{a: 1, b: 2}, {a: 1, b: 2}, {a: 1, b: 5}, {a: 0, b: 5}],
};
