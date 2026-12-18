// @outputMode:"ssr"
import { useReducer, useState } from "react";

function Component({ x }) {
  const [val, setVal] = useState(0);
  if (x !== val) {
    setVal(x);
  }
  const [state, dispatch] = useReducer((_, next) => next, 0);
  const liveDispatch = typeof dispatch;
  return (
    <div>
      {val}:{state}:{liveDispatch}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ x: 1 }],
};
