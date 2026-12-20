// @outputMode:"ssr"
import { useReducer } from "react";

function reducer(state, action) {
  return action;
}

function Component({ items }) {
  const [selected, dispatch] = useReducer(reducer, "a");
  const syncSelection = () => {
    if (!items.includes(selected)) {
      dispatch(items[0]);
    }
  };
  syncSelection();
  return <div>{selected}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ items: ["a", "b"] }],
};
