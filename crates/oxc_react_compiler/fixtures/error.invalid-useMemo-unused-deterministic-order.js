// @validateNoVoidUseMemo
import { useMemo } from "react";

function Component(props) {
  useMemo(() => props.a + 1, [props.a]);
  const used = useMemo(() => props.b + 2, [props.b]);
  useMemo(() => props.c + 3, [props.c]);
  useMemo(() => props.d + 4, [props.d]);
  useMemo(() => props.e + 5, [props.e]);
  return <div>{used}</div>;
}
