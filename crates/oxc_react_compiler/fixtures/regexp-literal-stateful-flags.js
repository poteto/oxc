function Component({str}) {
  const globalRe = /(\d+)/g;
  const globalMatch = globalRe.exec(str);
  const stickyRe = /(\d+)/y;
  const stickyMatch = stickyRe.exec(str);
  const testRe = /12/g;
  const matched = testRe.test(str);
  return (
    <div>
      {globalMatch ? globalMatch[1] : 'none'}:{globalRe.lastIndex}|
      {stickyMatch ? stickyMatch[1] : 'none'}:{stickyRe.lastIndex}|
      {String(matched)}:{testRe.lastIndex}
    </div>
  );
}

export const FIXTURE_ENTRYPOINT = {
  fn: Component,
  params: [{str: '12'}],
  sequentialRenders: [{str: '12'}, {str: '12'}, {str: '34'}, {str: '12'}],
};
