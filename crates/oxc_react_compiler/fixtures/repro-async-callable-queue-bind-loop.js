function Component({ items }) {
  let count = 0;
  items.forEach((x) => {
    count += x;
  });
  let run = async () => 1;
  let queue = [run, run];
  for (const item of items) {
    queue = [run, ...queue];
    const next = queue[1];
    run = next.bind(null, ...queue);
  }
  return <div onClick={run}>{count}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ items: [1, 2, 3] }],
  sequentialRenders: [
    { items: [1, 2, 3] },
    { items: [1, 2, 3] },
    { items: [4, 5] },
    { items: [4, 5] },
  ],
};
