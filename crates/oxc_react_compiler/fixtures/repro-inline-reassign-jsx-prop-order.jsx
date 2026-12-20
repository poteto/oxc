// @compilationMode:"infer"
import {Stringify} from 'shared-runtime';

function Component({n, list}) {
  let pending = n;
  return <Stringify value={pending} next={(pending = 'done')} items={list.map(x => x + 1)} />;
}

const list = [1, 2];

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{n: 1, list}],
  sequentialRenders: [{n: 1, list}, {n: 1, list}, {n: 5, list}, {n: 1, list}],
};
