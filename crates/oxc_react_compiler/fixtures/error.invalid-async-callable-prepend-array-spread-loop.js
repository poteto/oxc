function Component({ items }) {
  let total = 0;
  items.forEach((x) => { total += x; });
  let cb = async () => { total += 1; };
  for (const item of items) {
    cb = cb.bind(null, item, () => { total += item; });
  }
  let a = [], b = [];
  for (const item of items) {
    a = [item, ...b];
    b = [() => total, ...a];
  }
  cb();
  return <div onClick={cb} data-total={total}>{a}{b}</div>;
}
