// @outputMode:"ssr"
function Component({ x }) {
  const o = {
    m() {
      return x + 1;
    },
  };
  return <div>{o.m()}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ x: 41 }],
};
