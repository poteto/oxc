// @script @expectNothingCompiled
const { c: _c } = require("react/compiler-runtime");
const React = require("react");

function Component(props) {
  const $ = _c(2);
  let t0;
  if ($[0] !== props.name) {
    t0 = <div>{props.name}</div>;
    $[0] = props.name;
    $[1] = t0;
  } else {
    t0 = $[1];
  }
  return t0;
}

exports = {
  FIXTURE_ENTRYPOINT: {
    fn: Component,
    params: [{ name: "React Compiler" }],
    sequentialRenders: [{ name: "React Compiler" }, { name: "React Compiler" }],
  },
};
