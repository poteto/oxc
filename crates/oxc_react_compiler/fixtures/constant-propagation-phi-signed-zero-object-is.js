function Component({condition}) {
  let zeroThenNeg;
  let negThenZero;
  let bothNeg;
  if (condition) {
    zeroThenNeg = 0;
    negThenZero = -0;
    bothNeg = -0;
  } else {
    zeroThenNeg = -0;
    negThenZero = 0;
    bothNeg = -0;
  }
  return (
    <div>
      {String(Object.is(-0, zeroThenNeg))}|{String(Object.is(-0, negThenZero))}|
      {String(Object.is(-0, bothNeg))}|{bothNeg.toFixed(0)}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{condition: false}],
};
