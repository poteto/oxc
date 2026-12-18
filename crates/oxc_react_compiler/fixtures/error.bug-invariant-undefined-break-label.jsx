function Component(props) {
  const y = [];
  switch (props.a) {
    case 1:
      do {
        if (props.c) {
          break;
        }
        return null;
      } while (props.b);
    default:
      y.push(2);
  }
  return <div>{y}</div>;
}
