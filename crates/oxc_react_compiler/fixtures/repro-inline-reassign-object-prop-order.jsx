// @compilationMode:"infer"
const show = x => JSON.stringify(x);

function Component({n, list}) {
  const o = {before: [n], reset: (n = 0), el: <i>{show(list)}</i>};
  return <div>{show(o.before)} {show(n)}</div>;
}

const list = [1, 2];

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{n: 1, list}],
  sequentialRenders: [{n: 1, list}, {n: 1, list}, {n: 5, list}, {n: 1, list}],
};
