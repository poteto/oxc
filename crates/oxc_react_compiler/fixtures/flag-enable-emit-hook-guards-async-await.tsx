// @enableEmitHookGuards
import * as React from "react";
import { useRef } from "react";

function useSpread(...args: any[]) {
  return args.length;
}

async function Component(props: { x: Promise<number>; cond: boolean }) {
  const ref = useRef(await props.x);
  const ref2 = useRef(props.cond ? await props.x : 0);
  const value = React.useRef(await props.x);
  const pair = [props.cond, props.x];
  const spread = useSpread(...pair, await props.x);
  return <div onClick={() => [ref.current, ref2.current, value.current, spread]} />;
}

export const FIXTURE_ENTRYPOINT = {
  // React does not support async Client Components, so only check that the output parses.
  fn: () => typeof Component,
  params: [],
};
