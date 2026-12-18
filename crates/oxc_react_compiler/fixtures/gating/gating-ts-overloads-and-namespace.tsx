// @gating
export function Component(props: { a: string }): any;
export function Component(props: { a: number }): any;
export function Component(props: { a: string | number }) {
  return (
    <div>
      {Component.label}:{props.a}
    </div>
  );
}
export namespace Component {
  export const label = "ok";
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{ a: 42 }],
};
