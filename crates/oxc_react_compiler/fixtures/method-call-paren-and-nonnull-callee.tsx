function Component(props: {items: string[]}) {
  const paren = (props.items.join)(',');
  const nonNull = props.items.join!(',');
  const cast = (props.items.join as any)(',');
  const optParen = (props.items.join)?.(',');
  return (
    <div>
      {paren}|{nonNull}|{cast}|{optParen}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{items: ['a', 'b']}],
  sequentialRenders: [
    {items: ['a', 'b']},
    {items: ['a', 'b']},
    {items: ['c', 'd']},
    {items: ['a', 'b']},
  ],
};
