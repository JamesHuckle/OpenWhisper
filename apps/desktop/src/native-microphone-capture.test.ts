import { afterEach, describe, expect, it, vi } from "vitest";
import { createNativeMicrophoneCapture, isMacApp, withBrowserFallback } from "./native-microphone-capture";

// Runs the Mac's native capture against a stand-in for Rust: `invoke` records
// the commands, and `sendFromRust` delivers what Rust sends on the channel.
function setup(selectedMicrophone = "default") {
  const calls: [string, Record<string, unknown>][] = [];
  let onMessage: (chunk: ArrayBuffer) => void = () => undefined;
  let finishOpening: () => void = () => undefined;
  let holdOpening = false;
  const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
    calls.push([command, args ?? {}]);
    if (command === "native_microphone_start") {
      if (holdOpening) await new Promise<void>((resolve) => (finishOpening = resolve));
      return { device: "MacBook Pro Microphone", fellBack: selectedMicrophone !== "default", sampleRate: 48_000 };
    }
    if (command === "native_microphone_stop" && args?.keepTail) {
      onMessage(new Int16Array([5, 6]).buffer);
      onMessage(new ArrayBuffer(0));
    }
  });
  const deps = {
    invoke: invoke as never,
    openChannel: (handler: (chunk: ArrayBuffer) => void) => {
      onMessage = handler;
      return "channel";
    },
    selectedMicrophoneId: () => selectedMicrophone,
    onFellBackToDefaultMicrophone: vi.fn(),
    onEndedEarly: vi.fn(),
    log: vi.fn(),
  };
  const heard: number[] = [];
  return {
    capture: createNativeMicrophoneCapture(deps),
    deps,
    calls,
    heard,
    onAudio: (chunk: ArrayBuffer) => heard.push(...new Int16Array(chunk)),
    sendFromRust: (...samples: number[]) => onMessage(new Int16Array(samples).buffer),
    holdOpening() {
      holdOpening = true;
      return () => finishOpening();
    },
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("native microphone capture", () => {
  it("opens the picked microphone in Rust and passes its audio on", async () => {
    const run = setup();

    await run.capture.start(run.onAudio);
    run.sendFromRust(1, 2, 3);

    expect(run.calls).toEqual([
      ["native_microphone_start", { captureId: 1, microphone: "default", onAudio: "channel" }],
    ]);
    expect(run.heard).toEqual([1, 2, 3]);
    expect(run.capture.isActive()).toBe(true);
    expect(run.capture.meterInput()).not.toBeNull();
  });

  it("keeps the last samples Rust sends after the stop", async () => {
    const run = setup();
    await run.capture.start(run.onAudio);

    await run.capture.stop();

    expect(run.calls.at(-1)).toEqual(["native_microphone_stop", { captureId: 1, keepTail: true }]);
    expect(run.heard).toEqual([5, 6]);
    expect(run.capture.isActive()).toBe(false);
    expect(run.capture.meterInput()).toBeNull();
    expect(run.deps.onEndedEarly).not.toHaveBeenCalled();
  });

  it("ends the recording once when the microphone goes away", async () => {
    // Bug: the pill kept recording nothing, with no message.
    const run = setup();
    await run.capture.start(run.onAudio);
    run.sendFromRust(1, 2);

    run.sendFromRust();

    expect(run.heard).toEqual([1, 2]);
    expect(run.capture.isActive()).toBe(false);
    expect(run.deps.onEndedEarly).toHaveBeenCalledTimes(1);
  });

  it("fails a start whose microphone went away as it opened", async () => {
    const run = setup();
    const opened = run.holdOpening();
    const start = run.capture.start(run.onAudio);

    run.sendFromRust();
    opened();

    await expect(start).rejects.toThrow("The microphone was disconnected");
    expect(run.deps.onEndedEarly).not.toHaveBeenCalled();
  });

  it("stops waiting for the last samples after 250 ms", async () => {
    vi.useFakeTimers();
    const run = setup();
    run.deps.invoke = vi.fn(async () => ({ device: "", fellBack: false, sampleRate: 48_000 })) as never;
    const capture = createNativeMicrophoneCapture(run.deps);
    await capture.start(run.onAudio);

    let stopped = false;
    void capture.stop().then(() => (stopped = true));
    await vi.advanceTimersByTimeAsync(249);
    expect(stopped).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(stopped).toBe(true);
  });

  it("fails the stop when Rust cannot confirm it", async () => {
    const run = setup();
    await run.capture.start(run.onAudio);
    run.deps.invoke = vi.fn(async () => Promise.reject(new Error("not confirmed"))) as never;

    await expect(run.capture.stop()).rejects.toThrow("not confirmed");
  });

  it("drops audio after a discard and closes the microphone without its tail", async () => {
    const run = setup();
    await run.capture.start(run.onAudio);

    run.capture.discard();
    run.sendFromRust(9);
    run.sendFromRust();

    expect(run.heard).toEqual([]);
    expect(run.deps.onEndedEarly).not.toHaveBeenCalled();
    expect(run.calls.at(-1)).toEqual(["native_microphone_stop", { captureId: 1, keepTail: false }]);
    expect(run.capture.isActive()).toBe(false);
  });

  it("closes a microphone discarded while it was opening, once it opens", async () => {
    const run = setup();
    const opened = run.holdOpening();
    const start = run.capture.start(run.onAudio);

    run.capture.discard();
    opened();
    await start;

    expect(run.calls.at(-1)).toEqual(["native_microphone_stop", { captureId: 1, keepTail: false }]);
    expect(run.capture.isActive()).toBe(false);
  });

  it("makes the system default the choice when the picked microphone is gone", async () => {
    const run = setup("USB Microphone");

    await run.capture.start(run.onAudio);

    expect(run.calls[0][1].microphone).toBe("USB Microphone");
    expect(run.deps.onFellBackToDefaultMicrophone).toHaveBeenCalledTimes(1);
  });

  it("keeps a microphone picked in the menu while the system default opens", async () => {
    const run = setup("USB Microphone");
    let picked = "USB Microphone";
    run.deps.selectedMicrophoneId = () => picked;
    const opened = run.holdOpening();
    const start = run.capture.start(run.onAudio);

    picked = "AirPods";
    opened();
    await start;

    expect(run.deps.onFellBackToDefaultMicrophone).not.toHaveBeenCalled();
  });

  it("logs when audio and sound first arrive, and how much audio was kept", async () => {
    const run = setup();
    await run.capture.start(run.onAudio);

    run.sendFromRust(0, 0);
    run.sendFromRust(7);
    await run.capture.stop();

    const lines = run.deps.log.mock.calls.flat().join("\n");
    expect(lines).toMatch(/first audio chunk after_ms=\d+/);
    expect(lines).toMatch(/first sound after_ms=\d+ silent_audio_before_ms=0/);
    expect(lines).toMatch(/audio kept ms=\d+ of wall ms=\d+/);
  });
});

describe("browser fallback", () => {
  function captureStub(name: string, events: string[], failStart = false) {
    let active = false;
    return {
      start: vi.fn(async () => {
        events.push(`${name} start`);
        if (failStart) throw new Error("no microphone");
        active = true;
      }),
      isActive: () => active,
      stop: vi.fn(async () => {
        events.push(`${name} stop`);
        active = false;
      }),
      discard: vi.fn(() => events.push(`${name} discard`)),
      meterInput: () => null,
    };
  }

  it("records with the browser's microphone when the native one fails to open", async () => {
    const events: string[] = [];
    const log = vi.fn();
    const capture = withBrowserFallback(captureStub("native", events, true), captureStub("browser", events), log);

    await capture.start(() => undefined);
    expect(capture.isActive()).toBe(true);
    await capture.stop();

    expect(events).toEqual(["native start", "browser start", "browser stop"]);
    expect(log).toHaveBeenCalledWith("native microphone failed=no microphone; using the browser microphone");
  });

  it("never opens the browser's microphone for a start discarded while the native one opened", async () => {
    const events: string[] = [];
    const native = captureStub("native", events);
    let failOpening = (_error: Error) => undefined as void;
    native.start.mockImplementation(async () => {
      events.push("native start");
      await new Promise<void>((_resolve, reject) => {
        failOpening = reject;
      });
    });
    const capture = withBrowserFallback(native, captureStub("browser", events), vi.fn());

    const starting = capture.start(() => undefined);
    capture.discard();
    failOpening(new Error("no microphone"));
    await starting;

    expect(events).toEqual(["native start", "native discard"]);
    expect(capture.isActive()).toBe(false);
  });

  it("uses the native microphone again at the next recording", async () => {
    const events: string[] = [];
    const native = captureStub("native", events, true);
    const capture = withBrowserFallback(native, captureStub("browser", events), vi.fn());
    await capture.start(() => undefined);
    native.start.mockImplementation(async () => void events.push("native start"));

    await capture.start(() => undefined);
    await capture.stop();

    expect(events.slice(-2)).toEqual(["native start", "native stop"]);
  });

  it("is used only in the Mac app", () => {
    vi.stubGlobal("navigator", { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15" });
    expect(isMacApp()).toBe(true);
    vi.stubGlobal("navigator", { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Edg/131.0.0.0" });
    expect(isMacApp()).toBe(false);
  });
});
