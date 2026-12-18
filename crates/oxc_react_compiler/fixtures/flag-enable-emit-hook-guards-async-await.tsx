// @enableEmitHookGuards
import { useRef } from "react";

async function Component(props: { x: Promise<number>; cond: boolean }) {
  const ref = useRef(await props.x);
  const ref2 = useRef(props.cond ? await props.x : 0);
  return <div onClick={() => [ref.current, ref2.current]} />;
}
