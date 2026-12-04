// A stand-in for the parts of the browser that tell a mounted component whether
// the visitor can see it: the viewport and the tab.

/** Put the fake browser in place, with nothing scrolled into view yet. `restore` takes it away. */
export function fakeViewport() {
  const observers = new Map();
  const listeners = new Set();
  globalThis.IntersectionObserver = class {
    constructor(callback) { this.callback = callback; }
    observe(element) { observers.set(this, element); }
    disconnect() { observers.delete(this); }
  };
  globalThis.document = {
    visibilityState: "visible",
    addEventListener: (type, listener) => type === "visibilitychange" && listeners.add(listener),
    removeEventListener: (type, listener) => type === "visibilitychange" && listeners.delete(listener),
  };
  return {
    observers,
    listeners,
    /** Report each crossing of the viewport's edge, in one batch. */
    scroll(...crossings) {
      for (const observer of observers.keys()) observer.callback(crossings.map((isIntersecting) => ({ isIntersecting })));
    },
    showTab(visible) {
      document.visibilityState = visible ? "visible" : "hidden";
      for (const listener of listeners) listener();
    },
    restore() {
      delete globalThis.IntersectionObserver;
      delete globalThis.document;
    },
  };
}
