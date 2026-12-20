function Component({d, flag, ...rest}) {
  const copy = [d, rest];
  d = copy.length;
  if (flag) {
    throw () => copy;
  }
  const readD = () => {
    d;
  };
  readD();
  return <span {...rest}>{String(flag)}</span>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{d: 1, flag: false, id: 'x'}],
  sequentialRenders: [
    {d: 1, flag: false, id: 'x'},
    {d: 1, flag: false, id: 'x'},
    {d: 2, flag: false, id: 'y'},
    {d: 1, flag: false, id: 'x'},
  ],
};
