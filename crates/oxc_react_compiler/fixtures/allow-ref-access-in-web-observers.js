// @validateRefAccessDuringRender
import {useRef} from 'react';

class Observer {
  constructor(callback, options) {
    this.callback = callback;
    this.options = options;
  }
}
for (const name of [
  'IntersectionObserver',
  'MutationObserver',
  'PerformanceObserver',
  'ReportingObserver',
  'ResizeObserver',
]) {
  globalThis[name] = Observer;
}

function useWebObservers(options) {
  const ref = useRef(null);
  const io = new IntersectionObserver(() => ref.current, options);
  const mo = new MutationObserver(() => ref.current);
  const po = new PerformanceObserver(() => ref.current);
  const ro = new ReportingObserver(() => ref.current, options);
  const rzo = new ResizeObserver(() => ref.current);
  return [io, mo, po, ro, rzo];
}

function Component({root}) {
  const observers = useWebObservers(root);
  return observers.map(observer => String(observer.options)).join(',');
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{root: 'a'}],
  sequentialRenders: [{root: 'a'}, {root: 'a'}, {root: 'b'}],
};
