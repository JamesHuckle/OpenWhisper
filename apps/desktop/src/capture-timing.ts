// Logs when a recording's audio and then its sound first arrive, and at stop
// how much audio it kept against the time it ran, so start-up delays and lost
// audio show in openwhisper.log for every recording, on both captures.
import { PCM_SAMPLE_RATE } from "./pcm-capture";

export type CaptureTiming = {
  /** Passes each chunk on to the recording, counting it on the way. */
  onAudio: (chunk: ArrayBuffer) => void;
  /** True once a chunk with sound arrived. */
  heardSound: () => boolean;
  /** Logs the audio kept against the time since the capture started. */
  logKept: () => void;
};

// A real microphone never gives exact zeros, so the first non-zero sample is
// when sound started to flow. A browser fills the time before with zeros.
function hasSound(chunk: ArrayBuffer): boolean {
  const samples = new Int16Array(chunk);
  for (let i = 0; i < samples.length; i++) if (samples[i] !== 0) return true;
  return false;
}

const audioMs = (bytes: number) => Math.round((bytes / 2 / PCM_SAMPLE_RATE) * 1000);

export function timeCapture(
  onAudio: (chunk: ArrayBuffer) => void,
  log: (message: string) => void,
  onFirstSound: () => void = () => undefined,
): CaptureTiming {
  const startedAtMs = performance.now();
  let bytes = 0;
  let heardSound = false;
  return {
    onAudio(chunk) {
      const sinceStartMs = Math.round(performance.now() - startedAtMs);
      if (bytes === 0) log(`first audio chunk after_ms=${sinceStartMs}`);
      if (!heardSound && hasSound(chunk)) {
        heardSound = true;
        log(`first sound after_ms=${sinceStartMs} silent_audio_before_ms=${audioMs(bytes)}`);
        onFirstSound();
      }
      bytes += chunk.byteLength;
      onAudio(chunk);
    },
    heardSound: () => heardSound,
    logKept() {
      log(`audio kept ms=${audioMs(bytes)} of wall ms=${Math.round(performance.now() - startedAtMs)}`);
    },
  };
}
