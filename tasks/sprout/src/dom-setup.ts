import { JSDOM } from "jsdom";

// Initialize JSDOM globals before `react-dom` / `@testing-library/react` import
// so React's `canUseDOM` and input event feature detection run against JSDOM.
if (typeof globalThis.window === "undefined" || typeof globalThis.document === "undefined") {
  const { window: testWindow } = new JSDOM(undefined);
  (globalThis as any).document = testWindow.document;
  (globalThis as any).window = testWindow.window;
}
