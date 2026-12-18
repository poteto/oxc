// @enableJsxOutlining
function Component({ items, label }) {
  const renderRow = (item) => (
    <div data-label={label}>
      <span>{item.name}</span>
      <em>{item.count}</em>
    </div>
  );
  return <section>{items.map(renderRow)}</section>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ items: [{ name: "a", count: 1 }], label: "rows" }],
};
