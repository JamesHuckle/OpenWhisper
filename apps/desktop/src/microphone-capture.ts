// The page's microphone capture: opens the picked microphone and runs it
// through the PCM worklet (pcm-capture.worklet.ts) in one audio context,
// built once and kept suspended between recordings. main.ts wires it to the
// dictation flow, the level meter and the microphone menu.
import type { AudioCapture } from "./dictation-controller";
import { errorMessage } from "./error-message";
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
  log: (message: string) => void;
};

export type MicrophoneCapture = AudioCapture & {
  /** The running capture's microphone node, for the level meter; null when none runs. */
  source: () => MediaStreamAudioSourceNode | null;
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

// One recording's capture, from before its microphone opens until it is torn down.
type Capture = {
  onAudio: (chunk: ArrayBuffer) => void;
  /** performance.now() when the recording asked for the microphone. */
  startedAtMs: number;
  /** Bytes of 16-bit audio delivered so far. */
  audioBytes: number;
  /** Set once a chunk with any sound (a non-zero sample) arrived. */
  heardSound?: boolean;
  /** Set once the microphone is open. */
  stream?: MediaStream;
  /** Set once the microphone's audio is being captured. */
  graph?: CaptureGraph;
  /** Set once this recording has moved to a fresh context after a slow clock. */
  rebuiltAfterSlowClock?: boolean;
  /** True while it moves to the fresh context, when it has no graph but still records. */
  rebuilding?: boolean;
};

type CaptureGraph = {
  context: AudioContext;
  source: MediaStreamAudioSourceNode;
  processor: AudioWorkletNode;
  silentGain: GainNode;
  /** Stops the audio clock check. */
  stopClockCheck: () => void;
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

// A plain { audio: true } makes WebKit (the macOS app) open Apple's voice
// processing, the echo cancelling meant for calls. On 10 Dec 2026 it took
// 0.5-0.75 s to start, restarted the speaker (stalling the capture's audio
// clock) and turned other sound down, so the first sound arrived 1.6-1.9 s
// after Ctrl+Space. Dictation plays nothing, so there is no echo to cancel:
// the Mac asks for the microphone's own sound. Windows keeps its default.
const MAC_MICROPHONE_PROCESSING = {
  echoCancellation: false,
  noiseSuppression: false,
  autoGainControl: false,
};

/** What to ask getUserMedia for: the picked microphone, or "default" for the system default. */
export function microphoneConstraints(microphoneId: string): MediaStreamConstraints {
  const device = microphoneId === "default" ? {} : { deviceId: { exact: microphoneId } };
  if (/Mac/.test(navigator.userAgent ?? "")) {
    return { audio: { ...MAC_MICROPHONE_PROCESSING, ...device } };
  }
  return { audio: microphoneId === "default" ? true : device };
}

const percent = (share: number) => `${Math.round(share * 100)}%`;

// A real microphone never gives exact zeros, so the first non-zero sample is
// when sound started to flow. The browser fills the time before with zeros.
function hasSound(chunk: ArrayBuffer): boolean {
  const samples = new Int16Array(chunk);
  for (let i = 0; i < samples.length; i++) if (samples[i] !== 0) return true;
  return false;
}

export function createMicrophoneCapture(deps: MicrophoneCaptureDeps): MicrophoneCapture {
  // Built once at the upload rate with the worklet loaded, then suspended
  // between recordings, so the microphone opens without rebuilding it.
  let pcmContextReady: Promise<AudioContext> | null = null;
  // The latest capture, until it is torn down. One torn down while it was still
  // opening closes its own microphone, never a newer capture's.
  let currentCapture: Capture | null = null;

  // Opens the picked microphone. One that is gone (headphones switched off or
  // unplugged) falls back to the Windows default, which becomes the choice.
  async function openMicrophone(): Promise<MediaStream> {
    const selectedMicId = deps.selectedMicrophoneId();
    try {
      return await navigator.mediaDevices.getUserMedia(microphoneConstraints(selectedMicId));
    } catch (error) {
      const name = error instanceof DOMException ? error.name : "";
      const deviceGone = name === "OverconstrainedError" || name === "NotFoundError";
      if (selectedMicId === "default" || !deviceGone) throw error;
      deps.log(`picked microphone unavailable (${name}); using the system default`);
      deps.onFellBackToDefaultMicrophone();
      return navigator.mediaDevices.getUserMedia(microphoneConstraints("default"));
    }
  }

  function pcmCaptureContext(): Promise<AudioContext> {
    if (!pcmContextReady) {
      const ready = (async () => {
        const context = new AudioContext(CAPTURE_CONTEXT_OPTIONS);
        try {
          if (context.sampleRate !== PCM_SAMPLE_RATE) {
            throw new Error(
              `Audio capture runs at ${context.sampleRate} Hz, not ${PCM_SAMPLE_RATE} Hz`,
            );
          }
          await context.audioWorklet.addModule(pcmCaptureWorkletUrl);
          await context.suspend();
          return context;
        } catch (error) {
          void context.close();
          throw error;
        }
      })();
      pcmContextReady = ready;
      // A failed build is tried again at the next recording.
      ready.catch(() => {
        if (pcmContextReady === ready) pcmContextReady = null;
      });
    }
    return pcmContextReady;
  }

  async function startCapture(capture: Capture) {
    const stream = await openMicrophone();
    if (currentCapture !== capture) {
      closeMicrophone(stream);
      return;
    }
    capture.stream = stream;
    const settings = stream.getAudioTracks?.()[0]?.getSettings?.();
    if (settings) deps.log(`microphone echoCancellation=${settings.echoCancellation} sampleRate=${settings.sampleRate}`);
    await connectGraph(capture, stream);
  }

  // Runs the open microphone through the worklet in the shared context.
  async function connectGraph(capture: Capture, stream: MediaStream) {
    let context = await pcmCaptureContext();
    if (context.state === "closed") {
      pcmContextReady = null;
      context = await pcmCaptureContext();
    }
    await context.resume();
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
    if (capture.heardSound) checkAudioClock(capture);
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
  // second one is reported, since a rebuild did not help.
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
      await flushPcmWorklet(graph.processor, capture.onAudio);
      // Stopped or discarded while the tail was on its way: it tore this graph down.
      if (currentCapture !== capture) return;
      disconnectGraph(graph);
      capture.graph = undefined;
      pcmContextReady = null;
      void graph.context.close();
      await connectGraph(capture, capture.stream);
    } catch (error) {
      deps.log(`audio capture rebuild failed=${errorMessage(error)}`);
      deps.onAudioLost(share);
      return;
    } finally {
      capture.rebuilding = false;
    }
    if (capture.graph) deps.onSourceChanged();
  }

  // Asks the worklet for the samples that did not yet fill a chunk, so the end
  // of the recording is kept. Gives up after a short wait.
  function flushPcmWorklet(
    processor: AudioWorkletNode,
    onAudio: (chunk: ArrayBuffer) => void,
  ): Promise<void> {
    return new Promise((resolve) => {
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
    });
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
      // Logs when audio and then sound first arrive, from this call, so start-up delays are measured.
      const capture: Capture = {
        startedAtMs: performance.now(),
        audioBytes: 0,
        onAudio: (chunk) => {
          const sinceStartMs = Math.round(performance.now() - capture.startedAtMs);
          if (capture.audioBytes === 0) deps.log(`first audio chunk after_ms=${sinceStartMs}`);
          if (!capture.heardSound && hasSound(chunk)) {
            capture.heardSound = true;
            checkAudioClock(capture);
            const silentMs = Math.round((capture.audioBytes / 2 / PCM_SAMPLE_RATE) * 1000);
            deps.log(`first sound after_ms=${sinceStartMs} silent_audio_before_ms=${silentMs}`);
          }
          capture.audioBytes += chunk.byteLength;
          onAudio(chunk);
        },
      };
      currentCapture = capture;
      return startCapture(capture);
    },
    isActive: () => Boolean(currentCapture?.graph || currentCapture?.rebuilding),
    async stop() {
      const capture = currentCapture;
      if (!capture) return;
      if (capture.graph?.context.state === "running") {
        await flushPcmWorklet(capture.graph.processor, capture.onAudio);
        // Torn down by another stop or a discard while the tail was on its way.
        if (currentCapture !== capture) return;
      }
      await tearDown(capture);
      const audioMs = Math.round((capture.audioBytes / 2 / PCM_SAMPLE_RATE) * 1000);
      const wallMs = Math.round(performance.now() - capture.startedAtMs);
      deps.log(`audio kept ms=${audioMs} of wall ms=${wallMs}`);
    },
    discard() {
      if (currentCapture) void tearDown(currentCapture);
    },
    source: () => currentCapture?.graph?.source ?? null,
    warmUp() {
      void pcmCaptureContext().catch((error) => {
        deps.log(`audio capture warm-up failed=${errorMessage(error)}`);
      });
    },
  };
}
