function Component({ items }) {
  let count = 0;
  let run = async () => { count += 1; };
  let queue = [];
  for (const item of items) {
    queue = [run, ...queue];
    run = queue[1].bind(null, ...queue);
  }
  return <div onClick={run}>{count}</div>;
}
