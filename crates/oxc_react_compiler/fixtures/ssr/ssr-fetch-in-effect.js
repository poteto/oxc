// @outputMode:"ssr"
import { useEffect, useState } from "react";

function Component({ id, enabled }) {
  const [data, setData] = useState(null);
  useEffect(() => {
    if (enabled) {
      fetch("/api/" + id)
        .then((response) => response.json())
        .then((next) => setData(next));
    }
  }, [id, enabled]);
  return <div>{data === null ? "loading" : data}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ id: 1, enabled: false }],
};
