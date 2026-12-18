import fbt from "fbt";

function Component({ items, suffix }) {
  const names = [];
  for (const item of items) {
    names.push(item);
  }
  const label = fbt("Items: " + fbt.param("names", names.join(",")), "item list");
  names.push(suffix);
  return (
    <div>
      {label}:{names.length}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ items: ["a", "b"], suffix: "c" }],
};
