// @compilationMode:"infer"
import {useState} from 'react';

function Component(props) {
  const [state] = (useState)(props.initial);
  return [state, props.label];
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{initial: 1, label: 'a'}],
  sequentialRenders: [
    {initial: 1, label: 'a'},
    {initial: 1, label: 'a'},
    {initial: 1, label: 'b'},
    {initial: 1, label: 'a'},
  ],
};
