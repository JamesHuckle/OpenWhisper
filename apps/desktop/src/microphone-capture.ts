// The page's microphone capture: opens the picked microphone and runs it
// through the PCM worklet (pcm-capture.worklet.ts) in one audio context,
// built once and kept suspended between recordings. microphone-menu.ts wires
// it to the level meter and the microphone menu; main.ts to the dictation flow.
import { timeCapture, type CaptureTiming } from "./capture-timing";
import type { AudioCapture } from "./dictation-controller";
import { errorMessage } from "./error-message";
import { analyserMeterInput, type MeterInput } from "./meter";
import {
  PCM_FLUSH_REQUEST,
  PCM_FLUSHED,
  PCM_SAMPLE_RATE,
  PCM_WORKLET_NAME,
} from "./pcm-capture";
import pcmCaptureWorkletUrl from "./pcm-capture.worklet?worker&url";

export type MicrophoneCaptureDeps = {
  /** The picked microphone's device id, or "default" for the system default. */
  selectedMicrophoneId: () => string;
  /** The picked microphone was gone, so the system default was opened and is now the choice. */
  onFellBackToDefaultMicrophone: () => void;
  /** A running capture moved to a new audio context, so `source()` is a new node. */
  onSourceChanged: () => void;
  /** The audio clock still runs slow after a rebuild: only this share (0-1) of the sound is kept. */
  onAudioLost: (keptShare: number) => void;
  /**
   * The microphone went away, or the fresh context after a slow clock could
   * not be built: the microphone is closed and capture has ended, with all its
   * audio so far delivered. Finish the recording with that audio.
   */
  onEndedEarly: () => void;
  log: (message: string) => void;
};

export type MicrophoneCapture = AudioCapture & {
  /** The running capture's microphone node, for the level meter; null when none runs. */
  source: () => MediaStreamAudioSourceNode | null;
  /** The level meter's input on the running capture; null when none runs. */
  meterInput: () => MeterInput | null;
  /** Builds the audio context before the first recording; a failure is retried then. */
  warmUp: () => void;
};

// The context runs at the upload rate, so the browser's filtered resampler
// converts the microphone audio. The worklet only packs it as 16-bit PCM, on
// the audio thread, so a busy page cannot drop samples.
//
// Capture never plays sound, so the context opens no speaker ("none" sink).
// Opening the default speaker woke Bluetooth headphones on every recording,
// which held up the microphone by a second or more. Runtimes without this
// option ignore it and use the default speaker as before.
const CAPTURE_CONTEXT_OPTIONS = {
  sampleRate: PCM_SAMPLE_RATE,
  sinkId: { type: "none" },
} as AudioContextOptions & { sinkId: { type: "none" } };

// WebKit (the macOS app) ignores the "none" sink, so the context plays silence
// into the default speaker and runs on that speaker's clock. Bluetooth
// headphones switching between music and headset mode can leave that clock
// running at about half speed, and the worklet then gets only part of the
// microphone's audio: on 10 Dec 2026 every recording for 30 minutes kept
// 44-48% of its sound, until the headphones disconnected. So while recording,
// the capture compares the audio clock with real time over each half second,
// and moves to a fresh context (a fresh speaker clock) once when it runs slow.
export const CLOCK_CHECK_INTERVAL_MS = 250;
const CLOCK_CHECK_WINDOW_TICKS = 2;
export const SLOW_CLOCK_SHARE = 0.9;
// The audio context must be running within this time of the microphone
// opening. WebKit can leave its resume() pending through an audio
// interruption, which left a recording starting for ever, or one moved to a
// fresh context running with no audio. Past the deadline a starting recording
// fails and a moved one ends early, keeping its audio.
export const CONTEXT_START_DEADLINE_MS = 3000;

// One recording's capture, from before its microphone opens until it is torn down.
type Capture = {
  onAudio: (chunk: ArrayBuffer) => void;
  timing: CaptureTiming;
  /** Set once the microphone is open. */
  stream?: MediaStream;
  /** Set once the microphone's audio is being captured. */
  graph?: CaptureGraph;
  /** Set once this recording has moved to a fresh context after a slow clock. */
  rebuiltAfterSlowClock?: boolean;
  /** True while it moves to the fresh context, when it has no graph but still records. */
  rebuilding?: boolean;
  /** Set once Stop starts: a move to a fresh context then ends without building one. */
  stopping?: boolean;
  /** The shared context it waits on or runs on. */
  sharedContext?: SharedContext;
};

