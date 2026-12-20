// @script @disableNonForgetInSprout
const third = ({ let }) => let;
const fourth = (...let) => let;

function Component(props) {
  "use no memo";
  return third({ let: props.a }) + ":" + fourth(props.b, props.c).join(",");
}

exports = {
  FIXTURE_ENTRYPOINT: {
    fn: Component,
    params: [{ a: "ok", b: 1, c: 2 }],
  },
};
