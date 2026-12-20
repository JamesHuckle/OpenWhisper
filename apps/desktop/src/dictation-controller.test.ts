import { describe, expect, it } from "vitest";
import {
  createDictationController,
  type AudioCapture,
  type DictationDeps,
  type WidgetState,
  type WorkerSessionEvent,
} from "./dictation-controller";
import { DEFAULT_TRANSCRIPTION_MODEL, LIVE_TRANSCRIPTION_MODEL } from "./models";
import { PCM_CHUNK_FRAMES, Pcm16Chunker } from "./pcm-capture";
import { createRealtimeSmokeRun } from "./realtime-smoke";

type Call = { command: string; args: unknown; headers?: Record<string, string> };
type Deferred = { resolve: (value: unknown) => void; reject: (error: unknown) => void };

// What the app answers when a test does not hold or fail a command.
const ANSWERS: Record<string, unknown> = {
  recording_begin: "rec-1",
  worker_start_session: { session_id: "s-1" },
  recording_import: "imported-1",
  insert_final_text: { outcome: "pasted" },
  type_to_target: { outcome: "typed" },
};

/**
 * A fake Tauri invoke that records every call. A held command stays pending
 * until the test answers it, so calls can be resolved in any order.
 */
function fakeInvoke() {
  const calls: Call[] = [];
  const held = new Map<string, Deferred[]>();
  const holding = new Set<string>();
  const failing = new Map<string, unknown>();
  const answers = { ...ANSWERS };
  // With trackWriters, the app's open WAV writers, as lib.rs keeps them:
  // recording_begin opens one, an audio chunk for a closed recording is
  // refused, and recording_finish closes it.
  let writers: Set<string> | null = null;
  const refusedChunks: string[] = [];

  // What the app does as it answers a command; a held one does it when answered.
  function runInApp(command: string, value: unknown) {
    if (writers && command === "recording_begin") writers.add(value as string);
  }

  const invoke = (command: string, args?: unknown, options?: { headers?: unknown }) => {
    const headers = options?.headers as Record<string, string> | undefined;
    calls.push({ command, args, headers });
    if (failing.has(command)) return Promise.reject(failing.get(command));
    if (writers && command === "recording_append_chunk" && !writers.has(headers!["recording-id"])) {
      refusedChunks.push(headers!["recording-id"]);
      return Promise.reject(new Error("This recording is no longer being saved"));
    }
    if (writers && command === "recording_finish") {
      writers.delete((args as { recordingId: string }).recordingId);
    }
    if (holding.has(command)) {
      return new Promise((resolve, reject) => {
        const answer = (value: unknown) => {
          runInApp(command, value);
          resolve(value);
        };
        held.set(command, [...(held.get(command) ?? []), { resolve: answer, reject }]);
      });
    }
    runInApp(command, answers[command]);
    return Promise.resolve(answers[command]);
  };

  return {
    invoke,
    calls,
    answers,
    hold: (command: string) => holding.add(command),
    /** Answers later calls of a held command at once; calls already held stay held. */
    stopHolding: (command: string) => holding.delete(command),
    trackWriters: () => {
      writers = new Set();
    },
    /** Recordings whose audio chunks the app refused because their writer was closed. */
    refusedChunks,
    fail: (command: string, error: unknown) => failing.set(command, error),
    /** Fails the oldest held call of a command. */
    reject(command: string, error: unknown) {
      const waiting = held.get(command)?.shift();
      if (!waiting) throw new Error(`${command} is not waiting`);
      waiting.reject(error);
    },
    /** Answers the oldest held call of a command. */
    release(command: string, value?: unknown) {
      const waiting = held.get(command)?.shift();
      if (!waiting) throw new Error(`${command} is not waiting`);
      waiting.resolve(value ?? answers[command]);
    },
    named: (command: string) => calls.filter((call) => call.command === command),
    commands: () => calls.map((call) => call.command),
  };
}

function fakeCapture() {
  let onAudio: ((chunk: ArrayBuffer) => void) | null = null;
  let active = false;
  // As in microphone-capture.ts: a start discarded while it opens captures nothing.
  let latestStart: object | null = null;
  let startHeld: Promise<void> | null = null;
  let stopHeld: Promise<void> | null = null;
  let finishStop = () => undefined as void;
  let rejectStop = (_error: unknown) => undefined as void;
  // Set by failEveryStop: every stop fails and leaves the microphone open.
  let stopError: unknown = null;
  const capture: AudioCapture = {
    start: async (send) => {
      const thisStart = {};
      latestStart = thisStart;
      const opening = startHeld;
      startHeld = null;
      await opening;
      if (latestStart !== thisStart) return;
      onAudio = send;
      active = true;
    },
    isActive: () => active,
    stop: async () => {
      if (stopHeld) await stopHeld;
      if (stopError) throw stopError;
      active = false;
    },
    discard: () => {
      latestStart = null;
      active = false;
    },
  };
  return {
    capture,
    /** Keeps the next start waiting, as microphone permission does, until the returned call. */
    holdNextStart() {
      let opens = () => undefined as void;
      startHeld = new Promise((resolve) => {
        opens = resolve;
      });
      return () => opens();
    },
    /** Keeps stop waiting, as the worklet does for its last samples, until finishStop. */
    holdStop() {
      stopHeld = new Promise((resolve, reject) => {
        finishStop = () => {
          stopHeld = null;
          resolve();
        };
        rejectStop = (error) => {
          stopHeld = null;
          reject(error);
        };
      });
    },
    finishStop: () => finishStop(),
    /** Fails the held stop, as when the microphone cannot be closed cleanly. */
    failStop: (error: unknown) => rejectStop(error),
    /** Fails every later stop; only discard closes the microphone then. */
    failEveryStop(error: unknown) {
      stopError = error;
    },
    /** Sends captured PCM bytes, all set to value. */
    hear(bytes: number, value = 1) {
      this.hearChunk(new Uint8Array(bytes).fill(value).buffer);
    },
    /** Sends one captured chunk of PCM. */
    hearChunk(chunk: ArrayBuffer) {
      if (!onAudio) throw new Error("capture has not started");
      onAudio(chunk);
    },
  };
}

// A full chunk from the audio worklet.
const CHUNK = PCM_CHUNK_FRAMES * 2;

// overrides replaces any of the page's parts, such as how settings load.
function setup(model = DEFAULT_TRANSCRIPTION_MODEL, overrides: Partial<DictationDeps> = {}) {
  const app = fakeInvoke();
  const mic = fakeCapture();
  const states: WidgetState[] = [];
  const toasts: string[] = [];
  const failures: { message: string; recordingId: string | null }[] = [];
  const logs: string[] = [];
  const changes = { recordings: 0 };
  // What the pill showed as transcript text, and how often it was cleared.
  const pill = { shown: [] as { text: string; final: boolean }[], cleared: 0 };
  // The model the menu has selected; a test may change it between recordings.
  const config = { model };
  const dictation = createDictationController({
    invoke: app.invoke,
    capture: mic.capture,
    settings: async () => ({ hasOpenaiApiKey: true, transcriptionModel: config.model }),
    apiKeyKnownMissing: () => false,
    setState: (next) => states.push(next),
    showToast: (message) => toasts.push(message),
    showFailure: (message, recordingId) => failures.push({ message, recordingId }),
    clearNotice: () => undefined,
    startMeter: () => undefined,
    stopMeter: () => undefined,
    showTranscript: (text, final) => pill.shown.push({ text, final }),
    clearTranscript: () => {
      pill.cleared += 1;
    },
    recordingsChanged: () => {
      changes.recordings += 1;
    },
    closeMenu: () => undefined,
    log: (message) => logs.push(message),
    ...overrides,
  });
  return { app, mic, dictation, states, toasts, failures, logs, config, changes, pill };
}

async function settle() {
  for (let i = 0; i < 5; i++) await new Promise((resolve) => setTimeout(resolve, 0));
}

function sessionEvent(event: WorkerSessionEvent["event"]): WorkerSessionEvent {
  return { session_id: "s-1", event };
}

async function startRecording(dictation: ReturnType<typeof setup>["dictation"]) {
  await dictation.toggleRecording();
  expect(dictation.state).toBe("recording");
}

/** The audio a call sent to the app. */
function bytesSent(call: Call): number[] {
  return Array.from(new Uint8Array(call.args as ArrayBuffer));
}

/** Returns a function that captures that many frames of sound, as the audio worklet does. */
function workletCapture(mic: ReturnType<typeof setup>["mic"]) {
  const chunker = new Pcm16Chunker();
  return (frames: number) => {
    for (const chunk of chunker.push(new Float32Array(frames).fill(0.5))) mic.hearChunk(chunk);
  };
}

/** The first byte of every chunk sent to the app, with its recording. */
function audioSent(app: ReturnType<typeof setup>["app"]) {
  return app
    .named("recording_append_chunk")
    .map((call) => `${call.headers!["recording-id"]}:${bytesSent(call)[0]}`);
}

