// @compilationMode:"infer"
function Search({text, onMatch}) {
  const digits = /\d+/g;
  const handleClick = () => {
    digits.lastIndex = 0;
    const match = digits.exec(text);
    if (match) onMatch(match[0]);
  };
  return <button onClick={handleClick}>{text}</button>;
}

export const FIXTURE_ENTRYPOINT = {
  fn: Search,
  params: [{text: 'a1'}],
  sequentialRenders: [{text: 'a1'}, {text: 'a1'}, {text: 'b2'}],
};
