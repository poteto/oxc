// @validateRefAccessDuringRender
import {useRef} from 'react';

function useWebObservers(options) {
  const ref = useRef(null);
  const io = new IntersectionObserver(() => ref.current, options);
  const mo = new MutationObserver(() => ref.current);
  const po = new PerformanceObserver(() => ref.current);
  const ro = new ReportingObserver(() => ref.current, options);
  const rzo = new ResizeObserver(() => ref.current);
  return [io, mo, po, ro, rzo];
}
