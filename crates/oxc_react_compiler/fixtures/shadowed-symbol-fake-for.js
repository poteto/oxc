const Symbol = {
  for: () => 'FAKE_SENTINEL',
};

function Component({a}) {
  const staticEl = <span>static</span>;
  return (
    <div>
      {staticEl}|{Symbol.for('x')}|{a}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{a: 1}],
  sequentialRenders: [{a: 1}, {a: 1}, {a: 2}, {a: 1}],
};
