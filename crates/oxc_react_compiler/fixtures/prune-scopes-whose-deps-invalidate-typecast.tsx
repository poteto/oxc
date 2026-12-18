import {useState} from 'react';

function Component(props: {v: number}) {
  const x = [] as any;
  useState(0);
  x.push(props.v);
  return <div>{[x]}</div>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{v: 1}],
  sequentialRenders: [{v: 1}, {v: 1}, {v: 2}, {v: 1}],
};
