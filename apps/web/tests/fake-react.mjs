// The website's components get this module in place of "react" (see
// load-components.mjs). While mount() renders a component its hooks run here,
// as in one mounted component: state, refs, callbacks and effects keep their
// slots across renders, refs get their elements, a state change re-renders, and
// unmount runs every effect cleanup. While holdStateUpdates is set, a state change is dropped, as
// React drops an update still queued when the component unmounts. Outside
// mount(), as when react-dom/server renders a page, the hooks are React's own.
import * as React from "react";

export * from "react";

let current = null;

function slot(create) {
  const i = current.index++;
  if (!(i in current.slots)) current.slots[i] = create();
  return current.slots[i];
}

const unchanged = (s, deps) => s.deps && deps.every((d, i) => Object.is(d, s.deps[i]));

export function useState(initial) {
  if (!current) return React.useState(initial);
  const component = current;
  const s = slot(() => ({ value: initial }));
  return [s.value, (value) => {
    if (component.holdStateUpdates) return;
    s.value = typeof value === "function" ? value(s.value) : value;
    component.render();
  }];
}

export function useRef(initial) {
  return current ? slot(() => ({ current: initial })) : React.useRef(initial);
}

export function useCallback(callback, deps) {
  if (!current) return React.useCallback(callback, deps);
  const s = slot(() => ({}));
  if (!unchanged(s, deps)) Object.assign(s, { callback, deps });
  return s.callback;
}

export function useEffect(effect, deps) {
  if (!current) return React.useEffect(effect, deps);
  const s = slot(() => ({}));
  if (unchanged(s, deps)) return;
  s.deps = deps;
  current.pendingEffects.push(() => { s.cleanup?.(); s.cleanup = effect(); });
}

/** Point each ref in the rendered elements at its element, which stands in for the DOM node. */
function attachRefs(rendered) {
  if (Array.isArray(rendered)) return rendered.forEach(attachRefs);
  if (!rendered?.props) return;
  if (rendered.props.ref) rendered.props.ref.current = rendered;
  attachRefs(rendered.props.children);
}

/** Mount a component or hook; `result` is what it last returned. */
export function mount(renderOnce) {
  const component = {
    slots: [],
    result: null,
    render() {
      component.index = 0;
      component.pendingEffects = [];
      current = component;
      try {
        component.result = renderOnce();
      } finally {
        current = null;
      }
      attachRefs(component.result);
      component.pendingEffects.forEach((run) => run());
    },
    unmount() {
      component.slots.forEach((s) => s.cleanup?.());
    },
  };
  component.render();
  return component;
}
