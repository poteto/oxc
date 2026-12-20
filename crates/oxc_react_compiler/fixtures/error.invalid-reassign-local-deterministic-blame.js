// @panicThreshold:"none"
function ComponentA({ c1, c2 }) {
  let a = 0;
  let b = 0;
  let c = 0;
  const f1 = () => {
    a = 1;
  };
  const f2 = () => {
    b = 2;
  };
  const f3 = () => {
    c = 3;
  };
  let fnRef;
  if (c1) {
    fnRef = f1;
  } else if (c2) {
    fnRef = f2;
  } else {
    fnRef = f3;
  }
  const wrapper = () => fnRef();
  return <button onClick={wrapper}>{a + b + c}</button>;
}

function ComponentB({ c1, c2 }) {
  const pad0 = 0;
  const pad1 = 1;
  const pad2 = 2;
  const pad3 = 3;
  const pad4 = 4;
  const pad5 = 5;
  let a = 0;
  let b = 0;
  let c = 0;
  const f1 = () => {
    a = 1;
  };
  const f2 = () => {
    b = 2;
  };
  const f3 = () => {
    c = 3;
  };
  let fnRef;
  if (c1) {
    fnRef = f1;
  } else if (c2) {
    fnRef = f2;
  } else {
    fnRef = f3;
  }
  const wrapper = () => fnRef();
  return (
    <button onClick={wrapper}>
      {pad0 + pad1 + pad2 + pad3 + pad4 + pad5 + a + b + c}
    </button>
  );
}

function ComponentMapA({ c1 }) {
  let a = 0;
  let b = 0;
  const g1 = () => () => {
    a = 1;
  };
  const g2 = () => () => {
    b = 2;
  };
  const handlers = [1, 2].map(c1 ? g1 : g2);
  return <button onClick={handlers}>{a + b}</button>;
}

function ComponentMapB({ c1 }) {
  const pad0 = 0;
  let a = 0;
  let b = 0;
  const g1 = () => () => {
    a = 1;
  };
  const g2 = () => () => {
    b = 2;
  };
  const handlers = [1, 2].map(c1 ? g1 : g2);
  return <button onClick={handlers}>{pad0 + a + b}</button>;
}
