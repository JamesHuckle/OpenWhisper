import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  CLOCK_CHECK_INTERVAL_MS,
  createMicrophoneCapture,
  CONTEXT_START_DEADLINE_MS,
} from "./microphone-capture";
import { PCM_FLUSH_REQUEST, PCM_FLUSHED, PCM_SAMPLE_RATE } from "./pcm-capture";

// Runs the page's microphone capture against small stand-ins for the browser's
// microphone, audio context and worklet node. `events` records, in order,
// what reaches the page and what is torn down.
let events: string[];
let contexts: FakeAudioContext[];
let workletNodes: FakeAudioWorkletNode[];
let failNextWorkletLoad: boolean;
// The next context's resume() never settles (WebKit during an audio interruption).
let stallNextResume: boolean;
// What the worklet does when the page asks for the tail: reply with it, or
// never answer (a stalled audio thread).
let workletAnswersFlush: boolean;
// How fast each new context's audio clock runs against real time (1 = real
// time), in order of creation; contexts past the list run at real time.
let clockSpeeds: number[];
const getUserMedia = vi.fn();

const audioNode = (name: string) => ({
  connect: vi.fn(),
  disconnect: vi.fn(() => events.push(`${name} disconnected`)),
});

class FakeAudioContext {
  state: AudioContextState = "running";
  sampleRate: number;
  readonly clockSpeed = clockSpeeds.shift() ?? 1;
  get currentTime() {
    return (performance.now() / 1000) * this.clockSpeed;
  }
  destination = audioNode("speaker");
  audioWorklet = {
    addModule: vi.fn(async () => {
      if (failNextWorkletLoad) {
        failNextWorkletLoad = false;
        throw new Error("worklet did not load");
      }
    }),
  };
  constructor(readonly options: AudioContextOptions) {
    this.sampleRate = options.sampleRate!;
    contexts.push(this);
  }
  private readonly resumeStalls = stallNextResume && !(stallNextResume = false);
  resume = () =>
    this.resumeStalls ? new Promise<void>(() => undefined) : Promise.resolve(void (this.state = "running"));
  suspend = async () => void (this.state = "suspended");
  close = async () => void (this.state = "closed");
  createMediaStreamSource = () => audioNode("source");
  createGain = () => ({ ...audioNode("gain"), gain: { value: 1 } });
}

class FakeAudioWorkletNode {
  connect = vi.fn();
  disconnect = vi.fn(() => events.push("worklet disconnected"));
  port = {
    onmessage: null as ((event: { data: ArrayBuffer | string }) => void) | null,
    postMessage: (message: string) => {
      events.push(`asked for ${message}`);
      if (message === PCM_FLUSH_REQUEST && workletAnswersFlush) this.answerFlush();
    },
  };
  // Sends the tail and the end of it, as the worklet does when asked.
  answerFlush() {
    this.port.onmessage?.({ data: new ArrayBuffer(512) });
    this.port.onmessage?.({ data: PCM_FLUSHED });
  }
  constructor() {
    workletNodes.push(this);
  }
}

// Its track fires "ended" when a test unplugs it.
function microphone(name = "microphone") {
  const track = Object.assign(new EventTarget(), {
    readyState: "live",
    stop: () => events.push(`${name} closed`),
  });
  const unplug = () => {
    track.readyState = "ended";
    track.dispatchEvent(new Event("ended"));
  };
  return { getTracks: () => [track], getAudioTracks: () => [track], unplug };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}

function setup(selectedMicrophoneId = "default") {
  const deps = {
    selectedMicrophoneId: () => selectedMicrophoneId,
    onFellBackToDefaultMicrophone: vi.fn(() => {
      selectedMicrophoneId = "default";
    }),
    onSourceChanged: vi.fn(),
    onAudioLost: vi.fn(),
    onEndedEarly: vi.fn(),
    log: vi.fn(),
  };
  const onAudio = (chunk: ArrayBuffer) => events.push(`audio ${chunk.byteLength} bytes`);
  return { capture: createMicrophoneCapture(deps), deps, onAudio };
}

