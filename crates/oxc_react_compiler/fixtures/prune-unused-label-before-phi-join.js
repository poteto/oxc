function Component({cond, a, b}) {
  let x = 0;
  if (cond) {
    lbl: {
      x = a;
    }
  } else {
    x = b;
  }
  return <div>{x}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{cond: true, a: 1, b: 2}],
  sequentialRenders: [
    {cond: true, a: 1, b: 2},
    {cond: true, a: 1, b: 2},
    {cond: false, a: 1, b: 2},
    {cond: true, a: 3, b: 2},
  ],
};