// The audio context shared by every recording: built once at the upload rate
// with the worklet loaded, then suspended between recordings, so the
// microphone opens without rebuilding it.
type SharedContext = {
  /** Set as the build starts, so one whose setup stalls can still be closed. */
  context?: AudioContext;
  /** Settles once the worklet is loaded and the context suspended. */
  ready: Promise<AudioContext>;
};

type CaptureGraph = {
  context: AudioContext;
  source: MediaStreamAudioSourceNode;
  processor: AudioWorkletNode;
  silentGain: GainNode;
  /** Stops the audio clock check. */
  stopClockCheck: () => void;
  /** The one request for the worklet's last audio, shared by Stop and a move to a fresh context. */
  finalRead?: Promise<void>;
};

function closeMicrophone(stream: MediaStream | undefined) {
  stream?.getTracks().forEach((track) => track.stop());
}

function disconnectGraph(graph: CaptureGraph) {
  graph.stopClockCheck();
  graph.processor.port.onmessage = null;
  graph.source.disconnect();
  graph.processor.disconnect();
  graph.silentGain.disconnect();
}

/**
 * Calls `onSlow` with the share of real time the audio clock advanced over the
 * last half second, when that share is below SLOW_CLOCK_SHARE. The first
 * reading is taken one interval in, so the speaker's start-up is not counted.
 */
function watchAudioClock(context: AudioContext, onSlow: (share: number) => void): () => void {
  const readings: { audioSeconds: number; wallMs: number }[] = [];
  const timer = setInterval(() => {
    readings.push({ audioSeconds: context.currentTime, wallMs: performance.now() });
    if (readings.length <= CLOCK_CHECK_WINDOW_TICKS) return;
    const first = readings.shift()!;
    const last = readings[readings.length - 1];
    const share = ((last.audioSeconds - first.audioSeconds) * 1000) / (last.wallMs - first.wallMs);
    if (share < SLOW_CLOCK_SHARE) onSlow(share);
  }, CLOCK_CHECK_INTERVAL_MS);
  return () => clearInterval(timer);
}

const percent = (share: number) => `${Math.round(share * 100)}%`;

async function withDeadline<T>(work: Promise<T>, ms: number, message: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const expired = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error(message)), ms);
  });
  try {
    return await Promise.race([work, expired]);
  } finally {
    clearTimeout(timer);
  }
}

