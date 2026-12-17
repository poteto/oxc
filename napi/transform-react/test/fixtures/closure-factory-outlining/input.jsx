export function Comp({ a, b }) {
  const readA = () => a;
  const readB = () => b;
  return <button onClick={() => [readA(), readB()]} />;
}
