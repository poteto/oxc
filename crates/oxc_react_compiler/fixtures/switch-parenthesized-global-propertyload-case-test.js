const Values = {Property: 1};

function Component(props) {
  switch (props.value) {
    case (Values).Property: {
      return <div>yes</div>;
    }
    default: {
      return <div>no</div>;
    }
  }
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{value: 1}],
  sequentialRenders: [{value: 1}, {value: 1}, {value: 2}, {value: 1}],
};
