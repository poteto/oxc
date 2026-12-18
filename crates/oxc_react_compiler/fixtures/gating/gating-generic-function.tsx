// @gating
export function Component<T = string>({ item }: { item: T }) {
  const value = item as T;
  return <div>{String(value)}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ item: "hello" }],
};
