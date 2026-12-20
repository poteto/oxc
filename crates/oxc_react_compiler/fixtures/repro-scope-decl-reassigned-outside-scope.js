function Component({a = 1, b, flag, ...rest}) {
  function Inner() {
    return <span />;
  }
  if (flag) {
    throw () => a;
  }
  return <span {...rest}>{(b = flag ? 0 : a + 10)}</span>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 1, b: 2, flag: false, id: 'x'}],
  sequentialRenders: [
    {a: 1, b: 2, flag: false, id: 'x'},
    {a: 1, b: 2, flag: false, id: 'x'},
    {a: 5, b: 9, flag: false, id: 'y'},
    {a: 1, b: 2, flag: false, id: 'x'},
  ],
};
