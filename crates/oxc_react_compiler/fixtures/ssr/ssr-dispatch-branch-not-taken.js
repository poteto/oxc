// @outputMode:"ssr"
import { useReducer } from "react";

function reducer(state, action) {
  return action === "reset" ? 0 : state + 1;
}

function Component({ reset }) {
  const [state, dispatch] = useReducer(reducer, 5);
  const getLabel = () => {
    if (reset) {
      dispatch("reset");
    }
    return "label:" + state;
  };
  return <div>{getLabel()}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ reset: false }],
};
