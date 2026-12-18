function Component({pos}) {
  let start;
  const obj = {
    start: (start = pos + 1),
    range: [start],
  };
  return (
    <div>
      {obj.start}:{obj.range.join(',')}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{pos: 1}],
  sequentialRenders: [{pos: 1}, {pos: 1}, {pos: 5}, {pos: 1}],
};
