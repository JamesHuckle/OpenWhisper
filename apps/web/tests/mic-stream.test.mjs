import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { registerHooks } from "node:module";
import test from "node:test";

// The hook is loaded with a stand-in for "react" that runs it like one mounted
// component: state, refs and effects keep their slots across renders, a state
// change re-renders, and unmount runs every effect cleanup. While
// holdStateUpdates is set, a state change is dropped, as React drops an update
// still queued when the component unmounts.
const hookSlots = { component: null };
globalThis.__micStreamHookSlots = hookSlots;
const fakeReactSource = `
  const slots = globalThis.__micStreamHookSlots;
  const slot = (create) => {
    const c = slots.component;
    const i = c.index++;
    if (!(i in c.slots)) c.slots[i] = create();
    return c.slots[i];
  };
  export const useState = (initial) => {
    const c = slots.component;
    const s = slot(() => ({ value: initial }));
    return [s.value, (value) => {
      if (c.holdStateUpdates) return;
      s.value = value;
      c.render();
    }];
  };
  export const useRef = (initial) => slot(() => ({ current: initial }));
  export const useCallback = (fn) => fn;
  export const useEffect = (effect, deps) => {
    const c = slots.component;
    const s = slot(() => ({}));
    if (s.deps && deps.every((d, i) => Object.is(d, s.deps[i]))) return;
    s.deps = deps;
    c.pendingEffects.push(() => { s.cleanup?.(); s.cleanup = effect(); });
  };
`;
registerHooks({
  resolve: (specifier, context, nextResolve) =>
    specifier === "react"
      ? { url: `data:text/javascript,${encodeURIComponent(fakeReactSource)}`, shortCircuit: true }
      : nextResolve(specifier, context),
});
const { useMicStream, WAVE_HEIGHTS } = await import("../components/use-mic-stream.ts");

function mountMicStream() {
  const component = {
    slots: [],
    result: null,
    render() {
      component.index = 0;
      component.pendingEffects = [];
      hookSlots.component = component;
      component.result = useMicStream();
      component.pendingEffects.forEach((run) => run());
    },
    unmount() {
      component.slots.forEach((s) => s.cleanup?.());
    },
  };
  component.render();
  return component;
}

function fakeMicrophone() {
  const requests = [];
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      mediaDevices: {
        getUserMedia: (constraints) =>
          new Promise((resolve, reject) => requests.push({ constraints, resolve, reject })),
      },
    },
  });
  return requests;
}

function fakeStream() {
  const track = { stopped: 0, stop: () => track.stopped++ };
  return { track, getTracks: () => [track] };
}

test("one click asks for the microphone and a second click stops it", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const click = mic.result[1]();
  assert.deepEqual(requests.map((r) => r.constraints), [{ audio: true }]);
  const stream = fakeStream();
  requests[0].resolve(stream);
  await click;
  assert.equal(mic.result[0], stream);
  await mic.result[1]();
  assert.equal(mic.result[0], null);
  assert.ok(stream.track.stopped >= 1, "the live track is stopped");
  assert.equal(requests.length, 1);
});

test("a second click while permission is pending does not ask again", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const first = mic.result[1]();
  mic.result[1]();
  assert.equal(requests.length, 1);
  const stream = fakeStream();
  requests[0].resolve(stream);
  await first;
  assert.equal(mic.result[0], stream);
});

test("a refused permission leaves the microphone off and lets the user ask again", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const click = mic.result[1]();
  requests[0].reject(new Error("NotAllowedError"));
  await click;
  assert.equal(mic.result[0], null);
  mic.result[1]();
  assert.equal(requests.length, 2);
});

test("a stream granted after the control unmounts is stopped at once", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const click = mic.result[1]();
  mic.unmount();
  const stream = fakeStream();
  requests[0].resolve(stream);
  await click;
  assert.equal(stream.track.stopped, 1);
  assert.equal(mic.result[0], null);
});

test("a click through the handler from before an uncommitted grant turns the microphone off", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const toggleBeforeGrant = mic.result[1];
  const click = toggleBeforeGrant();
  mic.holdStateUpdates = true;
  const stream = fakeStream();
  requests[0].resolve(stream);
  await click;
  assert.equal(mic.result[0], null, "the granted stream was never committed");
  await toggleBeforeGrant();
  assert.equal(requests.length, 1, "the stale handler turns the microphone off, not on again");
  assert.equal(stream.track.stopped, 1);
});

test("unmounting before a granted stream's state commits still stops its tracks", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const click = mic.result[1]();
  mic.holdStateUpdates = true;
  const stream = fakeStream();
  requests[0].resolve(stream);
  await click;
  mic.unmount();
  assert.equal(stream.track.stopped, 1);
});

test("unmounting with the microphone on stops its tracks", async () => {
  const requests = fakeMicrophone();
  const mic = mountMicStream();
  const click = mic.result[1]();
  const stream = fakeStream();
  requests[0].resolve(stream);
  await click;
  mic.unmount();
  assert.equal(stream.track.stopped, 1);
});

test("the hero and demo microphones share the hook, the bar heights and MicIcon", async () => {
  assert.deepEqual(WAVE_HEIGHTS, [4, 8, 11, 7, 10, 5, 8]);
  for (const name of ["floating-mic", "demo-section"]) {
    const source = await readFile(new URL(`../components/${name}.tsx`, import.meta.url), "utf8");
    assert.match(source, /= useMicStream\(\);/, name);
    assert.match(source, /import \{ useMicStream, WAVE_HEIGHTS \} from "\.\/use-mic-stream";/, name);
    assert.match(source, /<MicIcon\n/, name);
    assert.match(source, /onKeyDown=\{\(e\) => e\.key === "Enter" && handle\w+\(\)\}/, name);
    assert.doesNotMatch(source, /getUserMedia|<svg[^>]*viewBox="0 0 24 24"[^>]*>\s*<path d="M12 2a3/, name);
  }
});