beforeEach(() => {
  events = [];
  contexts = [];
  workletNodes = [];
  failNextWorkletLoad = false;
  stallNextResume = false;
  workletAnswersFlush = true;
  clockSpeeds = [];
  getUserMedia.mockReset().mockImplementation(async () => microphone());
  vi.stubGlobal("AudioContext", FakeAudioContext);
  vi.stubGlobal("AudioWorkletNode", FakeAudioWorkletNode);
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("microphone capture", () => {
  it("opens one context at the upload rate with no speaker, and keeps it between recordings", async () => {
    const { capture, onAudio } = setup("usb-mic");

    await capture.start(onAudio);
    await capture.stop();
    await capture.start(onAudio);

    expect(getUserMedia).toHaveBeenCalledWith({ audio: { deviceId: { exact: "usb-mic" } } });
    expect(contexts).toHaveLength(1);
    expect(contexts[0].options).toEqual({ sampleRate: PCM_SAMPLE_RATE, sinkId: { type: "none" } });
    expect(capture.isActive()).toBe(true);
    expect(capture.source()).not.toBeNull();
  });

  it.each(["OverconstrainedError", "NotFoundError"])(
    "falls back to the system default when the picked microphone is gone (%s)",
    async (errorName) => {
      // Bug (fixed in 70e22c6): a switched-off or unplugged microphone failed every recording.
      getUserMedia.mockRejectedValueOnce(new DOMException("gone", errorName));
      const { capture, deps, onAudio } = setup("usb-mic");

      await capture.start(onAudio);

      expect(getUserMedia.mock.calls).toEqual([
        [{ audio: { deviceId: { exact: "usb-mic" } } }],
        [{ audio: true }],
      ]);
      expect(deps.onFellBackToDefaultMicrophone).toHaveBeenCalledTimes(1);
      expect(deps.log).toHaveBeenCalledWith(`picked microphone unavailable (${errorName}); using the system default`);
      expect(capture.isActive()).toBe(true);
    },
  );

  it.each([
    ["a refused permission for the picked microphone", "usb-mic", "NotAllowedError"],
    ["a missing system default", "default", "NotFoundError"],
  ])("passes on %s without falling back", async (_case, microphoneId, errorName) => {
    const error = new DOMException("no", errorName);
    getUserMedia.mockRejectedValueOnce(error);
    const { capture, deps, onAudio } = setup(microphoneId);

    await expect(capture.start(onAudio)).rejects.toBe(error);

    expect(getUserMedia).toHaveBeenCalledTimes(1);
    expect(deps.onFellBackToDefaultMicrophone).not.toHaveBeenCalled();
    expect(capture.isActive()).toBe(false);
  });

  it("keeps the picked microphone when the system default does not open either", async () => {
    const error = new DOMException("none", "NotFoundError");
    getUserMedia.mockRejectedValueOnce(new DOMException("gone", "NotFoundError")).mockRejectedValueOnce(error);
    const { capture, deps, onAudio } = setup("usb-mic");

    await expect(capture.start(onAudio)).rejects.toBe(error);

    expect(deps.onFellBackToDefaultMicrophone).not.toHaveBeenCalled();
  });

  it("leaves the choice alone when a start discarded meanwhile falls back", async () => {
    // Bug: a cancelled start's fallback switched a newer recording's microphone to the default.
    const opening = deferred<unknown>();
    getUserMedia.mockRejectedValueOnce(new DOMException("gone", "NotFoundError")).mockReturnValueOnce(opening.promise);
    const { capture, deps, onAudio } = setup("usb-mic");
    const start = capture.start(onAudio);

    capture.discard();
    opening.resolve(microphone());
    await start;

    expect(deps.onFellBackToDefaultMicrophone).not.toHaveBeenCalled();
    expect(events).toEqual(["microphone closed"]);
  });

  it("keeps a microphone picked in the menu while the system default opens", async () => {
    // Bug: a slow fallback set the choice back to the system default.
    const opening = deferred<unknown>();
    getUserMedia.mockRejectedValueOnce(new DOMException("gone", "NotFoundError")).mockReturnValueOnce(opening.promise);
    let picked = "usb-mic";
    const { capture, deps, onAudio } = setup();
    deps.selectedMicrophoneId = () => picked;
    const start = capture.start(onAudio);

    picked = "headset";
    opening.resolve(microphone());
    await start;

    expect(deps.onFellBackToDefaultMicrophone).not.toHaveBeenCalled();
    expect(capture.isActive()).toBe(true);
  });

  it("delivers the last audio before tearing the capture down", async () => {
    const { capture, onAudio } = setup();
    await capture.start(onAudio);

    await capture.stop();

    expect(events).toEqual([
      `asked for ${PCM_FLUSH_REQUEST}`,
      "audio 512 bytes",
      "source disconnected",
      "worklet disconnected",
      "gain disconnected",
      "microphone closed",
    ]);
    expect(capture.isActive()).toBe(false);
    expect(capture.source()).toBeNull();
    expect(contexts[0].state).toBe("suspended");
  });

  it("stops waiting for the last audio after 250 ms", async () => {
    vi.useFakeTimers();
    workletAnswersFlush = false;
    const { capture, onAudio } = setup();
    await capture.start(onAudio);

    const stopped = capture.stop();
    await vi.advanceTimersByTimeAsync(249);
    expect(events).toEqual([`asked for ${PCM_FLUSH_REQUEST}`]);
    expect(capture.isActive()).toBe(true);

    await vi.advanceTimersByTimeAsync(1);
    await stopped;
    expect(events).toContain("worklet disconnected");
    expect(capture.isActive()).toBe(false);
  });

  it("tears down once when a second stop comes while the last audio is awaited", async () => {
    vi.useFakeTimers();
    workletAnswersFlush = false;
    const { capture, onAudio } = setup();
    await capture.start(onAudio);

    const stops = Promise.all([capture.stop(), capture.stop()]);
    await vi.advanceTimersByTimeAsync(250);
    await stops;

    expect(events.filter((event) => event === "worklet disconnected")).toHaveLength(1);
    expect(events.filter((event) => event === "microphone closed")).toHaveLength(1);
  });

  it("drops the unsent audio when a recording is discarded", async () => {
    const { capture, onAudio } = setup();
    await capture.start(onAudio);

    capture.discard();
    await vi.waitFor(() => expect(contexts[0].state).toBe("suspended"));

    expect(events).not.toContain(`asked for ${PCM_FLUSH_REQUEST}`);
    expect(events).toContain("worklet disconnected");
    expect(events).toContain("microphone closed");
    expect(capture.isActive()).toBe(false);
  });

  it("leaves a newer recording running when a discarded one was still awaiting its last audio", async () => {
    vi.useFakeTimers();
    workletAnswersFlush = false;
    const { capture, onAudio } = setup();
    getUserMedia.mockResolvedValueOnce(microphone("discarded microphone"));
    await capture.start(onAudio);

    const stopped = capture.stop();
    capture.discard();
    expect(events).toContain("discarded microphone closed");
    expect(capture.isActive()).toBe(false);
    await capture.start(onAudio);
    const newerSource = capture.source();
    events = [];
    await vi.advanceTimersByTimeAsync(250);
    await stopped;

    expect(events).toEqual([]);
    expect(capture.source()).toBe(newerSource);
    expect(contexts[0].state).toBe("running");
  });

  it("closes the microphone of a recording whose worklet could not be built", async () => {
    const { capture, onAudio } = setup();
    vi.stubGlobal("AudioWorkletNode", class {
      constructor() {
        throw new Error("no worklet");
      }
    });

    await expect(capture.start(onAudio)).rejects.toThrow("no worklet");
    expect(capture.isActive()).toBe(false);
    capture.discard();

    expect(events).toEqual(["microphone closed"]);
    expect(contexts[0].state).toBe("suspended");
  });

  it("closes the microphone once, whether a recording is discarded or stopped first", async () => {
    const { capture, onAudio } = setup();

    await capture.start(onAudio);
    capture.discard();
    expect(events.filter((event) => event === "microphone closed")).toHaveLength(1);

    events = [];
    await capture.start(onAudio);
    await capture.stop();
    capture.discard();
    expect(events.filter((event) => event === "microphone closed")).toHaveLength(1);
  });

  describe("discarded while it opens", () => {
    it("closes the microphone once it opens and captures nothing", async () => {
      const { capture, onAudio } = setup();
      const opening = deferred<unknown>();
      getUserMedia.mockReturnValueOnce(opening.promise);
      const start = capture.start(onAudio);

      capture.discard();
      opening.resolve(microphone());
      await start;

      expect(events).toEqual(["microphone closed"]);
      expect(capture.isActive()).toBe(false);
      expect(workletNodes).toHaveLength(0);
    });

    it("closes only its own microphone when a newer recording runs", async () => {
      const { capture, onAudio } = setup();
      const opening = deferred<unknown>();
      getUserMedia.mockReturnValueOnce(opening.promise);
      const start = capture.start(onAudio);
      capture.discard();
      await capture.start(onAudio);
      const newerSource = capture.source();

      opening.resolve(microphone("cancelled microphone"));
      await start;

      expect(events).toEqual(["cancelled microphone closed"]);
      expect(capture.source()).toBe(newerSource);
      expect(contexts[0].state).toBe("running");

      await capture.stop();
      expect(events).toContain("microphone closed");
    });

    // The microphone is open, and the audio context is still resuming.
    async function discardedWhileResuming() {
      const { capture, onAudio } = setup();
      await capture.start(onAudio);
      await capture.stop();
      events = [];
      const resuming = deferred<void>();
      const resume = vi.spyOn(contexts[0], "resume").mockImplementationOnce(async () => {
        await resuming.promise;
        contexts[0].state = "running";
      });
      getUserMedia.mockResolvedValueOnce(microphone("cancelled microphone"));
      const start = capture.start(onAudio);
      await vi.waitFor(() => expect(resume).toHaveBeenCalled());
      capture.discard();
      return { capture, onAudio, start, resumed: resuming.resolve };
    }

    it("suspends the audio context again when it was still resuming", async () => {
      const { capture, start, resumed } = await discardedWhileResuming();

      resumed();
      await start;

      expect(events).toEqual(["cancelled microphone closed"]);
      expect(capture.isActive()).toBe(false);
      expect(contexts[0].state).toBe("suspended");
    });

    it("leaves the audio context running for a newer recording", async () => {
      const { capture, onAudio, start, resumed } = await discardedWhileResuming();
      await capture.start(onAudio);
      const newerSource = capture.source();

      resumed();
      await start;

      expect(events).toEqual(["cancelled microphone closed"]);
      expect(capture.source()).toBe(newerSource);
      expect(contexts[0].state).toBe("running");
    });
  });

  it("rebuilds a context the system closed between recordings", async () => {
    const { capture, onAudio } = setup();
    await capture.start(onAudio);
    await capture.stop();
    await contexts[0].close();

    await capture.start(onAudio);

    expect(contexts).toHaveLength(2);
    expect(contexts[1].state).toBe("running");
    expect(workletNodes).toHaveLength(2);
    expect(capture.isActive()).toBe(true);
  });

  it("fails a start whose audio context never runs, and builds a fresh one for the next", async () => {
    // Bug: a resume() left pending kept the recording starting for ever, and
    // the next recording waited on the same context.
    vi.useFakeTimers();
    stallNextResume = true;
    const { capture, onAudio } = setup();
    const failed = expect(capture.start(onAudio)).rejects.toThrow(
      `audio context not running after ${CONTEXT_START_DEADLINE_MS} ms`,
    );

    await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);
    await failed;
    expect(contexts[0].state).toBe("closed");
    capture.discard();

    await capture.start(onAudio);
    expect(contexts).toHaveLength(2);
    expect(capture.isActive()).toBe(true);
  });

  it("closes a context whose setup never finishes when the start's deadline passes", async () => {
    // Bug: the deadline closed the context only once its setup finished, so a
    // stalled suspend() left every timed-out start's context open.
    vi.useFakeTimers();
    vi.stubGlobal(
      "AudioContext",
      class extends FakeAudioContext {
        suspend = () => new Promise<undefined>(() => undefined);
      },
    );
    const { capture, onAudio } = setup();
    for (const attempt of [0, 1]) {
      const failed = expect(capture.start(onAudio)).rejects.toThrow(
        `audio context not running after ${CONTEXT_START_DEADLINE_MS} ms`,
      );
      await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);
      await failed;
      capture.discard();
      expect(contexts[attempt].state).toBe("closed");
    }
    expect(contexts).toHaveLength(2);
  });

  it("closes a timed-out start's context once when its setup then fails", async () => {
    vi.useFakeTimers();
    let failSetup!: (error: Error) => void;
    vi.stubGlobal(
      "AudioContext",
      class extends FakeAudioContext {
        suspend = () => new Promise<undefined>((_, reject) => (failSetup = reject));
      },
    );
    const { capture, onAudio } = setup();
    const failed = expect(capture.start(onAudio)).rejects.toThrow("audio context not running");
    await vi.advanceTimersByTimeAsync(0);
    const close = vi.spyOn(contexts[0], "close");
    await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);
    await failed;

    failSetup(new Error("suspend failed"));
    await vi.advanceTimersByTimeAsync(0);

    expect(close).toHaveBeenCalledTimes(1);
  });

  it("builds no extra context when a timed-out start's setup finishes after a newer recording started", async () => {
    // Bug: the late setup found its context closed, dropped the newer
    // recording's context from the cache and resumed one nobody owned.
    vi.useFakeTimers();
    const setupDone = deferred<undefined>();
    vi.stubGlobal(
      "AudioContext",
      class extends FakeAudioContext {
        suspend = contexts.length === 1 ? () => setupDone.promise : async () => void (this.state = "suspended");
      },
    );
    const { capture, onAudio } = setup();
    const failed = expect(capture.start(onAudio)).rejects.toThrow(
      `audio context not running after ${CONTEXT_START_DEADLINE_MS} ms`,
    );
    await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);
    await failed;
    capture.discard();
    await capture.start(onAudio);

    setupDone.resolve(undefined);
    await vi.advanceTimersByTimeAsync(0);
    await capture.stop();
    await capture.start(onAudio);

    expect(contexts.map((context) => context.state)).toEqual(["closed", "running"]);
  });

  it("leaves the context running for a newer recording when a discarded start's deadline passes", async () => {
    vi.useFakeTimers();
    const { capture, onAudio } = setup();
    await capture.start(onAudio);
    await capture.stop();
    vi.spyOn(contexts[0], "resume").mockImplementationOnce(() => new Promise<void>(() => undefined));
    void capture.start(onAudio).catch(() => undefined);
    await vi.advanceTimersByTimeAsync(1_000);
    capture.discard();
    await capture.start(onAudio);

    await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);

    expect(contexts[0].state).toBe("running");
    expect(capture.isActive()).toBe(true);
  });

  it("builds the context again at the next recording when the warm-up failed", async () => {
    failNextWorkletLoad = true;
    const { capture, deps, onAudio } = setup();

    capture.warmUp();
    await vi.waitFor(() =>
      expect(deps.log).toHaveBeenCalledWith("audio capture warm-up failed=worklet did not load"),
    );
    expect(contexts[0].state).toBe("closed");

    await capture.start(onAudio);

    expect(contexts).toHaveLength(2);
    expect(contexts[1].state).toBe("running");
    expect(capture.isActive()).toBe(true);
  });

  describe("unplugged microphone", () => {
    async function recording() {
      const plugged = microphone();
      getUserMedia.mockResolvedValueOnce(plugged);
      const page = setup();
      await page.capture.start(page.onAudio);
      return { ...page, unplug: plugged.unplug };
    }

    it("ends the recording once, keeping its last audio", async () => {
      // Bug: the recording ran on in silence, and later words were lost with no message.
      const { capture, deps, unplug } = await recording();

      unplug();
      await vi.waitFor(() => expect(deps.onEndedEarly).toHaveBeenCalled());

      expect(events).toEqual([
        `asked for ${PCM_FLUSH_REQUEST}`,
        "audio 512 bytes",
        "source disconnected",
        "worklet disconnected",
        "gain disconnected",
        "microphone closed",
      ]);
      expect(capture.isActive()).toBe(false);
      expect(deps.onEndedEarly).toHaveBeenCalledTimes(1);
    });

    it.each(["before", "after"])("leaves the ending to a Stop pressed just %s it", async (order) => {
      const { capture, deps, unplug } = await recording();

      if (order === "after") unplug();
      const stopped = capture.stop();
      if (order === "before") unplug();
      await stopped;

      expect(events.filter((event) => event === "audio 512 bytes")).toHaveLength(1);
      expect(events.filter((event) => event === "microphone closed")).toHaveLength(1);
      expect(deps.onEndedEarly).not.toHaveBeenCalled();
    });

    it("leaves a newer recording running when a discarded one's microphone goes", async () => {
      const { capture, deps, onAudio, unplug } = await recording();
      capture.discard();
      await capture.start(onAudio);

      unplug();
      await new Promise((resolve) => setTimeout(resolve));

      expect(capture.isActive()).toBe(true);
      expect(deps.onEndedEarly).not.toHaveBeenCalled();
    });

    it("fails a start whose microphone went while the audio context was starting", async () => {
      const unplugged = microphone();
      unplugged.unplug();
      getUserMedia.mockResolvedValueOnce(unplugged);
      const { capture, onAudio } = setup();

      await expect(capture.start(onAudio)).rejects.toThrow("The microphone was disconnected");
    });
  });

  describe("audio clock check", () => {
    // Three checks: the first sets the start, the next two cover half a second.
    const FIRST_VERDICT_MS = CLOCK_CHECK_INTERVAL_MS * 3;
    beforeEach(() => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "performance"] });
    });
    // The microphone's first sound reaches the page through the newest worklet.
    function hearSound() {
      workletNodes[workletNodes.length - 1].port.onmessage?.({ data: new Int16Array([0, 120, -80]).buffer });
    }

    it("ignores the clock while the microphone has given no sound yet", async () => {
      // Bug: on 10 Dec 2026 every Mac recording's start-up stall moved it to a
      // fresh context, which delayed its first sound by about a second more.
      clockSpeeds = [0.3];
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);

      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS * 4);

      expect(contexts).toHaveLength(1);
      expect(deps.onSourceChanged).not.toHaveBeenCalled();
    });

    it("moves a recording whose audio clock runs at half speed to a fresh context, keeping its audio", async () => {
      // Bug: on 10 Dec 2026 a Bluetooth headset switch left the shared
      // context's clock at about 45% speed, and every recording for 30 minutes
      // kept 44-48% of its sound.
      clockSpeeds = [0.45];
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      const slowSource = capture.source();
      events = [];

      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS);

      expect(deps.log).toHaveBeenCalledWith(
        "audio clock at 45% of real time; moving the recording to a fresh audio context",
      );
      expect(events).toEqual([
        `asked for ${PCM_FLUSH_REQUEST}`,
        "audio 512 bytes",
        "source disconnected",
        "worklet disconnected",
        "gain disconnected",
      ]);
      expect(contexts).toHaveLength(2);
      expect(contexts[0].state).toBe("closed");
      expect(contexts[1].state).toBe("running");
      expect(capture.isActive()).toBe(true);
      expect(capture.source()).not.toBe(slowSource);
      expect(deps.onSourceChanged).toHaveBeenCalledTimes(1);

      // The fresh context runs at real time: nothing more happens.
      await vi.advanceTimersByTimeAsync(5_000);
      expect(contexts).toHaveLength(2);
      expect(deps.onAudioLost).not.toHaveBeenCalled();

      // The next recording uses the fresh context.
      await capture.stop();
      await capture.start(onAudio);
      expect(contexts).toHaveLength(2);
      expect(contexts[1].state).toBe("running");
    });

    it("reports the lost sound once when the fresh context runs slow too", async () => {
      clockSpeeds = [0.45, 0.5];
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();

      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS * 2);
      await vi.advanceTimersByTimeAsync(5_000);

      expect(contexts).toHaveLength(2);
      expect(deps.onAudioLost).toHaveBeenCalledTimes(1);
      expect(deps.onAudioLost.mock.calls[0][0]).toBeCloseTo(0.5);
      expect(deps.log).toHaveBeenCalledWith(
        "audio clock still at 50% of real time after a rebuild; audio is being lost",
      );
      expect(capture.isActive()).toBe(true);
    });

    it("ends the recording early, keeping its audio, when the fresh context cannot be built", async () => {
      // Bug: the microphone stayed open and the recording ran on with no audio.
      clockSpeeds = [0.45];
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);
      events = [];
      hearSound();
      failNextWorkletLoad = true;

      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS);

      expect(events).toEqual([
        "audio 6 bytes",
        `asked for ${PCM_FLUSH_REQUEST}`,
        "audio 512 bytes",
        "source disconnected",
        "worklet disconnected",
        "gain disconnected",
        "microphone closed",
      ]);
      expect(capture.isActive()).toBe(false);
      expect(deps.onEndedEarly).toHaveBeenCalledTimes(1);
      expect(deps.onAudioLost).not.toHaveBeenCalled();
    });

    it("ends the recording early, keeping its audio, when the fresh context never starts", async () => {
      // Bug: a resume() left pending kept the recording running with no audio
      // and the microphone open.
      clockSpeeds = [0.45];
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      stallNextResume = true;
      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS);
      events = [];

      await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);

      expect(events).toEqual(["microphone closed"]);
      expect(capture.isActive()).toBe(false);
      expect(capture.source()).toBeNull();
      expect(contexts).toHaveLength(2);
      expect(contexts[1].state).toBe("closed");
      expect(deps.onEndedEarly).toHaveBeenCalledTimes(1);
      expect(deps.onSourceChanged).not.toHaveBeenCalled();

      // The next recording builds a context of its own.
      await capture.start(onAudio);
      expect(contexts).toHaveLength(3);
      expect(capture.isActive()).toBe(true);
    });

    it.each([
      ["the last audio is awaited", false],
      ["the fresh context starts", true],
    ])("ends the recording once when the microphone goes while %s", async (_step, answersFlush) => {
      workletAnswersFlush = answersFlush;
      clockSpeeds = [0.45];
      const plugged = microphone();
      getUserMedia.mockResolvedValueOnce(plugged);
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      stallNextResume = answersFlush;
      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS);

      plugged.unplug();
      await vi.advanceTimersByTimeAsync(250);
      expect(capture.isActive()).toBe(false);
      await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);

      expect(events.filter((event) => event === "microphone closed")).toHaveLength(1);
      expect(deps.onEndedEarly).toHaveBeenCalledTimes(1);
      expect(deps.onSourceChanged).not.toHaveBeenCalled();
    });

    it("does not keep a fresh context that never started for the next recording when stopped meanwhile", async () => {
      // Bug: the next recording waited on the stalled context's resume() for ever.
      clockSpeeds = [0.45];
      const { capture, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      stallNextResume = true;
      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS);
      await capture.stop();

      await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS);

      expect(contexts).toHaveLength(2);
      expect(contexts[1].state).toBe("closed");
      await capture.start(onAudio);
      expect(contexts).toHaveLength(3);
      expect(capture.isActive()).toBe(true);
    });

    it("leaves a fresh context a newer recording waits on open when a discarded rebuild's deadline passes", async () => {
      clockSpeeds = [0.45];
      const { capture, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      stallNextResume = true;
      await vi.advanceTimersByTimeAsync(FIRST_VERDICT_MS);
      capture.discard();
      await vi.advanceTimersByTimeAsync(1_000);
      const newer = expect(capture.start(onAudio)).rejects.toThrow("audio context not running");

      await vi.advanceTimersByTimeAsync(CONTEXT_START_DEADLINE_MS - 1_000);
      expect(contexts[1].state).not.toBe("closed");

      // The newer recording's own deadline closes it.
      await vi.advanceTimersByTimeAsync(1_000);
      await newer;
      expect(contexts[1].state).toBe("closed");
    });

    it("leaves a clock that keeps real time alone", async () => {
      const { capture, deps, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();

      await vi.advanceTimersByTimeAsync(10_000);

      expect(contexts).toHaveLength(1);
      expect(deps.log.mock.calls.flat().filter((line) => line.includes("audio clock"))).toEqual([]);
    });

    it("stops checking once the recording stops", async () => {
      clockSpeeds = [1];
      const { capture, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      await capture.stop();
      // A suspended context's clock stands still, which is not a slow clock.
      vi.spyOn(contexts[0], "currentTime", "get").mockReturnValue(0);

      await vi.advanceTimersByTimeAsync(5_000);

      expect(contexts).toHaveLength(1);
      expect(contexts[0].state).toBe("suspended");
    });

    it.each([
      ["the move asks first", FIRST_VERDICT_MS],
      ["Stop asks first", FIRST_VERDICT_MS - 1],
    ])("keeps the last audio and builds no fresh context when stopped while moving (%s)", async (_order, beforeStop) => {
      // Bug: Stop and the move each asked for the tail, and the move could
      // drop the handler Stop waited on and build a context Stop never read.
      workletAnswersFlush = false;
      clockSpeeds = [0.45];
      const { capture, onAudio } = setup();
      await capture.start(onAudio);
      hearSound();
      events = [];
      await vi.advanceTimersByTimeAsync(beforeStop);

      const stopped = capture.stop();
      await vi.advanceTimersByTimeAsync(100);
      workletNodes[0].answerFlush();
      await vi.advanceTimersByTimeAsync(500);
      await stopped;

      expect(events).toEqual([
        `asked for ${PCM_FLUSH_REQUEST}`,
        "audio 512 bytes",
        "source disconnected",
        "worklet disconnected",
        "gain disconnected",
        "microphone closed",
      ]);
      expect(capture.isActive()).toBe(false);
      expect(contexts).toHaveLength(1);
      expect(contexts[0].state).toBe("suspended");
    });
  });
});
