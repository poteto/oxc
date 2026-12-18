function Component({ items, flag }) {
  let result = 0;
  block: {
    if (!flag) {
      result = 1;
    } else {
      result = items.map((x) => x + 1).length;
    }
  }
  return <div>{result}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ items: [1, 2], flag: true }],
};
