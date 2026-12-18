function Component({ items }) {
  let total = 0;
  items.forEach((x) => {
    total += x;
  });
  let reversed = [];
  for (const item of items) {
    reversed = [item, ...reversed];
  }
  return <div data-total={total}>{reversed.join(',')}</div>;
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
