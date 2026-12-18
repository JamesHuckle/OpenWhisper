// The macOS app's microphone capture: Rust opens the microphone natively
// (src-tauri/src/native_microphone.rs) and streams 24 kHz PCM16 chunks here
// over a channel, ending with an empty message. WebKit's own capture began
// with 553-797 ms of silence after a pause; this gives steady sound 210-370
// ms after opening, and about 20 ms while the microphone is still open from
// the last dictation (the "Keep microphone ready" setting). It does the
// same job for the dictation flow as microphone-capture.ts does on Windows.
import { timeCapture, type CaptureTiming } from "./capture-timing";
import type { AudioCapture } from "./dictation-controller";
import { errorMessage } from "./error-message";
import { type MeterInput, pcmMeterInput } from "./meter";
import type { Invoke } from "./recording-pipeline";

export type NativeMicrophoneDeps = {
  invoke: Invoke;
  /** Makes the channel Rust sends the chunks on (Tauri's Channel). */
  openChannel: (onMessage: (chunk: ArrayBuffer) => void) => unknown;
  /** The picked microphone's name, or "default" for the system default. */
  selectedMicrophoneId: () => string;
  /** The picked microphone was gone, so the system default was opened and is now the choice. */
  onFellBackToDefaultMicrophone: () => void;
  /**
   * The microphone went away: capture has ended, with all its audio so far
   * delivered. Finish the recording with that audio.
   */
  onEndedEarly: () => void;
  log: (message: string) => void;
};

type NativeMicrophoneStarted = { device: string; fellBack: boolean; sampleRate: number };

// How long a stop waits for the last chunks to arrive.
const TAIL_WAIT_MS = 250;

type Capture = {
  id: number;
  timing: CaptureTiming;
  meter: ReturnType<typeof pcmMeterInput>;
  /** Set once the microphone is open, until the capture is torn down. */
  active: boolean;
  /** Settles when Rust's end message arrives. */
  ended: Promise<void>;
  hasEnded: boolean;
};

export function createNativeMicrophoneCapture(deps: NativeMicrophoneDeps) {
  let nextId = 1;
  // The latest capture, until it is torn down.
  let current: Capture | null = null;

  function close(capture: Capture, keepTail: boolean) {
    return deps.invoke("native_microphone_stop", { captureId: capture.id, keepTail });
  }

  async function start(onAudio: (chunk: ArrayBuffer) => void) {
    let markEnded = () => undefined as void;
    const capture: Capture = {
      id: nextId++,
      timing: timeCapture(onAudio, deps.log),
      meter: pcmMeterInput(),
      active: false,
      ended: new Promise((resolve) => {
        markEnded = resolve;
      }),
      hasEnded: false,
    };
    current = capture;
    const picked = deps.selectedMicrophoneId();
    const channel = deps.openChannel((chunk) => {
      if (chunk.byteLength === 0) {
        capture.hasEnded = true;
        markEnded();
        // Neither stopped nor discarded: the microphone went away.
        if (current === capture && capture.active) {
          current = null;
          deps.log("native microphone went away; ending the recording early");
          capture.timing.logKept();
          deps.onEndedEarly();
        }
        return;
      }
      // Sound after a discard is dropped.
      if (current !== capture) return;
      capture.meter.push(chunk);
      capture.timing.onAudio(chunk);
    });
    const started = (await deps.invoke("native_microphone_start", {
      captureId: capture.id,
      microphone: picked,
      onAudio: channel,
    })) as NativeMicrophoneStarted;
    // Discarded while the microphone opened: close it now it is open.
    if (current !== capture) {
      await close(capture, false);
      return;
    }
    if (capture.hasEnded) throw new Error("The microphone was disconnected");
    if (started.fellBack) {
      deps.log("picked microphone unavailable; using the system default");
      // A microphone picked in the menu meanwhile stays the choice.
      if (deps.selectedMicrophoneId() === picked) deps.onFellBackToDefaultMicrophone();
    }
    deps.log(`native microphone ${started.device} rate=${started.sampleRate}`);
    capture.active = true;
  }

  return {
    start,
    isActive: () => Boolean(current?.active),
    async stop() {
      const capture = current;
      if (!capture?.active) return;
      capture.active = false;
      await close(capture, true);
      await Promise.race([capture.ended, new Promise((resolve) => setTimeout(resolve, TAIL_WAIT_MS))]);
      if (current === capture) current = null;
      capture.timing.logKept();
    },
    discard() {
      const capture = current;
      if (!capture) return;
      current = null;
      // Still opening: start closes it once it is open.
      if (capture.active) void close(capture, false).catch(() => undefined);
      capture.active = false;
    },
    meterInput: (): MeterInput | null => (current?.active ? current.meter : null),
  } satisfies AudioCapture & { meterInput: () => MeterInput | null };
}

/** True in the macOS app, whose WebKit user agent names the Mac. */
export function isMacApp(): boolean {
  return /Mac/.test(navigator.userAgent ?? "");
}

type MeteredCapture = AudioCapture & { meterInput: () => MeterInput | null };

/**
 * Records with the native microphone, and with the browser's for any
 * recording whose native microphone fails to open, so a native fault never
 * stops dictation.
 */
export function withBrowserFallback<Browser extends MeteredCapture>(
  native: MeteredCapture,
  browser: Browser,
  log: (message: string) => void,
): MeteredCapture {
  let active: MeteredCapture = native;
  // Counts starts and discards, so a start discarded while the native
  // microphone opened never falls back to the browser's.
  let startNumber = 0;
  return {
    async start(onAudio) {
      active = native;
      const thisStart = ++startNumber;
      try {
        await native.start(onAudio);
      } catch (error) {
        if (thisStart !== startNumber) return;
        log(`native microphone failed=${errorMessage(error)}; using the browser microphone`);
        active = browser;
        await browser.start(onAudio);
      }
    },
    isActive: () => active.isActive(),
    stop: () => active.stop(),
    discard: () => {
      startNumber++;
      active.discard();
    },
    meterInput: () => active.meterInput(),
  };
}