export function createMicrophoneCapture(deps: MicrophoneCaptureDeps): MicrophoneCapture {
  // The context the next recording uses; null until built, and once closed.
  let shared: SharedContext | null = null;
  // The latest capture, until it is torn down. One torn down while it was still
  // opening closes its own microphone, never a newer capture's.
  let currentCapture: Capture | null = null;

  // Opens the picked microphone. One that is gone (headphones switched off or
  // unplugged) falls back to the Windows default; startCapture makes it the
  // choice once it opens for the current recording.
  async function openMicrophone(selectedMicId: string): Promise<{ stream: MediaStream; fellBack: boolean }> {
    try {
      const audio = selectedMicId === "default" ? true : { deviceId: { exact: selectedMicId } };
      return { stream: await navigator.mediaDevices.getUserMedia({ audio }), fellBack: false };
    } catch (error) {
      const name = error instanceof DOMException ? error.name : "";
      const deviceGone = name === "OverconstrainedError" || name === "NotFoundError";
      if (selectedMicId === "default" || !deviceGone) throw error;
      deps.log(`picked microphone unavailable (${name}); using the system default`);
      return { stream: await navigator.mediaDevices.getUserMedia({ audio: true }), fellBack: true };
    }
  }

  function sharedContext(): SharedContext {
    if (!shared) {
      const record = (shared = {} as SharedContext);
      record.ready = (async () => {
        const context = (record.context = new AudioContext(CAPTURE_CONTEXT_OPTIONS));
        if (context.sampleRate !== PCM_SAMPLE_RATE) {
          throw new Error(`Audio capture runs at ${context.sampleRate} Hz, not ${PCM_SAMPLE_RATE} Hz`);
        }
        await context.audioWorklet.addModule(pcmCaptureWorkletUrl);
        await context.suspend();
        return context;
      })();
      // A failed build is no use to any recording waiting on it, and is tried
      // again at the next recording.
      record.ready.catch(() => closeShared(record));
    }
    return shared;
  }

  // Closes `record`'s context so the next recording builds a fresh one. Only
  // the shared record is closed, and a record leaves the cache only here, so
  // a second call (a deadline, then a late setup failure) does nothing.
  function closeShared(record: SharedContext) {
    if (shared !== record) return;
    shared = null;
    void record.context?.close().catch(() => undefined);
  }

  async function startCapture(capture: Capture) {
    const picked = deps.selectedMicrophoneId();
    const { stream, fellBack } = await openMicrophone(picked);
    if (currentCapture !== capture) {
      closeMicrophone(stream);
      return;
    }
    // A microphone picked in the menu meanwhile stays the choice.
    if (fellBack && deps.selectedMicrophoneId() === picked) deps.onFellBackToDefaultMicrophone();
    capture.stream = stream;
    await connectGraph(capture, stream);
    if (currentCapture !== capture) return;
    const [track] = stream.getAudioTracks();
    if (track.readyState === "ended") throw new Error("The microphone was disconnected");
    // The browser's sign that the microphone was unplugged or switched off;
    // closing the microphone ourselves does not fire it.
    track.addEventListener("ended", () => void onMicrophoneGone(capture));
  }

  async function onMicrophoneGone(capture: Capture) {
    // Stopped, stopping or discarded: that ends the recording.
    const isOver = () => currentCapture !== capture || capture.stopping;
    if (isOver()) return;
    deps.log("microphone disconnected; ending the recording early");
    if (capture.graph) await flushPcmWorklet(capture.graph, capture.onAudio);
    if (!isOver()) endEarly(capture);
  }

  // Ends a recording whose microphone or audio context failed, its audio so
  // far already delivered.
  function endEarly(capture: Capture) {
    void tearDown(capture);
    capture.timing.logKept();
    deps.onEndedEarly();
  }

  // Gets the shared context running for `capture` within the deadline. One
  // that did not start is closed and built anew at the next recording, unless
  // a newer recording waits on it (its own deadline covers it) or runs on it.
  async function runningContext(capture: Capture): Promise<AudioContext> {
    // Set once the deadline passes: the start then neither rebuilds nor
    // resumes a context, which a newer recording may own by then.
    let expired = false;
    const start = async () => {
      let context = await (capture.sharedContext = sharedContext()).ready;
      if (context.state === "closed" && !expired) {
        closeShared(capture.sharedContext);
        context = await (capture.sharedContext = sharedContext()).ready;
      }
      if (!expired) await context.resume();
      return context;
    };
    try {
      return await withDeadline(
        start(),
        CONTEXT_START_DEADLINE_MS,
        `audio context not running after ${CONTEXT_START_DEADLINE_MS} ms`,
      );
    } catch (error) {
      expired = true;
      const stalled = capture.sharedContext;
      const newerUses = currentCapture !== capture && currentCapture?.sharedContext === stalled;
      if (stalled && !newerUses) closeShared(stalled);
      throw error;
    }
  }

  // Runs the open microphone through the worklet in the shared context.
  async function connectGraph(capture: Capture, stream: MediaStream) {
    const context = await runningContext(capture);
    if (currentCapture !== capture) {
      // Discarded meanwhile, which closed this microphone. The context is left
      // running for a newer start whose microphone is open.
      if (!currentCapture?.stream) await context.suspend().catch(() => undefined);
      return;
    }
    const source = context.createMediaStreamSource(stream);
    let processor: AudioWorkletNode;
    try {
      processor = new AudioWorkletNode(context, PCM_WORKLET_NAME, {
        numberOfInputs: 1,
        numberOfOutputs: 1,
        outputChannelCount: [1],
        channelCount: 1,
        channelCountMode: "explicit",
        channelInterpretation: "speakers",
      });
    } catch (error) {
      void context.suspend();
      throw error;
    }
    processor.port.onmessage = (event: MessageEvent<ArrayBuffer | string>) => {
      if (event.data instanceof ArrayBuffer) capture.onAudio(event.data);
    };
    // A silent path to the speakers keeps the browser pulling audio through
    // the worklet.
    const silentGain = context.createGain();
    silentGain.gain.value = 0;
    source.connect(processor);
    processor.connect(silentGain);
    silentGain.connect(context.destination);
    capture.graph = { context, source, processor, silentGain, stopClockCheck: () => undefined };
    if (capture.timing.heardSound()) checkAudioClock(capture);
  }

  // Starts the slow-clock check once sound flows. Until then the microphone
  // and the speaker are still starting, which stalls the clock for a moment on
  // every Mac recording; that is not the lasting slow clock the check is for.
  function checkAudioClock(capture: Capture) {
    const graph = capture.graph;
    if (!graph) return;
    graph.stopClockCheck = watchAudioClock(graph.context, (share) => {
      void onSlowAudioClock(capture, share);
    });
  }

  // The first slow reading of a recording moves it to a fresh context; a
  // second one is reported, since a rebuild did not help. A move that fails
  // ends the recording early, keeping the audio it already has.
  async function onSlowAudioClock(capture: Capture, share: number) {
    const graph = capture.graph;
    if (!graph || currentCapture !== capture || !capture.stream) return;
    graph.stopClockCheck();
    if (capture.rebuiltAfterSlowClock) {
      deps.log(`audio clock still at ${percent(share)} of real time after a rebuild; audio is being lost`);
      deps.onAudioLost(share);
      return;
    }
    capture.rebuiltAfterSlowClock = true;
    capture.rebuilding = true;
    deps.log(`audio clock at ${percent(share)} of real time; moving the recording to a fresh audio context`);
    try {
      await flushPcmWorklet(graph, capture.onAudio);
      // Discarded while the tail was on its way, which tore this graph down,
      // or stopping, which tears it down next: no fresh context is built.
      if (currentCapture !== capture || capture.stopping) return;
      disconnectGraph(graph);
      capture.graph = undefined;
      closeShared(capture.sharedContext!);
      await connectGraph(capture, capture.stream);
    } catch (error) {
      deps.log(`audio capture rebuild failed=${errorMessage(error)}; ending the recording early`);
      // Stopped or discarded meanwhile: that already closed the microphone.
      if (currentCapture !== capture) return;
      // The old worklet's audio, its tail included, is already delivered.
      endEarly(capture);
      return;
    } finally {
      capture.rebuilding = false;
    }
    if (capture.graph) deps.onSourceChanged();
  }

  // Asks the worklet for the samples that did not yet fill a chunk, so the end
  // of the recording is kept. Gives up after a short wait. A graph is asked
  // once: a second caller (Stop during a move to a fresh context) waits on the
  // same request, so neither replaces the handler the other's tail arrives at.
  function flushPcmWorklet(
    graph: CaptureGraph,
    onAudio: (chunk: ArrayBuffer) => void,
  ): Promise<void> {
    const { processor } = graph;
    return (graph.finalRead ??= new Promise((resolve) => {
      const timeout = setTimeout(resolve, 250);
      processor.port.onmessage = (event: MessageEvent<ArrayBuffer | string>) => {
        if (event.data instanceof ArrayBuffer) {
          onAudio(event.data);
        } else if (event.data === PCM_FLUSHED) {
          clearTimeout(timeout);
          resolve();
        }
      };
      processor.port.postMessage(PCM_FLUSH_REQUEST);
    }));
  }

  async function tearDown({ stream, graph }: Capture) {
    currentCapture = null;
    if (graph) disconnectGraph(graph);
    closeMicrophone(stream);
    // Kept for the next recording; suspended, it does no work meanwhile. One
    // the system closed is rebuilt when the next recording starts.
    await graph?.context.suspend().catch(() => undefined);
  }

  return {
    start(onAudio) {
      // The slow-clock check starts with the first sound (checkAudioClock).
      let capture: Capture;
      const timing = timeCapture(onAudio, deps.log, () => checkAudioClock(capture));
      capture = { onAudio: timing.onAudio, timing };
      currentCapture = capture;
      return startCapture(capture);
    },
    isActive: () => Boolean(currentCapture?.graph || currentCapture?.rebuilding),
    async stop() {
      const capture = currentCapture;
      if (!capture) return;
      // No move to a fresh context starts or finishes from here on.
      capture.stopping = true;
      capture.graph?.stopClockCheck();
      if (capture.graph?.context.state === "running") {
        await flushPcmWorklet(capture.graph, capture.onAudio);
        // Torn down by another stop or a discard while the tail was on its way.
        if (currentCapture !== capture) return;
      }
      await tearDown(capture);
      capture.timing.logKept();
    },
    discard() {
      if (currentCapture) void tearDown(currentCapture);
    },
    source: () => currentCapture?.graph?.source ?? null,
    meterInput() {
      const source = currentCapture?.graph?.source;
      return source ? analyserMeterInput(source) : null;
    },
    warmUp() {
      void sharedContext().ready.catch((error) => {
        deps.log(`audio capture warm-up failed=${errorMessage(error)}`);
      });
    },
  };
}
