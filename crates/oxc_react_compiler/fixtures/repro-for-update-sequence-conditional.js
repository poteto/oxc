function Component(props) {
  let y = 0;
  for (let x = 0; x < props.max; x = x + (props.cond ? 1 : 2), x) {
    y += x;
  }
  return <div>{y}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ max: 6, cond: true }],
  sequentialRenders: [
    { max: 6, cond: true },
    { max: 6, cond: true },
    { max: 6, cond: false },
    { max: 6, cond: false },
    { max: 10, cond: true },
  ],
};