describe("dictation controller", () => {
  it("shows the listening pill before anything is awaited", () => {
    const { app, dictation, states } = setup();

    void dictation.toggleRecording();

    expect(states).toEqual(["starting"]);
    expect(app.calls).toEqual([]);
  });

  it("starts capture before the backup opens, and the session only after it has", async () => {
    const { app, dictation } = setup();
    app.hold("recording_begin");

    void dictation.toggleRecording();
    await settle();

    expect(dictation.state).toBe("recording");
    expect(app.commands()).toEqual(["capture_paste_target", "recording_begin"]);
    // The app itself saves the source as the microphone.
    expect(app.named("recording_begin")[0].args).toEqual({
      name: expect.stringMatching(/^Recording ./),
      live: false,
    });
    app.release("recording_begin");
    await settle();
    expect(app.commands()).toContain("worker_start_session");
  });

  it("records while the paste target and backup are slow, and starts the session only after both", async () => {
    const { app, mic, dictation } = setup();
    app.hold("capture_paste_target");
    app.hold("recording_begin");
    app.hold("worker_start_session");

    void dictation.toggleRecording();
    await settle();
    // Neither has answered, yet the microphone is capturing and the pill shows recording.
    expect(dictation.state).toBe("recording");
    expect(mic.capture.isActive()).toBe(true);
    expect(app.commands()).toEqual(["capture_paste_target", "recording_begin"]);

    app.release("recording_begin");
    await settle();
    expect(app.commands()).not.toContain("worker_start_session");

    app.release("capture_paste_target");
    await settle();
    expect(app.commands()).toContain("worker_start_session");
    // A slow session never takes the recording pill away.
    expect(dictation.state).toBe("recording");
    app.release("worker_start_session");
    await settle();
    expect(dictation.state).toBe("recording");
  });

  it("saves the audio and marks it failed when the paste target fails after capture begins", async () => {
    const { app, mic, dictation, failures } = setup();
    app.hold("capture_paste_target");
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);

    app.reject("capture_paste_target", new Error("no target"));
    await settle();
    app.release("recording_begin");
    await settle();

    const saved = app.named("recording_append_chunk");
    expect(saved.map((call) => call.headers)).toEqual([{ "recording-id": "rec-1" }]);
    expect(bytesSent(saved[0])).toEqual(Array(100).fill(7));
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "no target" },
    ]);
    expect(failures).toEqual([{ message: "no target", recordingId: "rec-1" }]);
    expect(app.commands()).not.toContain("worker_start_session");
    expect(dictation.state).toBe("idle");
  });

  it("closes a start cancelled while its backup opens without waiting for the paste target", async () => {
    const { app, mic, dictation } = setup();
    app.hold("capture_paste_target");
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);
    await dictation.cancelTranscription();

    const ran: string[][] = [];
    const task = dictation.runOnceIdle(async () => void ran.push(app.commands()));
    app.release("recording_begin");
    await task;

    // The paste target never answered, yet the audio is saved and closed.
    expect(ran).toHaveLength(1);
    expect(ran[0]).toContain("recording_append_chunk");
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(app.commands()).not.toContain("worker_start_session");
  });

  it.each([
    ["Standard", DEFAULT_TRANSCRIPTION_MODEL],
    ["Live", LIVE_TRANSCRIPTION_MODEL],
  ])("opens no %s session for a start cancelled while the paste target is still locking", async (_mode, model) => {
    const { app, dictation } = setup(model);
    app.hold("capture_paste_target");
    void dictation.toggleRecording();
    await settle();
    expect(dictation.state).toBe("recording");
    // The backup is open; only the paste target is still answering.
    expect(app.commands()).toEqual(["capture_paste_target", "recording_begin"]);

    await dictation.toggleRecording();
    await dictation.cancelTranscription();
    expect(dictation.state).toBe("idle");
    app.release("capture_paste_target");
    await settle();

    expect(app.commands()).not.toContain("worker_start_session");
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  it("asks for a Standard session when Live is saved while a Standard recording starts", async () => {
    const { app, config, dictation } = setup();
    app.hold("recording_begin");

    void dictation.toggleRecording();
    await settle();
    // Saving Live now changes the model the app would use for a plain session.
    config.model = LIVE_TRANSCRIPTION_MODEL;
    app.release("recording_begin");
    await settle();

    expect(app.named("worker_start_session").map((call) => call.args)).toEqual([{}]);
    await dictation.toggleRecording();
    await settle();
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", sessionId: "s-1" },
    ]);
    expect(app.named("recording_begin")[0].args).toMatchObject({ live: false });
  });

  it("transcribes the saved recording when the app opens a Standard session for a Live one", async () => {
    // Standard was saved after this dictation chose Live, or its Live
    // connection could not open, so the app opened Standard.
    const { app, mic, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    app.answers.worker_start_session = { session_id: "s-1", live: false };
    await startRecording(dictation);

    mic.hear(CHUNK, 1);
    // No text is typed into the field before the recording is transcribed.
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "Hi" }));
    await dictation.toggleRecording();
    await settle();

    expect(app.commands()).not.toContain("type_to_target");
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", sessionId: "s-1" },
    ]);
  });

  it("sends Standard audio only to the backup and transcribes the saved file once", async () => {
    const { app, mic, dictation, states } = setup();
    await startRecording(dictation);

    mic.hear(CHUNK, 1);
    mic.hear(100, 2);
    await dictation.toggleRecording();
    await settle();

    expect(app.named("worker_finalize_session_audio")).toEqual([
      { command: "worker_finalize_session_audio", args: { recordingId: "rec-1", sessionId: "s-1" } },
    ]);
    // Audio goes as raw bytes, with the recording named in a header.
    const backup = app.named("recording_append_chunk");
    expect(backup.map((call) => call.headers)).toEqual([
      { "recording-id": "rec-1" },
      { "recording-id": "rec-1" },
    ]);
    expect(backup.map((call) => bytesSent(call).length)).toEqual([CHUNK, 100]);
    expect(states.at(-1)).toBe("transcribing");
  });

  it("sends every Live chunk to the app once, as it is recorded, then finalizes", async () => {
    const { app, mic, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    await startRecording(dictation);

    mic.hear(CHUNK, 1);
    mic.hear(CHUNK, 2);
    await settle();

    // The app streams this recording's audio to its session.
    expect(app.named("recording_begin")[0].args).toMatchObject({ live: true });
    expect(app.named("worker_start_session").map((call) => call.args)).toEqual([
      { recordingId: "rec-1" },
    ]);
    expect(app.calls.filter((call) => call.args instanceof ArrayBuffer)).toHaveLength(2);
    expect(audioSent(app)).toEqual(["rec-1:1", "rec-1:2"]);

    await dictation.toggleRecording();
    await settle();
    expect(app.named("worker_finalize_session_audio")).toEqual([
      {
        command: "worker_finalize_session_audio",
        args: { sessionId: "s-1", recordingId: "rec-1" },
      },
    ]);
  });

  it("sends a Live recording's first audio while its session still opens, 128 ms after capture began", async () => {
    const { app, mic, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    const capture = workletCapture(mic);
    app.hold("recording_begin");
    app.hold("worker_start_session");
    void dictation.toggleRecording();
    await settle();

    capture(2048);
    app.release("recording_begin");
    await settle();
    capture(1024);
    await settle();

    expect(app.named("recording_append_chunk").map((call) => bytesSent(call).length)).toEqual([4096]);
  });

  it.each([
    ["first 256 ms", 6144],
    // Bug: 341 ms chunks lost the last 256 ms here.
    ["first 597 ms", 14336],
  ])("saves the %s of a recording cancelled while the audio worklet never answers", async (_time, frames) => {
    const { app, mic, dictation } = setup();
    await startRecording(dictation);
    workletCapture(mic)(frames);

    // The fake microphone stops without sending any held-back samples.
    await dictation.cancelTranscription();

    expect(app.named("recording_append_chunk").flatMap(bytesSent)).toHaveLength(frames * 2);
    expect(dictation.state).toBe("idle");
  });

  it("dictates the development smoke run's audio as a normal Live dictation and pastes its result", async () => {
    const microphone = fakeCapture();
    const smoke = createRealtimeSmokeRun(microphone.capture, async () => ({
      hasOpenaiApiKey: true,
      transcriptionModel: LIVE_TRANSCRIPTION_MODEL,
    }));
    const { app, dictation } = setup(LIVE_TRANSCRIPTION_MODEL, { capture: smoke.capture });
    app.answers.worker_start_session = { session_id: "s-1", live: true };

    await smoke.run(dictation, [btoa("\x01"), btoa("\x02")], 0);
    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Hello world" }));

    expect(app.named("worker_start_session")[0].args).toEqual({ recordingId: "rec-1" });
    expect(audioSent(app)).toEqual(["rec-1:1", "rec-1:2"]);
    // As for any dictation, the app may fall back to Standard; the Windows
    // driver fails a run whose app log shows that it did.
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { sessionId: "s-1", recordingId: "rec-1" },
    ]);
    expect(app.named("insert_final_text").map((call) => call.args)).toEqual([{ text: "Hello world" }]);
    expect(dictation.state).toBe("idle");
    // The next dictation records the microphone again.
    await startRecording(dictation);
    expect(microphone.capture.isActive()).toBe(true);
  });

  it("refuses the development smoke run unless Live transcription is chosen", async () => {
    const smoke = createRealtimeSmokeRun(fakeCapture().capture, async () => ({
      hasOpenaiApiKey: true,
      transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL,
    }));
    const { app, dictation } = setup(DEFAULT_TRANSCRIPTION_MODEL, { capture: smoke.capture });

    await expect(smoke.run(dictation, [btoa("\x01")], 0)).rejects.toThrow("Choose Live");

    expect(app.calls).toEqual([]);
  });

  it("types Live pieces into the field until the app stops typing", async () => {
    const { app, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    await startRecording(dictation);

    app.answers.type_to_target = { outcome: "stopped", reason: "window_changed" };
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "Hello" }));
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: " there" }));
    await settle();

    expect(app.named("type_to_target").map((call) => call.args)).toEqual([{ text: "Hello" }]);
  });

  describe("Live text that arrives while its session's id is still on its way", () => {
    // The app streams the opening words before it answers worker_start_session.
    async function firstTextBeforeItsSession() {
      const env = setup(LIVE_TRANSCRIPTION_MODEL);
      env.app.hold("worker_start_session");
      void env.dictation.toggleRecording();
      await settle();
      void env.dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "Hello" }));
      await settle();
      expect(env.pill.shown).toEqual([]);
      return env;
    }

    it("is shown and typed, in order, once the id arrives", async () => {
      const { app, dictation, pill } = await firstTextBeforeItsSession();

      app.release("worker_start_session");
      await settle();
      await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: " there" }));
      await settle();

      expect(pill.shown.map(({ text }) => text)).toEqual(["Hello", "Hello there"]);
      expect(app.named("type_to_target").map((call) => call.args)).toEqual([
        { text: "Hello" },
        { text: " there" },
      ]);
    });

    it.each(["cancelled", "failed"])("never holds up the next dictation's once its start is %s", async (end) => {
      const { app, dictation, pill } = await firstTextBeforeItsSession();
      if (end === "cancelled") await dictation.cancelTranscription();
      else app.reject("worker_start_session", new Error("No session"));
      await settle();
      expect(dictation.state).toBe("idle");

      app.stopHolding("worker_start_session");
      app.answers.worker_start_session = { session_id: "s-2" };
      await startRecording(dictation);
      await dictation.receiveSessionEvent({ session_id: "s-2", event: { type: "partial", text: "Next" } });

      expect(pill.shown.map(({ text }) => text)).toEqual(["Next"]);
    });
  });

  it("saves the audio and marks it cancelled when cancelled while recording_begin is pending", async () => {
    const { app, mic, dictation, toasts } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);

    await dictation.cancelTranscription();
    expect(dictation.state).toBe("idle");
    expect(toasts).toEqual(["Transcription cancelled. Its audio is still being saved."]);

    app.release("recording_begin");
    await settle();
    expect(toasts.slice(1)).toEqual(["The cancelled dictation's audio is saved."]);
    const saved = app.named("recording_append_chunk");
    expect(saved).toHaveLength(1);
    expect(saved[0].headers).toEqual({ "recording-id": "rec-1" });
    expect(bytesSent(saved[0])).toEqual(Array(100).fill(7));
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(app.commands()).not.toContain("worker_start_session");
  });

  it.each([
    ["opened", "recording_begin"],
    ["sent its audio", "recording_append_chunk"],
    ["written", "recording_wait_until_saved"],
  ])("warns when a backup still opening at the cancel could not be %s", async (_step, command) => {
    const { app, mic, dictation, failures, toasts } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);
    await dictation.cancelTranscription();
    expect(toasts).toEqual(["Transcription cancelled. Its audio is still being saved."]);

    if (command === "recording_begin") {
      app.reject(command, new Error("Disk full"));
    } else {
      app.fail(command, new Error("Disk full"));
      app.release("recording_begin");
    }
    await settle();

    expect(toasts.slice(1)).toEqual(["The cancelled dictation's audio could not all be saved."]);
    expect(failures).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  it("runs an idle task only once a cancelled start's backup has saved its audio and closed", async () => {
    // F1 (2026-11-29): the update installer closes the app.
    const { app, mic, dictation } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);
    await dictation.cancelTranscription();

    const ran: string[][] = [];
    const task = dictation.runOnceIdle(async () => void ran.push(app.commands()));
    await settle();
    expect(ran).toEqual([]);

    app.release("recording_begin");
    await task;
    expect(ran).toHaveLength(1);
    expect(ran[0]).toContain("recording_append_chunk");
    expect(ran[0]).toContain("recording_finish");
  });

  it("opens the next recording while a cancelled start's backup still opens, and keeps both open until each ends", async () => {
    const { app, mic, dictation, failures } = setup();
    app.trackWriters();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);
    await dictation.stopRecording();
    await dictation.cancelTranscription();
    expect(dictation.state).toBe("idle");

    // The hold shortcut starts the next recording while the first file is still opening.
    app.stopHolding("recording_begin");
    app.answers.recording_begin = "rec-2";
    void dictation.pressToTalkStart();
    await settle();
    expect(dictation.state).toBe("recording");
    expect(app.named("recording_begin")).toHaveLength(2);

    // The first file opens and is closed as cancelled; the second stays open.
    app.release("recording_begin", "rec-1");
    await settle();
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);

    mic.hear(CHUNK, 9);
    await dictation.pressToTalkStop();
    await settle();

    const saved = app.named("recording_append_chunk");
    expect(saved.map((call) => call.headers)).toEqual([
      { "recording-id": "rec-1" },
      { "recording-id": "rec-2" },
    ]);
    expect(app.refusedChunks).toEqual([]);
    expect(failures).toEqual([]);
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-2", sessionId: "s-1" },
    ]);
  });

  it("runs an idle task only once a cancelled start's backup has saved, after a newer start's microphone failed", async () => {
    const { app, mic, dictation } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);
    await dictation.cancelTranscription();
    mic.capture.start = async () => {
      throw new Error("microphone busy");
    };
    await dictation.pressToTalkStart();
    await settle();
    expect(dictation.state).toBe("idle");

    const ran: string[][] = [];
    const task = dictation.runOnceIdle(async () => void ran.push(app.commands()));
    await settle();
    expect(ran).toEqual([]);

    app.release("recording_begin");
    await task;
    expect(ran[0]).toContain("recording_finish");
  });

  describe("cancelled while the microphone is still opening", () => {
    const CANCELLED = { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" };

    // Starts a recording and cancels it before its microphone opens.
    async function cancelledWhileOpening() {
      const meter = { starts: 0 };
      const run = setup(DEFAULT_TRANSCRIPTION_MODEL, { startMeter: () => void (meter.starts += 1) });
      const micOpens = run.mic.holdNextStart();
      const start = run.dictation.toggleRecording();
      await settle();
      await run.dictation.cancelTranscription();
      return { ...run, meter, micOpens, start };
    }

    it("keeps the pill idle and the microphone closed, and saves the backup as cancelled", async () => {
      const { app, mic, dictation, states, meter, micOpens, start } = await cancelledWhileOpening();

      micOpens();
      await start;

      expect(states).toEqual(["starting", "idle"]);
      expect(dictation.state).toBe("idle");
      expect(meter.starts).toBe(0);
      expect(mic.capture.isActive()).toBe(false);
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([CANCELLED]);
      expect(app.commands()).not.toContain("worker_start_session");
    });

    it("runs an idle task and opens the next recording while the microphone still never opens", async () => {
      const { app, dictation } = await cancelledWhileOpening();
      await dictation.runOnceIdle(async () => undefined);

      app.answers.recording_begin = "rec-2";
      await startRecording(dictation);

      expect(dictation.currentRecordingId).toBe("rec-2");
      expect(app.named("worker_start_session")).toHaveLength(1);
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([CANCELLED]);
    });

    it("leaves a newer recording running", async () => {
      const { app, mic, dictation, states, meter, micOpens, start } = await cancelledWhileOpening();
      app.answers.recording_begin = "rec-2";
      const newer = dictation.toggleRecording();
      await settle();
      mic.hear(CHUNK, 9);

      micOpens();
      await start;
      await newer;
      await settle();

      expect(states).toEqual(["starting", "idle", "starting", "recording"]);
      expect(meter.starts).toBe(1);
      expect(mic.capture.isActive()).toBe(true);
      expect(dictation.currentRecordingId).toBe("rec-2");
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([CANCELLED]);
      expect(app.named("recording_append_chunk").map((call) => call.headers)).toEqual([
        { "recording-id": "rec-2" },
      ]);
    });
  });

  it("logs a cancelled backup whose metadata could not be saved and still lists it", async () => {
    const { app, dictation, logs, changes } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    await dictation.cancelTranscription();
    const before = changes.recordings;

    app.fail("recording_finish", new Error("Disk full"));
    app.release("recording_begin");
    await settle();

    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(logs).toContain("recording metadata update failed=Disk full");
    expect(changes.recordings).toBe(before + 1);
  });

  it("fails a dictation whose session could not start and keeps its recording", async () => {
    const { app, mic, dictation, failures, states } = setup();
    app.fail("worker_start_session", new Error("Could not connect"));

    await dictation.toggleRecording();
    await settle();

    expect(failures).toEqual([{ message: "Could not connect", recordingId: "rec-1" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "Could not connect" },
    ]);
    expect(mic.capture.isActive()).toBe(false);
    expect(states.at(-1)).toBe("idle");
    expect(dictation.state).toBe("idle");
  });

  it("saves the microphone's last samples when cancelled during a stop while recording_begin is pending", async () => {
    const { app, mic, dictation } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);

    mic.holdStop();
    const stopping = dictation.stopRecording();
    const cancelling = dictation.cancelTranscription();
    app.release("recording_begin");
    await settle();
    mic.hear(50, 8);
    mic.finishStop();
    await Promise.all([stopping, cancelling]);
    await settle();

    const saved = app.named("recording_append_chunk").map(bytesSent);
    expect(saved.flat()).toEqual([...Array(100).fill(7), ...Array(50).fill(8)]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
  });

  describe("audio of a start cancelled while recording_begin is pending", () => {
    const cancelledRec1 = {
      recordingId: "rec-1",
      status: "cancelled",
      transcript: "",
      error: "Cancelled by user",
    };

    // Cancels a start whose first file is still opening and which heard 100
    // bytes of 7; a later start's file opens at once as rec-2, in session s-2.
    async function cancelWhileBackupOpens(test: ReturnType<typeof setup>) {
      const { app, mic, dictation } = test;
      app.trackWriters();
      app.hold("recording_begin");
      void dictation.toggleRecording();
      await settle();
      mic.hear(100, 7);
      await dictation.cancelTranscription();
      expect(dictation.state).toBe("idle");
      app.stopHolding("recording_begin");
      app.answers.recording_begin = "rec-2";
      app.answers.worker_start_session = { session_id: "s-2" };
    }

    function savedAudio(app: ReturnType<typeof setup>["app"]) {
      return app
        .named("recording_append_chunk")
        .map((call) => [call.headers!["recording-id"], ...new Set(bytesSent(call))]);
    }

    it("is saved before its recording is finished, without sound heard after the cancel", async () => {
      const test = setup();
      const { app, mic } = test;
      await cancelWhileBackupOpens(test);
      mic.hear(CHUNK, 8);

      app.release("recording_begin", "rec-1");
      await settle();

      expect(savedAudio(app)).toEqual([["rec-1", 7]]);
      const commands = app.commands();
      expect(commands.indexOf("recording_append_chunk")).toBeLessThan(
        commands.indexOf("recording_finish"),
      );
    });

    it("is logged when it cannot be saved, and never fails the next recording", async () => {
      const test = setup();
      const { app, dictation, logs, failures } = test;
      await cancelWhileBackupOpens(test);
      void dictation.pressToTalkStart();
      await settle();

      app.fail("recording_append_chunk", new Error("Disk full"));
      app.release("recording_begin", "rec-1");
      await settle();

      expect(logs.filter((line) => line.includes("append failed"))).toEqual([
        "recording append failed=Disk full",
      ]);
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([cancelledRec1]);
      await dictation.pressToTalkStop();
      await settle();
      expect(failures).toEqual([]);
      expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
        { recordingId: "rec-2", sessionId: "s-2" },
      ]);
    });

    it("never reaches the Live recording started meanwhile, whose own audio goes to its own file", async () => {
      const test = setup(LIVE_TRANSCRIPTION_MODEL);
      const { app, mic, dictation } = test;
      await cancelWhileBackupOpens(test);
      void dictation.pressToTalkStart();
      await settle();
      mic.hear(CHUNK, 9);

      app.release("recording_begin", "rec-1");
      await settle();

      expect(savedAudio(app)).toEqual([
        ["rec-2", 9],
        ["rec-1", 7],
      ]);
      expect(app.refusedChunks).toEqual([]);
      expect(app.named("worker_start_session").map((call) => call.args)).toEqual([
        { recordingId: "rec-2" },
      ]);
    });

    it("is saved without waiting for the next recording's microphone to stop", async () => {
      const test = setup();
      const { app, mic, dictation } = test;
      await cancelWhileBackupOpens(test);
      void dictation.pressToTalkStart();
      await settle();
      mic.holdStop();
      const stopping = dictation.pressToTalkStop();
      await settle();

      app.release("recording_begin", "rec-1");
      await settle();
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([cancelledRec1]);

      mic.hear(50, 9);
      mic.finishStop();
      await stopping;
      await settle();
      expect(savedAudio(app)).toEqual([
        ["rec-1", 7],
        ["rec-2", 9],
      ]);
    });
  });

  it("stops the session that was starting when cancelled while worker_start_session is pending", async () => {
    const { app, dictation } = setup();
    app.hold("worker_start_session");
    void dictation.toggleRecording();
    await settle();
    expect(app.commands()).toContain("worker_start_session");

    await dictation.cancelTranscription();
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);

    app.release("worker_start_session");
    await settle();
    expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([
      { sessionId: "s-1" },
    ]);
    expect(app.commands()).not.toContain("worker_finalize_session_audio");
    expect(dictation.state).toBe("idle");
  });

  describe("a press after cancelling a start while worker_start_session is pending", () => {
    type Shortcut = "toggle" | "hold";
    // Press, stop at once (toggle pressed again, hold released), cancel while
    // the session opens, then press a shortcut again: a new recording starts
    // at once, and the cancelled start finishing late leaves it running.
    async function cancelPendingStart(first: Shortcut, next: Shortcut) {
      const { app, mic, dictation } = setup();
      const press = (shortcut: Shortcut) =>
        shortcut === "toggle" ? dictation.toggleRecording() : dictation.pressToTalkStart();
      const stop = (shortcut: Shortcut) =>
        shortcut === "toggle" ? dictation.toggleRecording() : dictation.pressToTalkStop();
      app.hold("worker_start_session");
      const cancelled = press(first);
      void stop(first);
      await settle();
      expect(dictation.state).toBe("transcribing");
      await dictation.cancelTranscription();
      expect(dictation.state).toBe("idle");

      app.answers.recording_begin = "rec-2";
      app.answers.worker_start_session = { session_id: "s-2" };
      app.stopHolding("worker_start_session");
      const second = press(next);
      await settle();
      expect(dictation.state).toBe("recording");
      expect(app.named("worker_start_session")).toHaveLength(2);
      await second;

      app.release("worker_start_session", { session_id: "s-1" });
      await cancelled;
      await settle();
      expect(dictation.state).toBe("recording");
      expect(mic.capture.isActive()).toBe(true);
      expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);

      await stop(next);
      await settle();
      expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
        { recordingId: "rec-2", sessionId: "s-2" },
      ]);
    }

    it("starts a new recording with the toggle shortcut", () => cancelPendingStart("toggle", "toggle"));
    it("starts a new recording with the hold shortcut", () => cancelPendingStart("hold", "hold"));
    it("keeps a toggle recording started after a cancelled hold start", () =>
      cancelPendingStart("hold", "toggle"));
    it("keeps a hold recording started after a cancelled toggle start", () =>
      cancelPendingStart("toggle", "hold"));
  });

  it("shows a session error while recording as a failure and keeps the recording", async () => {
    const { app, mic, dictation, failures, toasts } = setup();
    await startRecording(dictation);
    mic.hear(100);

    await dictation.receiveSessionEvent(
      sessionEvent({ type: "error", text: "OpenAI is unreachable" }),
    );

    expect(failures).toEqual([{ message: "OpenAI is unreachable", recordingId: "rec-1" }]);
    expect(toasts).toEqual([]);
    expect(app.named("recording_append_chunk")).toHaveLength(1);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "OpenAI is unreachable" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  it("shows a failure the app saved without saving it again", async () => {
    const { app, dictation, failures, changes } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "error", text: "Audio too short", saved: true }));

    expect(failures).toEqual([{ message: "Audio too short", recordingId: "rec-1" }]);
    expect(app.commands()).not.toContain("recording_finish");
    expect(changes.recordings).toBe(1);
    expect(dictation.state).toBe("idle");
  });

  it("pastes a dictation's final transcript, which the app saved, through insert_final_text", async () => {
    const { app, dictation, changes } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Hello world", saved: true }));

    expect(app.named("insert_final_text").map((call) => call.args)).toEqual([
      { text: "Hello world" },
    ]);
    expect(app.commands()).not.toContain("copy_to_clipboard");
    expect(app.commands()).not.toContain("recording_finish");
    expect(changes.recordings).toBe(1);
    expect(dictation.state).toBe("idle");
  });

  it("shows the final text, pastes it trimmed, then clears the pill", async () => {
    const { app, dictation, pill } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: " Hello world " }));

    expect(pill.shown).toEqual([{ text: " Hello world ", final: true }]);
    expect(app.named("insert_final_text").map((call) => call.args)).toEqual([{ text: "Hello world" }]);
    expect(pill.cleared).toBe(1);
    expect(dictation.state).toBe("idle");
  });

  it("is ready for the next recording at once when the transcript was only copied", async () => {
    const { app, dictation, failures, toasts } = setup();
    app.answers.insert_final_text = { outcome: "copied", reason: "window_changed" };
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Hello world", saved: true }));

    expect(toasts).toEqual(["You switched windows, so the transcript was copied"]);
    expect(failures).toEqual([]);
    expect(dictation.state).toBe("idle");
    await startRecording(dictation);
    expect(dictation.state).toBe("recording");
  });

  it("keeps a dictation's saved transcript and tells the user when pasting it fails", async () => {
    const { app, dictation, failures, toasts } = setup();
    app.fail("insert_final_text", new Error("Paste blocked"));
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Hello world", saved: true }));

    expect(app.commands()).not.toContain("recording_finish");
    expect(toasts).toEqual(["Transcript saved; could not paste it. Copy it from the menu"]);
    expect(failures).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  // The app sends no blank final itself, but a lone U+FEFF survives its trim and not this one.
  for (const [kind, model, text] of [
    ["Standard", DEFAULT_TRANSCRIPTION_MODEL, "  "],
    ["Live", LIVE_TRANSCRIPTION_MODEL, "\uFEFF"],
  ]) {
    it(`marks a ${kind} recording whose final text trims to empty failed, pastes nothing and lets Transcribe retry it`, async () => {
      const { app, mic, dictation, failures, pill } = setup(model);
      await startRecording(dictation);
      mic.hear(CHUNK);
      await dictation.toggleRecording();

      await dictation.receiveSessionEvent(sessionEvent({ type: "final", text }));

      expect(app.commands()).not.toContain("insert_final_text");
      expect(app.commands()).not.toContain("copy_to_clipboard");
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([
        { recordingId: "rec-1", status: "failed", transcript: "", error: "No audio found" },
      ]);
      expect(failures).toEqual([{ message: "No audio found", recordingId: "rec-1" }]);
      expect(pill.cleared).toBe(1);
      // The menu enables Transcribe for a recording once idle and no longer current.
      expect(dictation.state).toBe("idle");
      expect(dictation.currentRecordingId).toBeNull();

      app.answers.worker_start_session = { session_id: "s-2" };
      await dictation.retranscribeRecording("rec-1");
      expect(app.named("worker_finalize_session_audio").at(-1)?.args).toEqual({ recordingId: "rec-1", sessionId: "s-2" });
      await dictation.receiveSessionEvent({
        session_id: "s-2",
        event: { type: "final", text: "Found it", saved: true },
      });
      // Only the failure; the app saved the transcript.
      expect(app.named("recording_finish")).toHaveLength(1);
      expect(app.named("copy_to_clipboard").map((call) => call.args)).toEqual([{ text: "Found it" }]);
      expect(app.commands()).not.toContain("insert_final_text");
      expect(dictation.state).toBe("idle");
    });
  }

  it("marks a transcribing dictation failed once when its session reports an error", async () => {
    const { app, dictation, failures, pill } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "error", text: "" }));

    expect(failures).toEqual([{ message: "Transcription failed", recordingId: "rec-1" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "Transcription failed" },
    ]);
    expect(pill.cleared).toBe(1);
    expect(dictation.state).toBe("idle");
  });

  it("ends a transcribing dictation as failed when handling its final event throws", async () => {
    const { app, dictation, failures } = setup(DEFAULT_TRANSCRIPTION_MODEL, {
      showTranscript: () => {
        throw new Error("Pill broke");
      },
    });
    await startRecording(dictation);
    await dictation.toggleRecording();

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Hello world" }));

    expect(failures).toEqual([{ message: "Pill broke", recordingId: "rec-1" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "Pill broke" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  it("keeps recording when handling a Live piece or warning throws", async () => {
    const { app, dictation, failures, logs } = setup(LIVE_TRANSCRIPTION_MODEL, {
      showTranscript: () => {
        throw new Error("Pill broke");
      },
      showToast: () => {
        throw new Error("Toast broke");
      },
    });
    await startRecording(dictation);

    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "Hello" }));
    await dictation.receiveSessionEvent(sessionEvent({ type: "warning", text: "Slow connection" }));

    expect(logs).toContain("session event failed=Pill broke");
    expect(logs).toContain("session event failed=Toast broke");
    expect(failures).toEqual([]);
    expect(app.named("recording_finish")).toEqual([]);
    expect(dictation.state).toBe("recording");
  });

  it("shows no old failure on the next recording when cancelled while a session error is saved", async () => {
    const { app, mic, dictation, failures } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();
    app.hold("recording_finish");

    const failing = dictation.receiveSessionEvent(sessionEvent({ type: "error", text: "OpenAI is unreachable" }));
    await settle();
    expect(app.named("recording_finish")).toHaveLength(1);
    await dictation.cancelTranscription();
    app.answers.recording_begin = "rec-2";
    app.answers.worker_start_session = { session_id: "s-2" };
    await startRecording(dictation);
    app.release("recording_finish");
    await failing;
    await settle();

    expect(failures).toEqual([]);
    expect(dictation.state).toBe("recording");
    expect(dictation.currentRecordingId).toBe("rec-2");
    expect(mic.capture.isActive()).toBe(true);
  });

  describe("a session error still being handled when its dictation is cancelled", () => {
    // The next dictation is delivered while the old error's handling is stuck,
    // and neither that handling nor a late event of the old session changes it.
    async function deliversTheNextDictation(
      { app, mic, dictation, states, failures, pill }: ReturnType<typeof setup>,
      unstick: () => void,
    ) {
      const failing = dictation.receiveSessionEvent(sessionEvent({ type: "error", text: "OpenAI is unreachable" }));
      await settle();
      await dictation.cancelTranscription();
      // Only the first dictation's save or microphone stop stays stuck.
      app.stopHolding("recording_finish");
      mic.capture.stop = async () => undefined;
      app.answers.recording_begin = "rec-2";
      app.answers.worker_start_session = { session_id: "s-2" };
      await startRecording(dictation);
      await dictation.toggleRecording();

      void dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Old words" }));
      void dictation.receiveSessionEvent({ session_id: "s-2", event: { type: "final", text: "New words" } });
      await settle();

      const delivered = () => {
        // The app saved the new words; the page wrote only the first dictation's end.
        expect(app.named("recording_finish").map((call) => (call.args as { recordingId: string }).recordingId))
          .toEqual(["rec-1"]);
        expect(app.named("insert_final_text").map((call) => call.args)).toEqual([{ text: "New words" }]);
        expect(pill.shown).toEqual([{ text: "New words", final: true }]);
        expect(dictation.state).toBe("idle");
        expect(failures).toEqual([]);
      };
      delivered();
      const statesBefore = [...states];
      unstick();
      await failing;
      await settle();
      delivered();
      expect(states).toEqual(statesBefore);
    }

    it("delivers the next dictation while the failure is still being saved", async () => {
      const test = setup();
      await startRecording(test.dictation);
      await test.dictation.toggleRecording();
      test.app.hold("recording_finish");

      await deliversTheNextDictation(test, () => test.app.release("recording_finish"));
    });

    it("delivers the next dictation while the microphone's stop never ends", async () => {
      const test = setup();
      await startRecording(test.dictation);
      test.mic.holdStop();

      await deliversTheNextDictation(test, test.mic.finishStop);
    });
  });

  it("leaves the next recording alone when cancelled while a failed startup's failure is saved", async () => {
    const { app, mic, dictation, failures } = setup();
    app.hold("worker_start_session");
    app.hold("recording_finish");
    const first = dictation.pressToTalkStart();
    await settle();
    app.reject("worker_start_session", new Error("Could not connect"));
    await settle();
    expect(app.named("recording_finish")).toHaveLength(1);

    await dictation.cancelTranscription();
    app.stopHolding("worker_start_session");
    app.answers.recording_begin = "rec-2";
    app.answers.worker_start_session = { session_id: "s-2" };
    // The toggle shortcut, as the hold shortcut still counts the failed startup as running.
    await startRecording(dictation);
    app.release("recording_finish");
    await first;
    await settle();

    expect(failures).toEqual([]);
    expect(dictation.state).toBe("recording");
    expect(dictation.currentRecordingId).toBe("rec-2");
    expect(mic.capture.isActive()).toBe(true);
  });

  it("leaves the next recording alone when cancelled while a failed finalization's failure is saved", async () => {
    const { app, mic, dictation, failures } = setup();
    await startRecording(dictation);
    app.fail("worker_finalize_session_audio", new Error("Could not read saved recording"));
    app.hold("recording_finish");
    const stopping = dictation.toggleRecording();
    await settle();
    expect(app.named("recording_finish")).toHaveLength(1);

    await dictation.cancelTranscription();
    app.answers.recording_begin = "rec-2";
    app.answers.worker_start_session = { session_id: "s-2" };
    await startRecording(dictation);
    app.release("recording_finish");
    await stopping;
    await settle();

    expect(failures).toEqual([]);
    expect(dictation.state).toBe("recording");
    expect(dictation.currentRecordingId).toBe("rec-2");
    expect(mic.capture.isActive()).toBe(true);
  });

  describe("a failure cancelled as its notice shows", () => {
    // The cancel alone returns the pill to idle, once its session has stopped.
    async function failThenCancel(fail: (test: ReturnType<typeof setup>) => Promise<void>) {
      let cancelled: Promise<void> | undefined;
      const test = setup(DEFAULT_TRANSCRIPTION_MODEL, {
        showFailure: () => {
          test.app.hold("worker_stop_session");
          cancelled = test.dictation.cancelTranscription();
        },
      });
      await startRecording(test.dictation);

      await fail(test);
      await settle();
      expect(cancelled).toBeDefined();
      expect(test.dictation.state).toBe("transcribing");
      expect(test.pill.cleared).toBe(0);

      test.app.release("worker_stop_session");
      await cancelled;
      expect(test.dictation.state).toBe("idle");
      expect(test.pill.cleared).toBe(1);
    }

    it("leaves a failed finalization to the cancel", () =>
      failThenCancel(async ({ app, dictation }) => {
        app.fail("worker_finalize_session_audio", new Error("Could not read saved recording"));
        await dictation.toggleRecording();
      }));

    for (const event of [
      { type: "error", text: "OpenAI is unreachable" },
      { type: "final", text: "  " },
    ] as const) {
      it(`leaves a session's ${event.type === "error" ? "error" : "blank final text"} to the cancel`, () =>
        failThenCancel(async ({ dictation }) => {
          await dictation.toggleRecording();
          await dictation.receiveSessionEvent(sessionEvent(event));
        }));
    }
  });

  it("leaves the next recording alone when a cancelled session's error handling throws late", async () => {
    const { app, mic, dictation, failures } = setup();
    await startRecording(dictation);
    mic.holdStop();
    const failing = dictation.receiveSessionEvent(
      sessionEvent({ type: "error", text: "OpenAI is unreachable" }),
    );
    await settle();

    await dictation.cancelTranscription();
    app.answers.recording_begin = "rec-2";
    app.answers.worker_start_session = { session_id: "s-2" };
    await startRecording(dictation);
    mic.failStop(new Error("Microphone stop failed"));
    await failing;
    await settle();

    expect(failures).toEqual([]);
    expect(dictation.state).toBe("recording");
    expect(dictation.currentRecordingId).toBe("rec-2");
    expect(mic.capture.isActive()).toBe(true);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
  });

  it("shows and types every Live piece as sent, and warnings as toasts, without ending the session", async () => {
    const { app, dictation, pill, toasts } = setup(LIVE_TRANSCRIPTION_MODEL);
    await startRecording(dictation);

    // Words that once looked like a status message are still dictation.
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "Transcribing part one" }));
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: " of the call" }));
    await dictation.receiveSessionEvent(sessionEvent({ type: "warning", text: "Slow connection" }));
    await settle();

    expect(pill.shown).toEqual([
      { text: "Transcribing part one", final: false },
      { text: "Transcribing part one of the call", final: false },
    ]);
    expect(app.named("type_to_target").map((call) => call.args)).toEqual([
      { text: "Transcribing part one" },
      { text: " of the call" },
    ]);
    expect(toasts).toEqual(["Slow connection"]);
    expect(pill.cleared).toBe(0);
    expect(dictation.state).toBe("recording");
  });

  it("clears a Live partial from the pill when the dictation is cancelled", async () => {
    const { dictation, pill } = setup(LIVE_TRANSCRIPTION_MODEL);
    await startRecording(dictation);
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "sample" }));

    await dictation.cancelTranscription();

    expect(pill.shown).toEqual([{ text: "sample", final: false }]);
    expect(pill.cleared).toBe(1);
    expect(dictation.state).toBe("idle");
  });

  it("copies the final transcript of an imported file instead of pasting it", async () => {
    const { app, dictation } = setup();

    await dictation.transcribeImportedFile();
    expect(app.named("worker_start_session").map((call) => call.args)).toEqual([{}]);
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "imported-1", sessionId: "s-1" },
    ]);

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "From a file" }));
    expect(app.named("copy_to_clipboard").map((call) => call.args)).toEqual([
      { text: "From a file" },
    ]);
    expect(app.commands()).not.toContain("insert_final_text");
  });

  it("retranscribes a saved recording from disk and copies its transcript", async () => {
    const { app, dictation } = setup();

    await dictation.retranscribeRecording("rec-9");
    // worker_finalize_session_audio itself saves "transcribing" before it reads the audio.
    expect(app.commands()).not.toContain("recording_finish");
    expect(app.named("worker_start_session").map((call) => call.args)).toEqual([{}]);
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-9", sessionId: "s-1" },
    ]);

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Again" }));
    expect(app.named("copy_to_clipboard").map((call) => call.args)).toEqual([{ text: "Again" }]);
    expect(app.commands()).not.toContain("insert_final_text");
  });

  it("fails the dictation when the backup could not be written", async () => {
    const { app, mic, dictation, failures } = setup();
    app.fail("recording_append_chunk", new Error("Disk full"));
    await startRecording(dictation);
    mic.hear(CHUNK);

    await dictation.toggleRecording();
    await settle();

    expect(failures).toEqual([{ message: "Disk full", recordingId: "rec-1" }]);
    expect(app.commands()).not.toContain("worker_finalize_session_audio");
    expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([
      { sessionId: "s-1" },
    ]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "Disk full" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  // The app queues each chunk and reports a failed write only when asked.
  it.each([
    "recording_append_chunk",
    "recording_wait_until_saved",
  ])("still cancels a recording whose backup could not be written (%s fails)", async (command) => {
    const { app, mic, dictation, failures, toasts } = setup();
    app.fail(command, new Error("Disk full"));
    await startRecording(dictation);
    mic.hear(CHUNK);

    await dictation.cancelTranscription();

    expect(app.named("recording_append_chunk")).toHaveLength(1);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(failures).toEqual([]);
    expect(toasts).toEqual(["Transcription cancelled. Its audio could not all be saved."]);
    expect(dictation.state).toBe("idle");
  });

  it("says the audio is saved when a cancelled recording's backup was written", async () => {
    const { app, mic, dictation, toasts } = setup();
    await startRecording(dictation);
    mic.hear(CHUNK);

    await dictation.cancelTranscription();

    expect(toasts).toEqual(["Transcription cancelled. Raw audio is still saved."]);
    // Asked while the file is open: the app has no failure to report once it is closed.
    const commands = app.commands();
    expect(commands.indexOf("recording_wait_until_saved")).toBeGreaterThan(
      commands.indexOf("recording_append_chunk"),
    );
    expect(commands.indexOf("recording_wait_until_saved")).toBeLessThan(
      commands.indexOf("recording_finish"),
    );
  });

  it("warns when cancelled while a dictation whose backup could not be written is failing", async () => {
    const { app, mic, dictation, toasts } = setup();
    app.fail("recording_wait_until_saved", new Error("Disk full"));
    app.fail("worker_finalize_session_audio", new Error("Disk full"));
    app.hold("recording_finish");
    await startRecording(dictation);
    mic.hear(CHUNK);
    void dictation.toggleRecording();
    await settle();
    expect(app.named("recording_finish")).toHaveLength(1);

    await dictation.cancelTranscription();

    expect(toasts).toEqual(["Transcription cancelled. Its audio could not all be saved."]);
  });

  it("reports the session error, not the failed backup write, when a failed dictation's last audio cannot be saved", async () => {
    const { app, mic, dictation, failures } = setup();
    await startRecording(dictation);
    mic.hear(100);
    app.fail("recording_append_chunk", new Error("Disk full"));

    await dictation.receiveSessionEvent(
      sessionEvent({ type: "error", text: "OpenAI is unreachable" }),
    );

    expect(app.named("recording_append_chunk")).toHaveLength(1);
    expect(failures).toEqual([{ message: "OpenAI is unreachable", recordingId: "rec-1" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "OpenAI is unreachable" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  // A recording whose microphone could not stop: it is saved with the audio
  // it received, marked failed and shown as a failure, and the pill is idle.
  function expectMicrophoneStopFailure(
    { app, mic, dictation, failures }: ReturnType<typeof setup>,
    savedAudio: number[],
  ) {
    expect(failures).toEqual([{ message: "Microphone stop failed", recordingId: "rec-1" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "failed", transcript: "", error: "Microphone stop failed" },
    ]);
    const saved = app.named("recording_append_chunk").map(bytesSent);
    expect(saved.flat()).toEqual(savedAudio);
    expect(app.commands()).not.toContain("worker_finalize_session_audio");
    expect(mic.capture.isActive()).toBe(false);
    expect(dictation.state).toBe("idle");
  }

  describe("a microphone that cannot stop", () => {
    it("fails a Standard toggle recording and stops its session", async () => {
      const run = setup();
      await startRecording(run.dictation);
      run.mic.hear(100, 5);
      run.mic.failEveryStop(new Error("Microphone stop failed"));

      await run.dictation.toggleRecording();
      await settle();

      expectMicrophoneStopFailure(run, Array(100).fill(5));
      expect(run.app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);
    });

    it("fails a Live hold recording instead of transcribing it with Standard", async () => {
      const run = setup(LIVE_TRANSCRIPTION_MODEL);
      await run.dictation.pressToTalkStart();
      expect(run.dictation.state).toBe("recording");
      run.mic.hear(100, 6);
      run.mic.failEveryStop(new Error("Microphone stop failed"));

      await run.dictation.pressToTalkStop();
      await settle();

      expectMicrophoneStopFailure(run, Array(100).fill(6));
      expect(run.app.named("worker_start_session")).toHaveLength(1);
      expect(run.app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);
    });

    it("clears a Live partial from the pill when the microphone cannot stop", async () => {
      const run = setup(LIVE_TRANSCRIPTION_MODEL);
      await startRecording(run.dictation);
      await run.dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "sample" }));
      run.mic.failEveryStop(new Error("Microphone stop failed"));

      await run.dictation.toggleRecording();
      await settle();

      expect(run.failures).toEqual([{ message: "Microphone stop failed", recordingId: "rec-1" }]);
      expect(run.pill.cleared).toBe(1);
      expect(run.dictation.state).toBe("idle");
    });

    it("fails a recording whose session opens while the stop fails", async () => {
      const run = setup();
      run.app.hold("worker_start_session");
      void run.dictation.toggleRecording();
      await settle();
      run.mic.hear(100, 7);

      run.mic.holdStop();
      const stopping = run.dictation.stopRecording();
      await settle();
      run.mic.failEveryStop(new Error("Microphone stop failed"));
      run.mic.failStop(new Error("Microphone stop failed"));
      await stopping;
      expect(run.dictation.state).toBe("transcribing");
      run.app.release("worker_start_session");
      await settle();

      expectMicrophoneStopFailure(run, Array(100).fill(7));
      expect(run.app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);
    });

    it("releases a Live recording's microphone at once and streams nothing when the stop fails before its session opens", async () => {
      const run = setup(LIVE_TRANSCRIPTION_MODEL);
      run.app.hold("worker_start_session");
      void run.dictation.toggleRecording();
      await settle();
      run.mic.hear(CHUNK, 7);

      run.mic.holdStop();
      const stopping = run.dictation.stopRecording();
      await settle();
      run.mic.failEveryStop(new Error("Microphone stop failed"));
      run.mic.failStop(new Error("Microphone stop failed"));
      await stopping;
      expect(run.mic.capture.isActive()).toBe(false);
      // Told before the session opens, so the app streams none of the audio.
      expect(run.app.named("recording_stop_live").map((call) => call.args)).toEqual([
        { recordingId: "rec-1" },
      ]);
      run.app.release("worker_start_session");
      await settle();

      expectMicrophoneStopFailure(run, Array(CHUNK).fill(7));
      expect(run.app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);
    });

    it("fails a recording released while the microphone opens, without opening a session", async () => {
      const run = setup();
      run.app.hold("recording_begin");
      run.mic.failEveryStop(new Error("Microphone stop failed"));

      const press = run.dictation.pressToTalkStart();
      await run.dictation.pressToTalkStop();
      await settle();
      expect(run.dictation.state).toBe("transcribing");
      run.mic.hear(100, 8);
      run.app.release("recording_begin");
      await press;
      await settle();

      expectMicrophoneStopFailure(run, Array(100).fill(8));
      expect(run.app.commands()).not.toContain("worker_start_session");
    });

  });

  it("stops once the microphone is open after a second toggle press during startup", async () => {
    const { app, dictation } = setup();
    app.hold("recording_begin");

    const first = dictation.toggleRecording();
    await dictation.toggleRecording();
    await settle();
    expect(dictation.state).toBe("transcribing");

    app.release("recording_begin");
    await first;
    await settle();
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", sessionId: "s-1" },
    ]);
  });

  it("stops at once when the hold shortcut is released while the microphone opens", async () => {
    const { app, dictation } = setup();
    app.hold("recording_begin");

    const press = dictation.pressToTalkStart();
    await dictation.pressToTalkStop();
    await settle();
    expect(dictation.state).toBe("transcribing");

    app.release("recording_begin");
    await press;
    await settle();
    expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
  });

  describe("shortcut presses while the microphone is still opening", () => {
    function setupWithSlowMicrophone() {
      const run = setup();
      return { ...run, micOpens: run.mic.holdNextStart() };
    }

    it("stops once after a second toggle press", async () => {
      const { app, mic, dictation, micOpens } = setupWithSlowMicrophone();
      const first = dictation.toggleRecording();
      await settle();
      await dictation.toggleRecording();
      micOpens();
      await first;
      await settle();
      expect(mic.capture.isActive()).toBe(false);
      expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
    });

    it("keeps recording after a third toggle press", async () => {
      const { app, mic, dictation, micOpens } = setupWithSlowMicrophone();
      const first = dictation.toggleRecording();
      await settle();
      await dictation.toggleRecording();
      await dictation.toggleRecording();
      expect(dictation.state).toBe("starting");
      micOpens();
      await first;
      await settle();
      expect(dictation.state).toBe("recording");
      expect(mic.capture.isActive()).toBe(true);
      expect(app.named("worker_finalize_session_audio")).toHaveLength(0);

      await dictation.toggleRecording();
      await settle();
      expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
    });

    it("stops once when the hold shortcut is released", async () => {
      const { app, mic, dictation, micOpens } = setupWithSlowMicrophone();
      const press = dictation.pressToTalkStart();
      await settle();
      await dictation.pressToTalkStop();
      expect(dictation.state).toBe("starting");
      micOpens();
      await press;
      await settle();
      expect(mic.capture.isActive()).toBe(false);
      expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
    });

    it("keeps recording while the hold shortcut is held, and stops on release", async () => {
      const { app, mic, dictation, micOpens } = setupWithSlowMicrophone();
      const press = dictation.pressToTalkStart();
      await settle();
      micOpens();
      await press;
      await settle();
      expect(dictation.state).toBe("recording");
      expect(mic.capture.isActive()).toBe(true);

      await dictation.pressToTalkStop();
      await settle();
      expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
    });
  });

  it("never pastes a transcript that arrives while a cancel stops its session", async () => {
    const { app, dictation } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();
    app.hold("worker_stop_session");

    const cancelling = dictation.cancelTranscription();
    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Too late" }));
    app.release("worker_stop_session");
    await cancelling;
    await settle();

    expect(app.commands()).not.toContain("insert_final_text");
    expect(app.commands()).not.toContain("copy_to_clipboard");
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  it("never marks a transcript cancelled when cancelled while it is pasted", async () => {
    const { app, dictation } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();
    app.hold("insert_final_text");
    const delivering = dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Kept", saved: true }));
    await settle();
    await dictation.cancelTranscription();
    app.release("insert_final_text");
    await delivering;
    expect(app.commands()).not.toContain("recording_finish");
  });

  it("logs a session that fails to stop and still finishes the cancel", async () => {
    const { app, dictation, logs } = setup();
    await startRecording(dictation);
    app.fail("worker_stop_session", new Error("Session already gone"));

    await dictation.cancelTranscription();

    expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([{ sessionId: "s-1" }]);
    expect(logs).toContain("stop session failed=Session already gone");
    expect(dictation.state).toBe("idle");
  });

  it("lets a second cancel wait for the first, so it never cancels the next recording", async () => {
    const { app, dictation } = setup();
    await startRecording(dictation);
    await dictation.toggleRecording();
    app.hold("worker_stop_session");

    const first = dictation.cancelTranscription();
    const second = dictation.cancelTranscription();
    await settle();
    app.answers.recording_begin = "rec-2";
    void dictation.toggleRecording();
    await settle();
    app.release("worker_stop_session");
    await Promise.all([first, second]);
    await settle();

    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(dictation.state).toBe("idle");
    await startRecording(dictation);
    expect(dictation.currentRecordingId).toBe("rec-2");
  });

  it("drops Live pieces queued for a cancelled session instead of typing them into the next one", async () => {
    const { app, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    await startRecording(dictation);
    app.hold("type_to_target");
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: "Old" }));
    await dictation.receiveSessionEvent(sessionEvent({ type: "partial", text: " words" }));
    await settle();
    await dictation.toggleRecording();
    await dictation.cancelTranscription();

    app.answers.worker_start_session = { session_id: "s-2" };
    await startRecording(dictation);
    app.release("type_to_target");
    await settle();

    expect(app.named("type_to_target").map((call) => call.args)).toEqual([{ text: "Old" }]);
  });

  it("leaves the next recording alone when a cancelled startup fails late", async () => {
    const { app, mic, dictation, failures } = setup();
    app.hold("worker_start_session");
    void dictation.toggleRecording();
    await settle();
    await dictation.toggleRecording();
    await dictation.cancelTranscription();

    app.answers.recording_begin = "rec-2";
    app.answers.worker_start_session = { session_id: "s-2" };
    const second = dictation.pressToTalkStart();
    await settle();
    expect(dictation.state).toBe("recording");
    // The cancelled recording's session request fails only now.
    app.reject("worker_start_session", new Error("Could not connect"));
    await settle();

    expect(failures).toEqual([]);
    expect(dictation.state).toBe("recording");
    expect(mic.capture.isActive()).toBe(true);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    app.release("worker_start_session");
    await second;
    await dictation.pressToTalkStop();
    await settle();
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-2", sessionId: "s-2" },
    ]);
  });

  it("never types a Standard recording into the field when a cancelled Live start opens late", async () => {
    const { app, dictation, config } = setup(LIVE_TRANSCRIPTION_MODEL);
    app.hold("worker_start_session");
    void dictation.toggleRecording();
    await settle();
    await dictation.cancelTranscription();

    config.model = DEFAULT_TRANSCRIPTION_MODEL;
    app.answers.recording_begin = "rec-2";
    const second = dictation.pressToTalkStart();
    await settle();
    // The cancelled Live start opens only now, while the Standard one is starting.
    app.release("worker_start_session", { session_id: "s-1" });
    await settle();
    app.release("worker_start_session", { session_id: "s-2" });
    await second;
    await settle();
    expect(dictation.state).toBe("recording");

    await dictation.receiveSessionEvent({ session_id: "s-2", event: { type: "partial", text: "Hi" } });
    await settle();
    expect(app.commands()).not.toContain("type_to_target");
  });

  it("finalizes once, after the last samples are saved, when the session opens during a stop", async () => {
    const { app, mic, dictation } = setup();
    app.hold("worker_start_session");
    void dictation.toggleRecording();
    await settle();
    expect(dictation.state).toBe("recording");

    mic.holdStop();
    const stopping = dictation.stopRecording();
    app.release("worker_start_session");
    await settle();
    mic.hear(100, 9);
    mic.finishStop();
    await stopping;
    await settle();

    const commands = app.commands();
    expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
    expect(commands.lastIndexOf("recording_append_chunk")).toBeLessThan(
      commands.indexOf("worker_finalize_session_audio"),
    );
    expect(bytesSent(app.named("recording_append_chunk").at(-1)!)).toEqual(
      Array(100).fill(9),
    );
  });

  it("saves the microphone's last samples when cancelled while a stop waits for them", async () => {
    const { app, mic, dictation } = setup();
    await startRecording(dictation);
    mic.hear(100, 3);

    mic.holdStop();
    const stopping = dictation.stopRecording();
    await settle();
    const cancelling = dictation.cancelTranscription();
    mic.hear(50, 4);
    mic.finishStop();
    await Promise.all([stopping, cancelling]);
    await settle();

    const saved = app.named("recording_append_chunk").map(bytesSent);
    expect(saved.flat()).toEqual([...Array(100).fill(3), ...Array(50).fill(4)]);
    const commands = app.commands();
    expect(commands.lastIndexOf("recording_append_chunk")).toBeLessThan(
      commands.indexOf("recording_finish"),
    );
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(app.commands()).not.toContain("worker_finalize_session_audio");
  });

  it("saves the microphone's last samples when a running recording is cancelled, and streams none of them", async () => {
    const { app, mic, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    await startRecording(dictation);
    mic.hear(100, 3);
    await settle();

    mic.holdStop();
    const cancelling = dictation.cancelTranscription();
    await settle();
    expect(app.commands()).not.toContain("recording_finish");
    // The session is stopped before the last samples reach the app.
    expect(app.commands().at(-1)).toBe("worker_stop_session");
    mic.hear(50, 4);
    mic.finishStop();
    await cancelling;

    expect(app.named("recording_append_chunk").flatMap(bytesSent)).toEqual([
      ...Array(100).fill(3),
      ...Array(50).fill(4),
    ]);
    expect(app.commands().at(-1)).toBe("recording_finish");
    expect(mic.capture.isActive()).toBe(false);
    expect(dictation.state).toBe("idle");
  });

  it("saves the microphone's last samples when cancelled while recording_begin is pending", async () => {
    const { app, mic, dictation } = setup();
    app.hold("recording_begin");
    void dictation.toggleRecording();
    await settle();
    mic.hear(100, 7);

    mic.holdStop();
    const cancelling = dictation.cancelTranscription();
    app.release("recording_begin");
    await settle();
    mic.hear(50, 8);
    mic.finishStop();
    await cancelling;
    await settle();

    expect(app.named("recording_append_chunk").flatMap(bytesSent)).toEqual([
      ...Array(100).fill(7),
      ...Array(50).fill(8),
    ]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
  });

  it("cancels within 500 ms while a stop never ends, and still saves the next recording's last samples", async () => {
    const { app, mic, dictation } = setup();
    await startRecording(dictation);
    mic.hear(100, 3);
    mic.holdStop();
    void dictation.stopRecording();
    await settle();

    await dictation.cancelTranscription();

    expect(mic.capture.isActive()).toBe(false);
    expect(dictation.state).toBe("idle");
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);

    // The first stop is still stuck; the next cancel waits for its own.
    app.answers.recording_begin = "rec-2";
    await startRecording(dictation);
    mic.capture.stop = async () => mic.hear(50, 4);
    await dictation.cancelTranscription();

    const saved = app.named("recording_append_chunk").at(-1)!;
    expect(saved.headers).toEqual({ "recording-id": "rec-2" });
    expect(bytesSent(saved)).toEqual(Array(50).fill(4));
  });

  it("leaves the next recording alone when a cancelled recording's stuck stop fails late", async () => {
    const { app, mic, dictation, failures } = setup();
    await startRecording(dictation);
    mic.holdStop();
    void dictation.stopRecording();
    await settle();
    await dictation.cancelTranscription();
    await startRecording(dictation);
    mic.failStop(new Error("Microphone stop failed"));
    await settle();
    await dictation.stopRecording();
    expect(failures).toEqual([]);
    expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
  });

  it("opens the next recording after cancelling a hold released while the microphone opened, whose stop never ends", async () => {
    const { app, mic, dictation } = setup();
    const micOpens = mic.holdNextStart();
    void dictation.pressToTalkStart();
    await settle();
    await dictation.pressToTalkStop();
    mic.holdStop();
    micOpens();
    await settle();
    expect(dictation.state).toBe("transcribing");
    await dictation.cancelTranscription();

    app.answers.recording_begin = "rec-2";
    await startRecording(dictation);

    expect(dictation.currentRecordingId).toBe("rec-2");
  });

  it("still cancels a recording, and closes its microphone, when the microphone cannot stop", async () => {
    const { app, mic, dictation, failures } = setup();
    await startRecording(dictation);
    mic.hear(100, 3);
    mic.failEveryStop(new Error("Microphone stop failed"));

    await dictation.cancelTranscription();

    expect(app.named("recording_append_chunk").flatMap(bytesSent)).toEqual(Array(100).fill(3));
    expect(app.named("recording_finish")).toHaveLength(1);
    expect(mic.capture.isActive()).toBe(false);
    expect(failures).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  it("streams none of a Live recording cancelled while its session opens, and gives the next its own", async () => {
    const { app, mic, dictation } = setup(LIVE_TRANSCRIPTION_MODEL);
    app.hold("worker_start_session");
    void dictation.toggleRecording();
    await settle();
    mic.hear(CHUNK, 4);
    await dictation.cancelTranscription();

    // Told before the session opens, and before the recording's last samples.
    expect(app.named("recording_stop_live").map((call) => call.args)).toEqual([
      { recordingId: "rec-1" },
    ]);
    app.release("worker_start_session");
    await settle();

    app.stopHolding("worker_start_session");
    app.answers.recording_begin = "rec-2";
    app.answers.worker_start_session = { session_id: "s-2" };
    await startRecording(dictation);
    mic.hear(CHUNK, 5);
    await settle();

    expect(app.named("worker_start_session").map((call) => call.args)).toEqual([
      { recordingId: "rec-1" },
      { recordingId: "rec-2" },
    ]);
    expect(audioSent(app)).toEqual(["rec-1:4", "rec-2:5"]);
    expect(app.named("recording_stop_live")).toHaveLength(1);
  });

  // A Live dictation stopped while its last samples are still being sent.
  async function liveDictationSendingItsLastSamples() {
    const env = setup(LIVE_TRANSCRIPTION_MODEL);
    const { app, mic, dictation } = env;
    await startRecording(dictation);
    mic.hear(CHUNK);
    await settle();
    app.hold("recording_append_chunk");
    mic.holdStop();
    // The stop now waits for the held chunk, so it is not awaited here.
    void dictation.toggleRecording();
    await settle();
    mic.hear(640, 2);
    mic.finishStop();
    await settle();
    return env;
  }

  it("finalizes a Live dictation only after its last samples have reached the app", async () => {
    const { app, failures } = await liveDictationSendingItsLastSamples();
    expect(app.commands()).not.toContain("worker_finalize_session_audio");

    app.release("recording_append_chunk");
    await settle();

    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { sessionId: "s-1", recordingId: "rec-1" },
    ]);
    expect(failures).toEqual([]);
  });

  it("reports a failed Live dictation whose last samples could not be saved instead of finalizing it", async () => {
    const { app, dictation, failures } = await liveDictationSendingItsLastSamples();

    app.reject("recording_append_chunk", new Error("Disk full"));
    await settle();

    expect(app.commands()).not.toContain("worker_finalize_session_audio");
    expect(app.named("worker_start_session")).toHaveLength(1);
    expect(failures).toEqual([{ message: "Disk full", recordingId: "rec-1" }]);
    expect(dictation.state).toBe("idle");
  });

  describe("a failed Live dictation", () => {
    async function liveDictationStopped() {
      const env = setup(LIVE_TRANSCRIPTION_MODEL);
      await startRecording(env.dictation);
      env.mic.hear(CHUNK);
      await settle();
      return env;
    }

    it("is reported, and its session stopped, when finalizing it fails", async () => {
      const { app, dictation, failures } = await liveDictationStopped();
      app.fail("worker_finalize_session_audio", new Error("Session is already finalizing"));

      await dictation.toggleRecording();
      await settle();

      expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);
      expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
      expect(failures).toEqual([{ message: "Session is already finalizing", recordingId: "rec-1" }]);
      expect(dictation.state).toBe("idle");
    });

    it("is not transcribed again when it held no audio", async () => {
      const { app, dictation, failures } = await liveDictationStopped();
      await dictation.toggleRecording();
      await settle();

      await dictation.receiveSessionEvent(sessionEvent({ type: "error", text: "No audio found" }));
      await settle();

      expect(app.named("worker_finalize_session_audio")).toHaveLength(1);
      expect(failures).toEqual([{ message: "No audio found", recordingId: "rec-1" }]);
      expect(dictation.state).toBe("idle");
    });

    it("leaves a finalize cancelled while it runs alone when it fails late", async () => {
      const { app, dictation, failures } = await liveDictationStopped();
      app.hold("worker_finalize_session_audio");
      // The stop waits for the held finalize.
      const stopping = dictation.toggleRecording();
      await settle();

      await dictation.cancelTranscription();
      app.reject("worker_finalize_session_audio", new Error("Session was stopped"));
      await stopping;
      await settle();

      expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([
        { sessionId: "s-1" },
      ]);
      expect(app.named("recording_finish").map((call) => call.args)).toEqual([
        { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
      ]);
      expect(failures).toEqual([]);
      expect(dictation.state).toBe("idle");
    });

    it("leaves the next recording alone when cancelled while its failure is saved", async () => {
      const { app, mic, dictation, failures } = await liveDictationStopped();
      app.fail("worker_finalize_session_audio", new Error("Session is already finalizing"));
      app.hold("recording_finish");
      // The stop waits for the held failure save.
      void dictation.toggleRecording();
      await settle();
      expect(app.named("recording_finish")).toHaveLength(1);

      await dictation.cancelTranscription();
      app.answers.recording_begin = "rec-2";
      app.answers.worker_start_session = { session_id: "s-3" };
      await startRecording(dictation);
      app.release("recording_finish");
      await settle();

      expect(failures).toEqual([]);
      expect(dictation.state).toBe("recording");
      expect(mic.capture.isActive()).toBe(true);
    });
  });

  it("transcribes imported and saved audio with Standard while Live is selected", async () => {
    const { app, dictation, failures } = setup(LIVE_TRANSCRIPTION_MODEL);

    await dictation.retranscribeRecording("rec-9");

    expect(failures).toEqual([]);
    expect(app.named("worker_start_session").map((call) => call.args)).toEqual([{}]);
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-9", sessionId: "s-1" },
    ]);
    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Again" }));
    expect(dictation.state).toBe("idle");

    await dictation.transcribeImportedFile();
    expect(failures).toEqual([]);
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toContainEqual({
      recordingId: "imported-1",
      sessionId: "s-1",
    });
  });

  it("leaves a recording started during an import alone when the import's copy fails", async () => {
    const { app, mic, dictation, failures, toasts } = setup();
    app.hold("recording_import");
    const importing = dictation.transcribeImportedFile();
    await settle();

    await startRecording(dictation);
    mic.hear(100);
    app.reject("recording_import", new Error("Could not copy the file"));
    await importing;
    await settle();

    expect(failures).toEqual([]);
    expect(toasts).toEqual(["Could not copy the file"]);
    expect(dictation.state).toBe("recording");
    expect(mic.capture.isActive()).toBe(true);
    expect(app.commands()).not.toContain("recording_finish");

    await dictation.toggleRecording();
    await settle();
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", sessionId: "s-1" },
    ]);
  });

  it("still shows a failed import's copy as a failure when nothing else runs", async () => {
    const { app, dictation, failures, toasts } = setup();
    app.fail("recording_import", new Error("Could not copy the file"));

    await dictation.transcribeImportedFile();

    expect(failures).toEqual([{ message: "Could not copy the file", recordingId: null }]);
    expect(toasts).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  it("leaves the next recording alone when a cancelled retry's session fails late", async () => {
    const { app, mic, dictation, failures } = setup();
    app.hold("worker_start_session");
    const retry = dictation.retranscribeRecording("rec-9");
    await settle();
    expect(dictation.state).toBe("transcribing");
    await dictation.cancelTranscription();

    app.answers.worker_start_session = { session_id: "s-2" };
    const recording = dictation.toggleRecording();
    await settle();
    expect(dictation.state).toBe("recording");
    // The cancelled retry's session request fails only now.
    app.reject("worker_start_session", new Error("Could not connect"));
    await retry;
    await settle();

    expect(failures).toEqual([]);
    expect(dictation.state).toBe("recording");
    expect(mic.capture.isActive()).toBe(true);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-9", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    app.release("worker_start_session");
    await recording;
    await dictation.toggleRecording();
    await settle();
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", sessionId: "s-2" },
    ]);
  });

  it("stops a cancelled retry's session that opens late without transcribing it", async () => {
    const { app, dictation, failures } = setup();
    app.hold("worker_start_session");
    const retry = dictation.retranscribeRecording("rec-9");
    await settle();

    await dictation.cancelTranscription();
    app.release("worker_start_session");
    await retry;
    await settle();

    expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([{ sessionId: "s-1" }]);
    expect(app.commands()).not.toContain("worker_finalize_session_audio");
    expect(failures).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  it("leaves a retry cancelled during its transcription alone when it fails late", async () => {
    const { app, dictation, failures } = setup();
    app.hold("worker_finalize_session_audio");
    const retry = dictation.retranscribeRecording("rec-9");
    await settle();

    await dictation.cancelTranscription();
    app.reject("worker_finalize_session_audio", new Error("Session was stopped"));
    await retry;
    await settle();

    expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([{ sessionId: "s-1" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-9", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
    expect(failures).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  it("reports a retry once when its session fails and ends before the transcribe command fails", async () => {
    const { app, dictation, failures } = setup();
    app.hold("worker_finalize_session_audio");
    const retry = dictation.retranscribeRecording("rec-9");
    await settle();

    await dictation.receiveSessionEvent(sessionEvent({ type: "error", text: "OpenAI is unreachable" }));
    app.reject("worker_finalize_session_audio", new Error("Session already ended"));
    await retry;
    await settle();

    expect(failures).toEqual([{ message: "OpenAI is unreachable", recordingId: "rec-9" }]);
    expect(app.commands()).not.toContain("worker_stop_session");
    expect(dictation.state).toBe("idle");
  });

  it("reports a retry whose session fails while it is still current", async () => {
    const { app, dictation, failures } = setup();
    app.fail("worker_start_session", new Error("Could not connect"));

    await dictation.retranscribeRecording("rec-9");

    expect(failures).toEqual([{ message: "Could not connect", recordingId: "rec-9" }]);
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-9", status: "failed", transcript: "", error: "Could not connect" },
    ]);
    expect(dictation.state).toBe("idle");
  });

  it("stops a retry's session when transcribing the saved recording fails", async () => {
    const { app, dictation, failures } = setup();
    app.fail("worker_finalize_session_audio", new Error("Could not read saved recording"));

    await dictation.retranscribeRecording("rec-9");

    expect(app.named("worker_stop_session").map((call) => call.args)).toEqual([{ sessionId: "s-1" }]);
    expect(failures).toEqual([{ message: "Could not read saved recording", recordingId: "rec-9" }]);
    expect(dictation.state).toBe("idle");
  });

  describe("a session error that arrives while a failed finalize stops its session", () => {
    // Starts a dictation, an import or a retry whose finalize is held.
    const begin = {
      dictation: async (env: ReturnType<typeof setup>) => {
        await startRecording(env.dictation);
        env.mic.hear(100);
        return { recordingId: "rec-1", running: env.dictation.toggleRecording() };
      },
      import: async (env: ReturnType<typeof setup>) => ({
        recordingId: "imported-1",
        running: env.dictation.transcribeImportedFile(),
      }),
      retry: async (env: ReturnType<typeof setup>) => ({
        recordingId: "rec-9",
        running: env.dictation.retranscribeRecording("rec-9"),
      }),
    };

    for (const kind of ["dictation", "import", "retry"] as const) {
      for (const errorSaved of [false, true]) {
        const when = errorSaved ? "after" : "while";
        it(`reports the ${kind} once, keeping its raw audio, when the stop ends ${when} the error is saved`, async () => {
          const env = setup();
          const { app, dictation, failures } = env;
          app.hold("worker_finalize_session_audio");
          app.hold("worker_stop_session");
          app.hold("recording_finish");
          const { recordingId, running } = await begin[kind](env);
          await settle();

          app.reject("worker_finalize_session_audio", new Error("Could not read saved recording"));
          await settle();
          expect(app.named("worker_stop_session")).toHaveLength(1);
          const handled = dictation.receiveSessionEvent(
            sessionEvent({ type: "error", text: "OpenAI is unreachable" }),
          );
          await settle();
          if (errorSaved) {
            app.release("recording_finish");
            await handled;
            app.release("worker_stop_session");
          } else {
            app.release("worker_stop_session");
            await settle();
            app.release("recording_finish");
            await handled;
          }
          await running;
          await settle();

          expect(failures).toEqual([{ message: "OpenAI is unreachable", recordingId }]);
          expect(app.named("recording_finish").map((call) => call.args)).toEqual([
            { recordingId, status: "failed", transcript: "", error: "OpenAI is unreachable" },
          ]);
          expect(dictation.state).toBe("idle");
        });
      }
    }
  });

  it("leaves a retry alone when a dictation started before it gets its settings late", async () => {
    // With the key known missing the pill stays idle while the start reads
    // its settings, so a retry can take over without any cancel.
    let answerFirstSettings = () => undefined as void;
    let settingsReads = 0;
    const settings = { hasOpenaiApiKey: true, transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL };
    const { app, dictation, failures, toasts } = setup(DEFAULT_TRANSCRIPTION_MODEL, {
      apiKeyKnownMissing: () => true,
      settings: () =>
        ++settingsReads === 1
          ? new Promise((resolve) => {
              answerFirstSettings = () => resolve(settings);
            })
          : Promise.resolve(settings),
    });
    app.hold("worker_finalize_session_audio");
    const starting = dictation.toggleRecording();
    await settle();
    const retry = dictation.retranscribeRecording("rec-9");
    await settle();
    expect(dictation.state).toBe("transcribing");

    answerFirstSettings();
    await starting;
    await settle();

    expect(dictation.state).toBe("transcribing");
    expect(app.commands()).not.toContain("capture_paste_target");
    expect(app.commands()).not.toContain("recording_begin");
    expect(failures).toEqual([]);
    expect(toasts).toEqual([]);
    app.release("worker_finalize_session_audio");
    await retry;
    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "hello", saved: true }));
    await settle();
    expect(app.named("copy_to_clipboard").map((call) => call.args)).toEqual([{ text: "hello" }]);
    expect(dictation.state).toBe("idle");
  });

  it("starts one transcription when a saved recording's retry is clicked twice", async () => {
    let answerSettings = () => undefined as void;
    const { app, dictation, toasts } = setup(DEFAULT_TRANSCRIPTION_MODEL, {
      settings: () =>
        new Promise((resolve) => {
          const settings = { hasOpenaiApiKey: true, transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL };
          answerSettings = () => resolve(settings);
        }),
    });

    const first = dictation.retranscribeRecording("rec-9");
    await settle();
    await dictation.retranscribeRecording("rec-8");
    await dictation.toggleRecording();
    answerSettings();
    await first;
    await settle();

    expect(toasts).toContain("Finish the current recording first");
    expect(app.named("worker_start_session")).toHaveLength(1);
    expect(app.commands()).not.toContain("recording_begin");
    expect(app.named("worker_finalize_session_audio").map((call) => call.args)).toEqual([
      { recordingId: "rec-9", sessionId: "s-1" },
    ]);
  });

  describe("a retry cancelled while it reads its settings", () => {
    const answers = {
      arrive: (settings: Deferred) =>
        settings.resolve({ hasOpenaiApiKey: true, transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL }),
      fail: (settings: Deferred) => settings.reject(new Error("Could not read the settings")),
    };
    for (const [outcome, answer] of Object.entries(answers)) {
      it(`returns the pill to idle and runs waiting work at once, and changes nothing when they ${outcome} late`, async () => {
        const reads: Deferred[] = [];
        const { app, dictation, failures, states } = setup(DEFAULT_TRANSCRIPTION_MODEL, {
          settings: () => new Promise((resolve, reject) => reads.push({ resolve: resolve as Deferred["resolve"], reject })),
        });
        const retry = dictation.retranscribeRecording("rec-9");
        expect(dictation.state).toBe("transcribing");
        let updateInstalled = false;
        const installing = dictation.runOnceIdle(async () => {
          updateInstalled = true;
        });
        await settle();
        expect(updateInstalled).toBe(false);

        await dictation.cancelTranscription();
        await installing;
        expect(updateInstalled).toBe(true);

        // A new dictation starts before the cancelled retry gets its answer.
        const recording = dictation.toggleRecording();
        answer(reads[0]);
        await retry;
        answers.arrive(reads[1]);
        await recording;

        expect(states).toEqual(["transcribing", "idle", "starting", "recording"]);
        expect(app.named("worker_start_session")).toHaveLength(1);
        expect(app.commands()).not.toContain("worker_finalize_session_audio");
        // The saved recording keeps the status it had before the retry.
        expect(app.commands()).not.toContain("recording_finish");
        expect(failures).toEqual([]);
        expect(dictation.currentRecordingId).toBe("rec-1");
      });
    }
  });

  it("shows a retry without an API key as a failure and leaves its recording as it was", async () => {
    const { app, dictation, failures } = setup(DEFAULT_TRANSCRIPTION_MODEL, {
      settings: async () => ({ hasOpenaiApiKey: false, transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL }),
    });

    await dictation.retranscribeRecording("rec-9");

    expect(failures).toEqual([
      { message: "Set your OpenAI API key before transcribing saved audio", recordingId: null },
    ]);
    expect(app.calls).toEqual([]);
    expect(dictation.state).toBe("idle");
  });

  it("refuses an import while a dictation runs", async () => {
    const { app, dictation, toasts } = setup();
    await startRecording(dictation);

    await dictation.transcribeImportedFile();

    expect(toasts).toEqual(["Finish the current recording first"]);
    expect(app.commands()).not.toContain("recording_import");
    expect(dictation.state).toBe("recording");
  });

  it("runs an idle task only once an import whose picker was open has transcribed", async () => {
    // F2 (2026-11-29): the update installer closes the app.
    const { app, dictation, toasts } = setup();
    app.hold("recording_import");
    const importing = dictation.transcribeImportedFile();
    await settle();

    let ran = false;
    const task = dictation.runOnceIdle(async () => {
      ran = true;
    });
    await settle();
    expect(ran).toBe(false);

    app.release("recording_import");
    await importing;
    expect(toasts).toEqual([]);
    expect(dictation.state).toBe("transcribing");
    expect(ran).toBe(false);

    await dictation.receiveSessionEvent(sessionEvent({ type: "final", text: "Imported" }));
    await task;
    expect(ran).toBe(true);
  });

  it("marks a cancelled recording whose session already ended only once the app saved its transcript, and runs an idle task after", async () => {
    // F1 (2026-12-02): the Windows installer closes the app, and a transcript
    // not yet written is missing from the recordings list.
    const { app, dictation } = setup();
    await startRecording(dictation);
    app.hold("worker_finalize_session_audio");
    void dictation.toggleRecording();
    await settle();
    // The session sent its result first, so the stop fails.
    app.fail("worker_stop_session", new Error("bad_request: Unknown session_id"));
    const cancelling = dictation.cancelTranscription();
    let ran = false;
    const task = dictation.runOnceIdle(async () => {
      ran = true;
    });
    await settle();
    expect([dictation.state, ran, app.commands()]).toEqual([
      "transcribing",
      false,
      expect.not.arrayContaining(["recording_finish"]),
    ]);

    app.release("worker_finalize_session_audio");
    await Promise.all([cancelling, task]);
    expect(ran).toBe(true);
    // The app keeps the saved transcript; this only marks an unsaved one cancelled.
    expect(app.named("recording_finish").map((call) => call.args)).toEqual([
      { recordingId: "rec-1", status: "cancelled", transcript: "", error: "Cancelled by user" },
    ]);
  });

  it("runs an idle task once an import's picker closes with no file", async () => {
    const { app, dictation } = setup();
    app.hold("recording_import");
    const importing = dictation.transcribeImportedFile();
    await settle();

    let ran = false;
    const task = dictation.runOnceIdle(async () => {
      ran = true;
    });
    await settle();
    expect(ran).toBe(false);

    app.answers.recording_import = null;
    app.release("recording_import");
    await importing;
    await task;
    expect(ran).toBe(true);
  });

  it("refuses a picked file when a dictation started while the picker was open", async () => {
    const { app, dictation, toasts, failures } = setup();
    app.hold("recording_import");
    const importing = dictation.transcribeImportedFile();
    await settle();

    await startRecording(dictation);
    app.release("recording_import");
    await importing;

    expect(toasts).toEqual(["Finish the current recording first"]);
    expect(failures).toEqual([]);
    expect(app.commands()).not.toContain("worker_finalize_session_audio");
    expect(dictation.state).toBe("recording");
  });
});
